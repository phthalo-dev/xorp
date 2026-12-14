//! The first screen: a host input, the recent hosts, inline errors, and the
//! host key prompt. On success it hands the authenticated connection to
//! `on_connected`; the node probes tmux and opens its own channel. Its
//! `Proxmox server…` link asks for the add-server form instead.

use std::path::PathBuf;
use std::time::Duration;

use gpui::{
    App, AppContext, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight,
    InteractiveElement, IntoElement, ParentElement, Render, StatefulInteractiveElement, Styled,
    Task, Window, div, prelude::FluentBuilder, px,
};
use xorp_ssh::{HostSpec, SshConnection, SshError};

use crate::host_key_prompt::{HostKeyPrompt, PendingTrust, PromptEvent};
use crate::keymap::{CONNECT_CONTEXT, CancelConnect, Submit};
use crate::session::{self, OpenFailure, SshEnv, error_message};
use crate::settings::Settings;
use crate::text_input::TextInput;
use crate::theme::{ActiveThemeExt, TerminalTheme};

const PLACEHOLDER: &str = "Host: e.g. pve1 or root@10.0.0.5";
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const SPINNER_INTERVAL: Duration = Duration::from_millis(80);

/// Called with the host as typed, its spec, and the authenticated connection.
pub type OnConnected = Box<dyn Fn(String, HostSpec, SshConnection, &mut Window, &mut App)>;

/// Called with the host as typed before connecting; `true` means the host is
/// already open and was taken care of, so no connection is made.
pub type AlreadyOpen = Box<dyn Fn(&str, &mut Window, &mut App) -> bool>;

/// The `Proxmox server…` link was clicked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SwitchToAddServer;

/// The host key prompt for `host` (as typed) was cancelled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrustCancelled {
    pub host: String,
}

enum State {
    Idle,
    Connecting {
        host: String,
        frame: usize,
        _task: Task<()>,
        _spinner: Task<()>,
    },
    Error(String),
    Prompt(PendingTrust),
}

pub struct ConnectView {
    input: Entity<TextInput>,
    focus_handle: FocusHandle,
    state: State,
    settings: Settings,
    settings_path: Option<PathBuf>,
    on_connected: OnConnected,
    already_open: Option<AlreadyOpen>,
}

impl ConnectView {
    pub fn new(
        settings_path: Option<PathBuf>,
        on_connected: OnConnected,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let theme = TerminalTheme::from_theme(cx.theme());
        let input = cx.new(|cx| TextInput::new(PLACEHOLDER, theme.foreground, theme.cursor, cx));
        window.focus(&input.focus_handle(cx), cx);
        let settings = settings_path
            .as_deref()
            .map(Settings::load_or_default)
            .unwrap_or_default();
        Self {
            input,
            focus_handle: cx.focus_handle(),
            state: State::Idle,
            settings,
            settings_path,
            on_connected,
            already_open: None,
        }
    }

    /// Checked before each connect: see [`AlreadyOpen`].
    pub fn set_already_open(&mut self, check: AlreadyOpen) {
        self.already_open = Some(check);
    }

    /// Put `host` in the input, e.g. when coming back from a terminal.
    pub fn set_host(&mut self, host: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.input
            .update(cx, |input, cx| input.set_text(host, window, cx));
    }

    /// Puts `host` in the input and connects to it at once, as Enter
    /// would: a tree node's address whose host key needs the prompt.
    pub fn connect_to(&mut self, host: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        self.set_host(host, window, cx);
        self.connect(host.trim().to_owned(), window, cx);
    }

    pub fn focus_input(&self, window: &mut Window, cx: &mut App) {
        window.focus(&self.input.focus_handle(cx), cx);
    }

    /// The host key prompt is open (it holds focus, not the host field).
    pub fn showing_prompt(&self) -> bool {
        matches!(self.state, State::Prompt(_))
    }

    /// The open host key prompt.
    pub fn prompt_view(&self) -> Option<Entity<HostKeyPrompt>> {
        match &self.state {
            State::Prompt(pending) => Some(pending.prompt()),
            _ => None,
        }
    }

    fn busy(&self) -> bool {
        matches!(self.state, State::Connecting { .. } | State::Prompt { .. })
    }

    fn submit(&mut self, _: &Submit, window: &mut Window, cx: &mut Context<Self>) {
        let host = self.input.read(cx).text().trim().to_owned();
        self.connect(host, window, cx);
    }

    /// Esc cancels a connect or clears an error; with nothing to cancel it
    /// propagates, so an overlay's owner can close the view.
    fn cancel(&mut self, _: &CancelConnect, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.state, State::Connecting { .. } | State::Error(_)) {
            // Dropping the task drops the connection attempt's receiver.
            self.state = State::Idle;
            self.focus_input(window, cx);
            cx.notify();
        } else {
            cx.propagate();
        }
    }

    fn connect_recent(&mut self, host: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        self.input
            .update(cx, |input, cx| input.set_text(&host, window, cx));
        self.connect(host, window, cx);
    }

    fn connect(&mut self, host: String, window: &mut Window, cx: &mut Context<Self>) {
        if host.is_empty() || self.busy() {
            return;
        }
        if let Some(check) = &self.already_open
            && check(&host, window, cx)
        {
            return;
        }
        match SshEnv::global(cx).resolve(&host) {
            Ok(spec) => self.start(host, spec, window, cx),
            Err(e) => self.fail(&e, &host, window, cx),
        }
    }

    fn start(&mut self, host: String, spec: HostSpec, window: &mut Window, cx: &mut Context<Self>) {
        let open = session::spawn_connect(SshEnv::global(cx), spec.clone());
        self.start_with(host, spec, open, window, cx);
    }

    /// `Connecting` to `host` until `open` (running on tokio) ends.
    fn start_with(
        &mut self,
        host: String,
        spec: HostSpec,
        open: impl Future<Output = Result<SshConnection, SshError>> + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let task_host = host.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = open.await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.finish(task_host, spec, result, window, cx);
            });
        });
        let spinner = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(SPINNER_INTERVAL).await;
                let ticked = this.update(cx, |view, cx| match &mut view.state {
                    State::Connecting { frame, .. } => {
                        *frame += 1;
                        cx.notify();
                        true
                    }
                    _ => false,
                });
                if !matches!(ticked, Ok(true)) {
                    return;
                }
            }
        });
        self.state = State::Connecting {
            host,
            frame: 0,
            _task: task,
            _spinner: spinner,
        };
        cx.notify();
    }

    fn finish(
        &mut self,
        host: String,
        spec: HostSpec,
        result: Result<SshConnection, SshError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(connection) => {
                // Re-read first: the workspace saves the open nodes to the
                // same file, and this view's copy may predate that.
                // An unreadable file is left alone: no recent-host save.
                let mut can_save = true;
                if let Some(path) = &self.settings_path {
                    match Settings::load(path) {
                        Ok(s) => self.settings = s,
                        Err(e) => {
                            eprintln!("xorp: not saving recent hosts: {e}");
                            can_save = false;
                        }
                    }
                }
                self.settings.push_recent(&host);
                if can_save
                    && let Some(path) = &self.settings_path
                    && let Err(e) = self.settings.save(path)
                {
                    eprintln!("xorp: could not save {}: {e}", path.display());
                }
                self.state = State::Idle;
                (self.on_connected)(host, spec, connection, window, cx);
            }
            // An unknown or changed key asks; anything else is shown.
            Err(e) => {
                let failure = OpenFailure::from_error(e, &host);
                match PendingTrust::open(host, spec, failure, window, cx, Self::on_prompt) {
                    Ok(pending) => {
                        self.state = State::Prompt(pending);
                        cx.notify();
                    }
                    Err(message) => self.show_error(message, window, cx),
                }
            }
        }
    }

    fn fail(&mut self, e: &SshError, host: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.show_error(error_message(e, host), window, cx);
    }

    fn show_error(&mut self, message: String, window: &mut Window, cx: &mut Context<Self>) {
        self.state = State::Error(message);
        self.focus_input(window, cx);
        cx.notify();
    }

    fn on_prompt(&mut self, event: PromptEvent, window: &mut Window, cx: &mut Context<Self>) {
        let State::Prompt(pending) = std::mem::replace(&mut self.state, State::Idle) else {
            return;
        };
        self.focus_input(window, cx);
        match event {
            PromptEvent::Cancel => {
                cx.emit(TrustCancelled {
                    host: pending.host().to_owned(),
                });
                cx.notify();
            }
            // Writes known_hosts on tokio, then connects; a file changed
            // since the prompt comes back to `finish` and asks again.
            PromptEvent::Trust => {
                let (host, spec, connecting) = pending.trust(SshEnv::global(cx));
                self.start_with(host, spec, connecting, window, cx);
            }
        }
    }
}

impl EventEmitter<SwitchToAddServer> for ConnectView {}
impl EventEmitter<TrustCancelled> for ConnectView {}

impl Focusable for ConnectView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ConnectView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = TerminalTheme::from_theme(cx.theme());
        let muted = theme.ansi[8];

        let status = match &self.state {
            State::Connecting { host, frame, .. } => {
                Some(div().text_color(theme.foreground).child(format!(
                    "{} Connecting to {host}…",
                    SPINNER[frame % SPINNER.len()]
                )))
            }
            State::Error(message) => Some(
                div()
                    .text_color(theme.ansi[1])
                    .text_size(px(13.))
                    .children(message.lines().map(|l| div().child(l.to_owned()))),
            ),
            State::Idle | State::Prompt(_) => None,
        };

        let recent = self.settings.recent_hosts.clone();
        let recent_list = (!recent.is_empty()).then(|| {
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(muted)
                        .pb(px(4.))
                        .child("Recent"),
                )
                .children(recent.into_iter().enumerate().map(|(i, host)| {
                    let label = host.clone();
                    div()
                        .id(("recent-host", i))
                        .px(px(8.))
                        .py(px(4.))
                        .rounded(px(4.))
                        .cursor_pointer()
                        .hover(|s| s.bg(theme.selection))
                        .child(label)
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.connect_recent(host.clone(), window, cx);
                        }))
                }))
        });

        let form = div()
            .key_context(CONNECT_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::submit))
            .on_action(cx.listener(Self::cancel))
            .w(px(460.))
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(
                div()
                    .text_size(px(22.))
                    .font_weight(FontWeight::BOLD)
                    .child("Xorp"),
            )
            .child(
                div()
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(theme.selection)
                    .bg(theme.ansi[0].opacity(0.5))
                    .text_size(px(15.))
                    .child(self.input.clone()),
            )
            .children(status)
            .children(recent_list)
            .child(
                div()
                    .id("proxmox-server")
                    .text_color(theme.ansi[12])
                    .text_size(px(13.))
                    .cursor_pointer()
                    .hover(|s| s.underline())
                    .child("Proxmox server…")
                    .on_click(cx.listener(|view, _, _, cx| {
                        if !view.busy() {
                            cx.emit(SwitchToAddServer);
                        }
                    })),
            );

        let prompt = match &self.state {
            State::Prompt(pending) => Some(pending.prompt()),
            _ => None,
        };

        // The prompt sits outside the Connect key context so Enter there
        // never reaches `Submit`.
        div()
            .relative()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme.background)
            .text_color(theme.foreground)
            .text_size(px(14.))
            .child(form)
            .when_some(prompt, |d, prompt| d.child(prompt))
    }
}

/// The connect view over a temporary known_hosts and a fake connector:
/// never the user's `~/.ssh`, never the network.
#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use gpui::{TestAppContext, WindowHandle};
    use xorp_ssh::{PublicKey, fingerprint};

    use super::*;
    use crate::session::{Connector, SshEnv};

    const OLD: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAICU6C8ZV+/jYFUTdXVoG7KBf4RB5jzH0apaw52DN3wC6";
    const NEW: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl";

    fn key(line: &str) -> PublicKey {
        PublicKey::from_openssh(line).unwrap()
    }

    fn known_hosts_text() -> String {
        format!("# mine\npve1 {OLD}\nother {OLD}\n")
    }

    /// The server presents `NEW`; known_hosts' key, as the connect saw it,
    /// had fingerprint `known`.
    fn changed(known: &str) -> SshError {
        SshError::HostKeyChanged {
            known_fingerprint: known.to_owned(),
            presented_fingerprint: fingerprint(&key(NEW)),
            line: 2,
            key: Box::new(key(NEW)),
            key_type: "ssh-ed25519".into(),
        }
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        known_hosts: std::path::PathBuf,
        calls: Arc<AtomicUsize>,
        window: WindowHandle<ConnectView>,
        cancelled: Rc<RefCell<Vec<TrustCancelled>>>,
    }

    /// The first connect meets the changed key (reported against `known`);
    /// later ones fail to reach the host.
    fn fixture(known: &str, cx: &mut TestAppContext) -> Fixture {
        cx.update(crate::keymap::bind_keys);
        let dir = tempfile::tempdir().unwrap();
        let known_hosts = dir.path().join("known_hosts");
        std::fs::write(&known_hosts, known_hosts_text()).unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let (counted, known) = (calls.clone(), known.to_owned());
        let connector: Connector = Arc::new(move |_, _| {
            let first = counted.fetch_add(1, Ordering::SeqCst) == 0;
            let known = known.clone();
            Box::pin(async move {
                Err(if first {
                    changed(&known)
                } else {
                    SshError::Protocol("unreachable in tests".into())
                })
            })
        });
        let env = SshEnv::new(known_hosts.clone(), None, connector);
        cx.update(|cx| cx.set_global(env));
        let on_connected: OnConnected =
            Box::new(|_, _, _, _, _| panic!("nothing connects in these tests"));
        let window = cx.add_window(|window, cx| ConnectView::new(None, on_connected, window, cx));
        let cancelled = Rc::new(RefCell::new(Vec::new()));
        let seen = cancelled.clone();
        let view = window.root(cx).unwrap();
        cx.update(|cx| {
            cx.subscribe(&view, move |_, e: &TrustCancelled, _| {
                seen.borrow_mut().push(e.clone())
            })
            .detach()
        });
        window
            .update(cx, |v, window, cx| v.connect_to("pve1", window, cx))
            .unwrap();
        Fixture {
            _dir: dir,
            known_hosts,
            calls,
            window,
            cancelled,
        }
    }

    /// Runs until `done` holds of the view, or fails after 10 s.
    fn wait_for(
        f: &Fixture,
        cx: &mut TestAppContext,
        what: &str,
        done: impl Fn(&ConnectView, &App) -> bool,
    ) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            cx.run_until_parked();
            if f.window.update(cx, |v, _, cx| done(v, cx)).unwrap() {
                return;
            }
            assert!(std::time::Instant::now() < deadline, "never: {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn prompt(f: &Fixture, cx: &mut TestAppContext) -> Entity<HostKeyPrompt> {
        f.window
            .update(cx, |v, _, _| v.prompt_view())
            .unwrap()
            .expect("a prompt")
    }

    /// Presses and releases `key` as the user would, after a draw, so a
    /// focused button sees it (`simulate_keystrokes` sends no key up, and
    /// a button's keyboard click fires on the release).
    fn press(f: &Fixture, cx: &mut TestAppContext, key: &'static str) {
        let keystroke = gpui::Keystroke::parse(key).unwrap();
        cx.run_until_parked();
        cx.update_window(f.window.into(), |_, window, cx| {
            window.draw(cx).clear(cx);
            window.dispatch_event(
                gpui::PlatformInput::KeyDown(gpui::KeyDownEvent {
                    keystroke: keystroke.clone(),
                    is_held: false,
                    prefer_character_input: false,
                }),
                cx,
            );
            window.dispatch_event(
                gpui::PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke }),
                cx,
            );
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn file(f: &Fixture) -> String {
        std::fs::read_to_string(&f.known_hosts).unwrap()
    }

    #[test]
    fn changed_key_prompt_starts_on_cancel_and_enter_cancels() {
        let mut cx = TestAppContext::single();
        let f = fixture(&fingerprint(&key(OLD)), &mut cx);
        wait_for(&f, &mut cx, "the prompt", |v, _| v.showing_prompt());

        let p = prompt(&f, &mut cx);
        let (title, lines) = p.read_with(&cx, |p, _| (p.title().to_owned(), p.fingerprint_lines()));
        assert_eq!(title, "Host key changed");
        assert_eq!(
            lines,
            vec![
                format!("Old  {}", fingerprint(&key(OLD))),
                format!("New  {}", fingerprint(&key(NEW)))
            ]
        );
        let on_cancel = f
            .window
            .update(&mut cx, |_, window, cx| p.read(cx).cancel_focused(window))
            .unwrap();
        assert!(on_cancel, "Cancel holds focus by default");

        press(&f, &mut cx, "enter");
        let showing = f
            .window
            .update(&mut cx, |v, _, _| v.showing_prompt())
            .unwrap();
        assert!(!showing, "Enter on the default focus cancels");
        assert_eq!(
            *f.cancelled.borrow(),
            vec![TrustCancelled {
                host: "pve1".into()
            }]
        );
        assert_eq!(file(&f), known_hosts_text(), "Cancel writes nothing");
        assert_eq!(f.calls.load(Ordering::SeqCst), 1, "and connects no more");
    }

    #[test]
    fn escape_cancels_the_changed_key_prompt() {
        let mut cx = TestAppContext::single();
        let f = fixture(&fingerprint(&key(OLD)), &mut cx);
        wait_for(&f, &mut cx, "the prompt", |v, _| v.showing_prompt());
        press(&f, &mut cx, "escape");
        assert!(
            !f.window
                .update(&mut cx, |v, _, _| v.showing_prompt())
                .unwrap()
        );
        assert_eq!(f.cancelled.borrow().len(), 1);
        assert_eq!(file(&f), known_hosts_text());
    }

    #[test]
    fn trust_new_key_replaces_only_that_entry_then_connects() {
        let mut cx = TestAppContext::single();
        let f = fixture(&fingerprint(&key(OLD)), &mut cx);
        wait_for(&f, &mut cx, "the prompt", |v, _| v.showing_prompt());
        // Tab from Cancel to Trust new key, then press it.
        press(&f, &mut cx, "tab");
        press(&f, &mut cx, "enter");
        wait_for(
            &f,
            &mut cx,
            "the connect after trust",
            |v, _| matches!(&v.state, State::Error(m) if m.contains("unreachable in tests")),
        );
        assert_eq!(f.calls.load(Ordering::SeqCst), 2, "connects again");
        assert_eq!(file(&f), format!("# mine\nother {OLD}\npve1 {NEW}\n"));
        assert!(f.cancelled.borrow().is_empty());
    }

    #[test]
    fn a_file_changed_since_the_prompt_asks_again_with_its_values() {
        let mut cx = TestAppContext::single();
        // The connect saw some other old key than the file holds now.
        let stale = "SHA256:abcdefghijklmnopqrstuvwxyz0123456789ABCDEFG";
        let f = fixture(stale, &mut cx);
        wait_for(&f, &mut cx, "the prompt", |v, _| v.showing_prompt());
        let p = prompt(&f, &mut cx);
        let first = p.entity_id();
        cx.update(|cx| p.update(cx, |_, cx| cx.emit(PromptEvent::Trust)));
        wait_for(&f, &mut cx, "the prompt again", |v, _| {
            v.prompt_view().is_some_and(|p| p.entity_id() != first)
        });
        let again = prompt(&f, &mut cx);
        assert_ne!(again.entity_id(), p.entity_id(), "a fresh prompt");
        let lines = again.read_with(&cx, |p, _| p.fingerprint_lines());
        assert_eq!(lines[0], format!("Old  {}", fingerprint(&key(OLD))));
        assert_eq!(file(&f), known_hosts_text(), "nothing written");
        assert_eq!(f.calls.load(Ordering::SeqCst), 1, "no connect");
    }
}
