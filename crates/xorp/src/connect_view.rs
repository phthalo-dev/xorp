//! The first screen: a host input, the recent hosts, inline errors, and the
//! host key prompt. On success it hands the PTY to `on_connected`.

use std::path::PathBuf;
use std::time::Duration;

use gpui::{
    App, AppContext, Context, Entity, FocusHandle, Focusable, FontWeight, InteractiveElement,
    IntoElement, ParentElement, Render, StatefulInteractiveElement, Styled, Subscription, Task,
    Window, div, prelude::FluentBuilder, px,
};
use xorp_ssh::{HostSpec, PtyChannel, PublicKey, SshError, trust_host_key};

use crate::host_key_prompt::{HostKeyPrompt, PromptEvent};
use crate::keymap::{CONNECT_CONTEXT, CancelConnect, Submit};
use crate::session::{self, error_message};
use crate::settings::Settings;
use crate::terminal::INITIAL_SIZE;
use crate::text_input::TextInput;
use crate::theme::TerminalTheme;

const PLACEHOLDER: &str = "Host: e.g. pve1 or root@10.0.0.5";
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const SPINNER_INTERVAL: Duration = Duration::from_millis(80);

/// Called with the host as typed, its spec, and the open PTY.
pub type OnConnected = Box<dyn Fn(String, HostSpec, PtyChannel, &mut Window, &mut App)>;

enum State {
    Idle,
    Connecting {
        host: String,
        frame: usize,
        _task: Task<()>,
        _spinner: Task<()>,
    },
    Error(String),
    Prompt {
        host: String,
        spec: HostSpec,
        key: Box<PublicKey>,
        prompt: Entity<HostKeyPrompt>,
        _subscription: Subscription,
    },
}

pub struct ConnectView {
    input: Entity<TextInput>,
    focus_handle: FocusHandle,
    state: State,
    settings: Settings,
    settings_path: Option<PathBuf>,
    on_connected: OnConnected,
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
            .map(Settings::load)
            .unwrap_or_default();
        Self {
            input,
            focus_handle: cx.focus_handle(),
            state: State::Idle,
            settings,
            settings_path,
            on_connected,
        }
    }

    pub fn focus_input(&self, window: &mut Window, cx: &mut App) {
        window.focus(&self.input.focus_handle(cx), cx);
    }

    fn busy(&self) -> bool {
        matches!(self.state, State::Connecting { .. } | State::Prompt { .. })
    }

    fn submit(&mut self, _: &Submit, window: &mut Window, cx: &mut Context<Self>) {
        let host = self.input.read(cx).text().trim().to_owned();
        self.connect(host, window, cx);
    }

    fn cancel(&mut self, _: &CancelConnect, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.state, State::Connecting { .. } | State::Error(_)) {
            // Dropping the task drops the connection attempt's receiver.
            self.state = State::Idle;
            self.focus_input(window, cx);
            cx.notify();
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
        match session::resolve(&host) {
            Ok(spec) => self.start(host, spec, window, cx),
            Err(e) => self.fail(&e, &host, window, cx),
        }
    }

    fn start(&mut self, host: String, spec: HostSpec, window: &mut Window, cx: &mut Context<Self>) {
        let open = session::spawn_open(spec.clone(), INITIAL_SIZE);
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
        result: Result<PtyChannel, SshError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(channel) => {
                self.settings.push_recent(&host);
                if let Some(path) = &self.settings_path
                    && let Err(e) = self.settings.save(path)
                {
                    eprintln!("xorp: could not save {}: {e}", path.display());
                }
                self.state = State::Idle;
                (self.on_connected)(host, spec, channel, window, cx);
            }
            Err(SshError::UnknownHostKey { fingerprint, key }) => {
                let prompt = cx.new(|cx| HostKeyPrompt::new(&host, &fingerprint, cx));
                let subscription = cx.subscribe_in(&prompt, window, Self::on_prompt);
                window.focus(&prompt.focus_handle(cx), cx);
                self.state = State::Prompt {
                    host,
                    spec,
                    key,
                    prompt,
                    _subscription: subscription,
                };
                cx.notify();
            }
            Err(e) => self.fail(&e, &host, window, cx),
        }
    }

    fn fail(&mut self, e: &SshError, host: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.state = State::Error(error_message(e, host));
        self.focus_input(window, cx);
        cx.notify();
    }

    fn on_prompt(
        &mut self,
        _: &Entity<HostKeyPrompt>,
        event: &PromptEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let State::Prompt {
            host, spec, key, ..
        } = std::mem::replace(&mut self.state, State::Idle)
        else {
            return;
        };
        match event {
            PromptEvent::Cancel => {
                self.focus_input(window, cx);
                cx.notify();
            }
            PromptEvent::Trust => {
                // The only place known_hosts is written: after the user chose
                // Trust and Connect. `trust_host_key` itself refuses changed
                // and revoked keys.
                let trusted =
                    session::known_hosts_path().and_then(|path| trust_host_key(&path, &spec, &key));
                match trusted {
                    Ok(()) => {
                        self.focus_input(window, cx);
                        self.start(host, spec, window, cx);
                    }
                    Err(e) => self.fail(&e, &host, window, cx),
                }
            }
        }
    }
}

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
            State::Idle | State::Prompt { .. } => None,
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
            .children(recent_list);

        let prompt = match &self.state {
            State::Prompt { prompt, .. } => Some(prompt.clone()),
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
