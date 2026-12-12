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

use crate::host_key_prompt::{PendingTrust, PromptEvent};
use crate::keymap::{CONNECT_CONTEXT, CancelConnect, Submit};
use crate::session::{self, OpenFailure, error_message};
use crate::settings::Settings;
use crate::text_input::TextInput;
use crate::theme::TerminalTheme;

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
        let theme = TerminalTheme::default_dark();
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
        match session::resolve(&host) {
            Ok(spec) => self.start(host, spec, window, cx),
            Err(e) => self.fail(&e, &host, window, cx),
        }
    }

    fn start(&mut self, host: String, spec: HostSpec, window: &mut Window, cx: &mut Context<Self>) {
        let open = session::spawn_connect(spec.clone());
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
            Err(e) => match OpenFailure::from_error(e, &host) {
                OpenFailure::NeedsTrust { fingerprint, key } => {
                    let pending = PendingTrust::open(
                        host,
                        spec,
                        &fingerprint,
                        key,
                        window,
                        cx,
                        Self::on_prompt,
                    );
                    self.state = State::Prompt(pending);
                    cx.notify();
                }
                OpenFailure::Failed(message) => self.show_error(message, window, cx),
            },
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
            PromptEvent::Trust => match pending.trust() {
                Ok((host, spec)) => self.start(host, spec, window, cx),
                Err((host, e)) => self.fail(&e, &host, window, cx),
            },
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
        let theme = TerminalTheme::default_dark();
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
