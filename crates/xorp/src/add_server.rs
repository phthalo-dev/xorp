//! The add-server form (⌘⇧N), also used to edit a server.
//!
//! Submitting checks the form, then probes the server (`/version` over a
//! fresh handshake) on tokio while the form shows `Connecting…`. A
//! certificate the system doesn't trust opens the certificate prompt; Trust
//! probes again with only that certificate pinned. A changed certificate is
//! an error here, never trustable: that happens from the server's menu. On
//! success the server goes to [`Servers::add`] (or [`Servers::update`]),
//! which saves it and writes the secret to Keychain off the UI thread, and
//! the form emits [`AddServerEvent::Added`].
//!
//! The secret field is masked. It goes only to the probe and to `Servers`,
//! and no error shows it. Editing leaves it blank, meaning "keep the stored
//! one", which is then read from Keychain off the UI thread for the probe.
//!
//! Tab and Shift-Tab move through the fields and buttons, Enter submits (or
//! presses the focused button), Esc stops a probe or cancels.

use std::time::Duration;

use gpui::{
    App, AppContext, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight,
    InteractiveElement, IntoElement, ParentElement, Render, StatefulInteractiveElement, Styled,
    Subscription, Task, Window, div, prelude::FluentBuilder, px,
};
use proxmox_api::tls::{CertProblem, CertTrust, Fingerprint, ObservedTrust};
use proxmox_api::{ApiError, Secret};

use crate::host_key_prompt::{HostKeyPrompt, PromptEvent, button};
use crate::keymap::{ADD_SERVER_CONTEXT, CancelServer, FocusNext, FocusPrev, SubmitServer};
use crate::servers::{self, Servers};
use crate::settings::{ServerConfig, new_server_id};
use crate::text_input::TextInput;
use crate::theme::{ActiveThemeExt, TerminalTheme};
use crate::tree_shell::host_key;

/// How to make an API token, and the least it needs.
pub const TOKEN_HELP: &str = "\
Create an API token in Proxmox under Datacenter → Permissions → API Tokens.
Viewing needs PVEAuditor on /. Power actions need PVEVMUser (or VM.PowerMgmt) on /vms.
For config and snapshots: PVEVMAdmin on /vms (or VM.Config.*, VM.Snapshot, VM.Snapshot.Rollback).
With Privilege Separation on, the token needs its own ACL entries: it doesn't get the user's.";

pub const DEFAULT_PORT: u16 = 8006;
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const SPINNER_INTERVAL: Duration = Duration::from_millis(80);

/// The form's fields as typed. No `Debug`: it holds the secret.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct FormFields {
    pub host: String,
    pub port: String,
    pub token_id: String,
    pub secret: String,
    pub name: String,
}

/// A form that passed [`validate_form`].
#[derive(PartialEq, Eq)]
pub struct ValidForm {
    pub host: String,
    pub port: u16,
    pub token_id: String,
    /// The name, else the host.
    pub label: String,
    /// `None` when editing with the field left blank: keep the stored one.
    pub secret: Option<String>,
}

impl std::fmt::Debug for ValidForm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ValidForm")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("token_id", &self.token_id)
            .field("label", &self.label)
            .field("secret", &self.secret.as_ref().map(|_| "…"))
            .finish()
    }
}

/// Checks the form. A blank secret is allowed only when `editing`.
pub fn validate_form(fields: &FormFields, editing: bool) -> Result<ValidForm, String> {
    let host = fields.host.trim();
    if host.is_empty() {
        return Err("Enter the server's host name or address.".into());
    }
    if host.contains(char::is_whitespace) || host.contains('/') {
        return Err("The host is a name or address, like pve1.lan or 10.0.0.5.".into());
    }
    let port = match fields.port.trim().parse::<u16>() {
        Ok(port) if port > 0 => port,
        _ => return Err("The port is a number from 1 to 65535.".into()),
    };
    let token_id = fields.token_id.trim();
    if !valid_token_id(token_id) {
        return Err("The token ID looks like user@realm!tokenname.".into());
    }
    let secret = fields.secret.trim();
    let secret = match (secret.is_empty(), editing) {
        (true, true) => None,
        (true, false) => return Err("Enter the token secret.".into()),
        (false, _) => Some(secret.to_owned()),
    };
    let name = fields.name.trim();
    Ok(ValidForm {
        host: host.to_owned(),
        port,
        token_id: token_id.to_owned(),
        label: if name.is_empty() { host } else { name }.to_owned(),
        secret,
    })
}

/// `user@realm!tokenname`, each part non-empty, no spaces.
fn valid_token_id(id: &str) -> bool {
    let Some((userid, name)) = id.split_once('!') else {
        return false;
    };
    let Some((user, realm)) = userid.rsplit_once('@') else {
        return false;
    };
    [user, realm, name]
        .iter()
        .all(|part| !part.is_empty() && !part.contains(|c: char| c.is_whitespace() || c == '!'))
        && !name.contains('@')
}

/// What a failed probe shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// The certificate prompt, offering Trust.
    Untrusted {
        host: String,
        presented: Fingerprint,
    },
    /// An inline error, with no Trust button.
    Error(String),
}

/// An untrusted certificate offers Trust; everything else, a changed
/// certificate included, is an error in the API's own words.
pub fn failure(e: &ApiError) -> Failure {
    match e {
        ApiError::Cert {
            host,
            problem: CertProblem::Untrusted { presented },
        } => Failure::Untrusted {
            host: host.clone(),
            presented: *presented,
        },
        e => Failure::Error(e.message()),
    }
}

/// The config to save for `form`: a new server, or `editing` with its id
/// and node overrides kept. A new host (other than by case or spaces) or
/// port forgets the certificate (its trust becomes Unknown), so the probe
/// decides it again.
pub fn config_for(editing: Option<&ServerConfig>, form: &ValidForm) -> ServerConfig {
    let mut config = match editing {
        Some(existing) => {
            let mut c = existing.clone();
            // Hosts compare as `host_key`: re-casing one keeps the pin.
            if (host_key(&c.host), c.port) != (host_key(&form.host), form.port) {
                c.cert_sha256 = None;
                c.cert_system_trusted = false;
            }
            c
        }
        None => ServerConfig {
            id: new_server_id(),
            label: String::new(),
            host: String::new(),
            port: DEFAULT_PORT,
            token_id: String::new(),
            cert_sha256: None,
            cert_system_trusted: false,
            node_overrides: Default::default(),
            guests: Default::default(),
        },
    };
    config.label = form.label.clone();
    config.host = form.host.clone();
    config.port = form.port;
    config.token_id = form.token_id.clone();
    config
}

/// `base` with the trust a successful probe established: the certificate
/// the user trusted at the prompt (pinned), else one the system accepted.
pub fn with_probed_trust(
    mut base: ServerConfig,
    observed: &ObservedTrust,
    trusted_by_user: Option<Fingerprint>,
) -> ServerConfig {
    if let Some(fp) = trusted_by_user {
        base.record_trust(fp, false);
    } else if observed.accepted_by_system
        && let Some(fp) = observed.presented
    {
        base.record_trust(fp, true);
    }
    base
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddServerEvent {
    /// The server (this id) was added or updated.
    Added(String),
    /// Switch to the SSH-only connect form.
    SshOnly,
    Cancel,
}

/// One submit's server and the secret to probe it with.
struct Attempt {
    config: ServerConfig,
    secret: Secret,
    /// The secret was typed, so it is stored; else the stored one is kept.
    store_secret: bool,
}

impl Attempt {
    fn secret_copy(&self) -> Secret {
        Secret::new(self.secret.expose())
    }
}

enum State {
    Idle,
    Error(String),
    Connecting {
        host: String,
        frame: usize,
        _task: Task<()>,
        _spinner: Task<()>,
    },
    Prompt {
        attempt: Box<Attempt>,
        presented: Fingerprint,
        prompt: Entity<HostKeyPrompt>,
        _subscription: Subscription,
    },
}

/// The focusable controls in Tab order.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Control {
    Field(usize),
    SshOnly,
    Cancel,
    Submit,
}

pub struct AddServer {
    servers: Entity<Servers>,
    /// The server being edited; `None` adds one.
    editing: Option<ServerConfig>,
    /// Host, port, token ID, secret, name.
    inputs: [Entity<TextInput>; 5],
    focus_handle: FocusHandle,
    ssh_focus: FocusHandle,
    cancel_focus: FocusHandle,
    submit_focus: FocusHandle,
    /// What had focus when the probe started, given it back afterwards.
    return_focus: Option<FocusHandle>,
    state: State,
}

const HOST: usize = 0;
const PORT: usize = 1;
const TOKEN: usize = 2;
const SECRET: usize = 3;
const NAME: usize = 4;

impl EventEmitter<AddServerEvent> for AddServer {}

impl AddServer {
    /// The form for a new server, or for editing `editing` (prefilled, the
    /// secret blank). Focuses the host field.
    pub fn new(
        servers: Entity<Servers>,
        editing: Option<ServerConfig>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let theme = TerminalTheme::from_theme(cx.theme());
        let secret_hint = if editing.is_some() {
            "Leave blank to keep the current secret"
        } else {
            "Secret: xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx"
        };
        let placeholders = [
            "Host: e.g. pve1.lan or 10.0.0.5",
            "Port",
            "Token ID: user@realm!tokenname",
            secret_hint,
            "Name (optional): defaults to the host",
        ];
        let inputs: [Entity<TextInput>; 5] = std::array::from_fn(|i| {
            cx.new(|cx| {
                TextInput::new(placeholders[i], theme.foreground, theme.cursor, cx)
                    .masked(i == SECRET)
            })
        });
        let (port, values) = match &editing {
            Some(c) => (
                c.port.to_string(),
                [c.host.clone(), c.token_id.clone(), c.label.clone()],
            ),
            None => (DEFAULT_PORT.to_string(), Default::default()),
        };
        let [host, token, name] = values;
        for (i, text) in [(HOST, host), (PORT, port), (TOKEN, token), (NAME, name)] {
            if !text.is_empty() {
                inputs[i].update(cx, |input, cx| input.set_text(&text, window, cx));
            }
        }
        window.focus(&inputs[HOST].focus_handle(cx), cx);
        Self {
            servers,
            editing,
            inputs,
            focus_handle: cx.focus_handle(),
            ssh_focus: cx.focus_handle(),
            cancel_focus: cx.focus_handle(),
            submit_focus: cx.focus_handle(),
            return_focus: None,
            state: State::Idle,
        }
    }

    /// Focuses the host field, unless the certificate prompt is open (it
    /// keeps focus).
    pub fn focus_form(&self, window: &mut Window, cx: &mut App) {
        if !self.showing_prompt() {
            window.focus(&self.inputs[HOST].focus_handle(cx), cx);
        }
    }

    pub fn showing_prompt(&self) -> bool {
        matches!(self.state, State::Prompt { .. })
    }

    fn busy(&self) -> bool {
        matches!(self.state, State::Connecting { .. } | State::Prompt { .. })
    }

    fn controls(&self) -> Vec<Control> {
        let mut order: Vec<Control> = (0..self.inputs.len()).map(Control::Field).collect();
        if self.editing.is_none() {
            order.push(Control::SshOnly);
        }
        order.extend([Control::Cancel, Control::Submit]);
        order
    }

    fn handle(&self, control: Control, cx: &App) -> FocusHandle {
        match control {
            Control::Field(i) => self.inputs[i].focus_handle(cx),
            Control::SshOnly => self.ssh_focus.clone(),
            Control::Cancel => self.cancel_focus.clone(),
            Control::Submit => self.submit_focus.clone(),
        }
    }

    fn focused(&self, window: &Window, cx: &App) -> Option<Control> {
        self.controls()
            .into_iter()
            .find(|c| self.handle(*c, cx).is_focused(window))
    }

    fn focus_step(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let order = self.controls();
        let n = order.len();
        let next = match self
            .focused(window, cx)
            .and_then(|c| order.iter().position(|o| *o == c))
        {
            Some(i) if forward => (i + 1) % n,
            Some(i) => (i + n - 1) % n,
            None if forward => 0,
            None => n - 1,
        };
        window.focus(&self.handle(order[next], cx), cx);
        cx.notify();
    }

    fn focus_next(&mut self, _: &FocusNext, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_step(true, window, cx);
    }

    fn focus_prev(&mut self, _: &FocusPrev, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_step(false, window, cx);
    }

    /// Enter: presses the focused button, else submits.
    fn on_enter(&mut self, _: &SubmitServer, window: &mut Window, cx: &mut Context<Self>) {
        match self.focused(window, cx) {
            Some(Control::SshOnly) => self.ssh_only(cx),
            Some(Control::Cancel) => self.cancel(window, cx),
            _ => self.submit(window, cx),
        }
    }

    fn on_escape(&mut self, _: &CancelServer, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel(window, cx);
    }

    /// Stops a probe in progress; with none, asks to close.
    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.state, State::Connecting { .. }) {
            // Dropping the task drops the probe, which aborts it.
            self.state = State::Idle;
            self.restore_focus(window, cx);
            cx.notify();
        } else {
            cx.emit(AddServerEvent::Cancel);
        }
    }

    fn ssh_only(&mut self, cx: &mut Context<Self>) {
        if !self.busy() {
            cx.emit(AddServerEvent::SshOnly);
        }
    }

    fn fields(&self, cx: &App) -> FormFields {
        let text = |i: usize| self.inputs[i].read(cx).text().to_owned();
        FormFields {
            host: text(HOST),
            port: text(PORT),
            token_id: text(TOKEN),
            secret: text(SECRET),
            name: text(NAME),
        }
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        let form = match validate_form(&self.fields(cx), self.editing.is_some()) {
            Ok(form) => form,
            Err(message) => return self.show_error(message, cx),
        };
        let config = config_for(self.editing.as_ref(), &form);
        self.return_focus = window.focused(cx);
        let trust = config.trust();
        match form.secret {
            Some(secret) => {
                let attempt = Attempt {
                    config,
                    secret: Secret::new(secret),
                    store_secret: true,
                };
                self.probe(attempt, trust, None, window, cx);
            }
            None => self.probe_with_stored_secret(config, trust, window, cx),
        }
    }

    /// Editing with the secret left blank: reads the stored one (Keychain,
    /// off the UI thread), then probes with it.
    fn probe_with_stored_secret(
        &mut self,
        config: ServerConfig,
        trust: CertTrust,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let secrets = self.servers.read(cx).secrets();
        let account = config.id.clone();
        let read = cx
            .background_executor()
            .spawn(async move { secrets.get(&account) });
        let host = config.host.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let stored = read.await;
            let _ = this.update_in(cx, |view, window, cx| match stored {
                Ok(Some(secret)) => {
                    let attempt = Attempt {
                        config,
                        secret,
                        store_secret: false,
                    };
                    view.probe(attempt, trust, None, window, cx);
                }
                Ok(None) => view.fail(
                    "No API token secret is stored for this server. Enter it.".into(),
                    window,
                    cx,
                ),
                Err(e) => view.fail(
                    format!("Couldn't read the API token secret from Keychain: {e}"),
                    window,
                    cx,
                ),
            });
        });
        self.connecting(host, task, cx);
    }

    /// Probes `attempt`'s server with `trust` on tokio. `trusted_by_user`
    /// is the certificate the user just trusted (and `trust` pins).
    fn probe(
        &mut self,
        attempt: Attempt,
        trust: CertTrust,
        trusted_by_user: Option<Fingerprint>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let work = servers::probe(attempt.config.endpoint(), attempt.secret_copy(), trust);
        let host = attempt.config.host.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.finish(attempt, trusted_by_user, result, window, cx);
            });
        });
        self.connecting(host, task, cx);
    }

    fn connecting(&mut self, host: String, task: Task<()>, cx: &mut Context<Self>) {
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
        attempt: Attempt,
        trusted_by_user: Option<Fingerprint>,
        result: Result<(proxmox_api::Version, ObservedTrust), ApiError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let observed = match result {
            Ok((_version, observed)) => observed,
            Err(e) => {
                return match failure(&e) {
                    Failure::Untrusted { host, presented } if trusted_by_user.is_none() => {
                        self.open_prompt(attempt, host, presented, window, cx)
                    }
                    Failure::Untrusted { .. } => self.fail(e.message(), window, cx),
                    Failure::Error(message) => self.fail(message, window, cx),
                };
            }
        };
        let config = with_probed_trust(attempt.config, &observed, trusted_by_user);
        let id = config.id.clone();
        let secret = attempt.secret;
        let editing = self.editing.is_some();
        let store = attempt.store_secret;
        self.servers.update(cx, |servers, cx| {
            if editing {
                servers.update(config, store.then_some(secret), cx);
            } else {
                servers.add(config, secret, cx);
            }
        });
        self.state = State::Idle;
        cx.emit(AddServerEvent::Added(id));
        cx.notify();
    }

    fn open_prompt(
        &mut self,
        attempt: Attempt,
        host: String,
        presented: Fingerprint,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let fingerprint = presented.to_string();
        let prompt = cx.new(|cx| HostKeyPrompt::certificate(&host, &fingerprint, cx));
        let subscription = cx.subscribe_in(&prompt, window, |view, _, event, window, cx| {
            view.on_prompt(*event, window, cx);
        });
        window.focus(&prompt.focus_handle(cx), cx);
        self.state = State::Prompt {
            attempt: Box::new(attempt),
            presented,
            prompt,
            _subscription: subscription,
        };
        cx.notify();
    }

    fn on_prompt(&mut self, event: PromptEvent, window: &mut Window, cx: &mut Context<Self>) {
        let State::Prompt {
            attempt, presented, ..
        } = std::mem::replace(&mut self.state, State::Idle)
        else {
            return;
        };
        self.restore_focus(window, cx);
        match event {
            PromptEvent::Cancel => cx.notify(),
            PromptEvent::Trust => self.probe(
                *attempt,
                CertTrust::Pinned(presented),
                Some(presented),
                window,
                cx,
            ),
        }
    }

    fn fail(&mut self, message: String, window: &mut Window, cx: &mut Context<Self>) {
        self.restore_focus(window, cx);
        self.show_error(message, cx);
    }

    fn show_error(&mut self, message: String, cx: &mut Context<Self>) {
        self.state = State::Error(message);
        cx.notify();
    }

    fn restore_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.return_focus.take() {
            Some(handle) => window.focus(&handle, cx),
            None => window.focus(&self.inputs[HOST].focus_handle(cx), cx),
        }
    }

    fn field(&self, label: &'static str, i: usize, theme: &TerminalTheme) -> gpui::Div {
        div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(theme.ansi[8])
                    .child(label),
            )
            .child(
                div()
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(theme.selection)
                    .bg(theme.ansi[0].opacity(0.5))
                    .child(self.inputs[i].clone()),
            )
    }
}

impl Focusable for AddServer {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for AddServer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = TerminalTheme::from_theme(cx.theme());
        let muted = theme.ansi[8];

        let status = match &self.state {
            State::Connecting { host, frame, .. } => Some(div().child(format!(
                "{} Connecting to {host}…",
                SPINNER[frame % SPINNER.len()]
            ))),
            State::Error(message) => Some(
                div()
                    .text_color(theme.ansi[1])
                    .text_size(px(13.))
                    .children(message.lines().map(|l| div().child(l.to_owned()))),
            ),
            State::Idle | State::Prompt { .. } => None,
        };

        let title = match &self.editing {
            Some(c) => format!("Edit {}", c.label),
            None => "Add a Proxmox server".to_owned(),
        };
        let submit_label = if self.editing.is_some() {
            "Save"
        } else {
            "Add"
        };

        let ssh_only = self.editing.is_none().then(|| {
            let focused = self.ssh_focus.is_focused(window);
            div()
                .id("ssh-only")
                .track_focus(&self.ssh_focus)
                .px(px(4.))
                .py(px(6.))
                .rounded(px(4.))
                .border_2()
                .border_color(if focused {
                    theme.cursor
                } else {
                    gpui::transparent_black()
                })
                .text_color(theme.ansi[12])
                .cursor_pointer()
                .hover(|s| s.underline())
                .child("SSH only…")
                .on_click(cx.listener(|view, _, _, cx| view.ssh_only(cx)))
        });
        let cancel = button(
            "add-server-cancel",
            "Cancel".into(),
            &self.cancel_focus,
            self.cancel_focus.is_focused(window),
            theme.selection,
            &theme,
        )
        .on_click(cx.listener(|view, _, window, cx| view.cancel(window, cx)));
        let submit = button(
            "add-server-submit",
            submit_label.into(),
            &self.submit_focus,
            self.submit_focus.is_focused(window),
            theme.ansi[4].opacity(0.45),
            &theme,
        )
        .on_click(cx.listener(|view, _, window, cx| view.submit(window, cx)));

        let form = div()
            .key_context(ADD_SERVER_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::on_enter))
            .on_action(cx.listener(Self::on_escape))
            .on_action(cx.listener(Self::focus_next))
            .on_action(cx.listener(Self::focus_prev))
            .w(px(520.))
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .text_size(px(20.))
                    .font_weight(FontWeight::BOLD)
                    .child(title),
            )
            .child(
                div()
                    .flex()
                    .gap(px(10.))
                    .child(self.field("Host", HOST, &theme).flex_1())
                    .child(self.field("Port", PORT, &theme).w(px(90.))),
            )
            .child(self.field("API token ID", TOKEN, &theme))
            .child(self.field("API token secret", SECRET, &theme))
            .child(self.field("Name", NAME, &theme))
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(muted)
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .children(TOKEN_HELP.lines().map(|l| div().child(l))),
            )
            .children(status)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .children(ssh_only)
                    .child(div().flex_1())
                    .child(cancel)
                    .child(submit),
            );

        let prompt = match &self.state {
            State::Prompt { prompt, .. } => Some(prompt.clone()),
            _ => None,
        };

        // The prompt sits outside the form's key context so Enter there
        // never submits.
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    #[test]
    fn help_names_config_and_snapshot_permissions() {
        assert!(TOKEN_HELP.lines().any(|l| l
            == "For config and snapshots: PVEVMAdmin on /vms (or VM.Config.*, VM.Snapshot, \
                VM.Snapshot.Rollback)."));
    }

    fn fields() -> FormFields {
        FormFields {
            host: "pve1.lan".into(),
            port: "8006".into(),
            token_id: "root@pam!xorp".into(),
            secret: "0b1c5e2a-aaaa-bbbb-cccc-1234567890ab".into(),
            name: String::new(),
        }
    }

    fn fp(byte: u8) -> Fingerprint {
        let hex = vec![format!("{byte:02X}"); 32].join(":");
        hex.parse().unwrap()
    }

    #[test]
    fn validate_form() {
        let ok = super::validate_form(&fields(), false).unwrap();
        assert_eq!(ok.host, "pve1.lan");
        assert_eq!(ok.port, 8006);
        assert_eq!(ok.token_id, "root@pam!xorp");
        assert_eq!(ok.label, "pve1.lan", "the label defaults to the host");
        assert_eq!(
            ok.secret.as_deref(),
            Some("0b1c5e2a-aaaa-bbbb-cccc-1234567890ab")
        );

        let named = FormFields {
            name: "  Lab  ".into(),
            host: "  pve1.lan ".into(),
            ..fields()
        };
        let named = super::validate_form(&named, false).unwrap();
        assert_eq!(named.label, "Lab");
        assert_eq!(named.host, "pve1.lan");

        for host in ["", "   ", "pve 1"] {
            let f = FormFields {
                host: host.into(),
                ..fields()
            };
            assert!(super::validate_form(&f, false).is_err(), "host {host:?}");
        }
        for port in ["", "0", "65536", "-1", "80a", "99999999"] {
            let f = FormFields {
                port: port.into(),
                ..fields()
            };
            assert!(super::validate_form(&f, false).is_err(), "port {port:?}");
        }
        for port in ["1", "65535", " 443 "] {
            let f = FormFields {
                port: port.into(),
                ..fields()
            };
            assert!(super::validate_form(&f, false).is_ok(), "port {port:?}");
        }
        for token in [
            "",
            "root@pam",
            "root!xorp",
            "@pam!xorp",
            "root@!xorp",
            "root@pam!",
            "root@pam!x!y",
            "root @pam!xorp",
        ] {
            let f = FormFields {
                token_id: token.into(),
                ..fields()
            };
            assert!(super::validate_form(&f, false).is_err(), "token {token:?}");
        }
        assert!(
            super::validate_form(
                &FormFields {
                    token_id: "xorp@pve!viewer-1".into(),
                    ..fields()
                },
                false
            )
            .is_ok()
        );

        let blank = FormFields {
            secret: "  ".into(),
            ..fields()
        };
        assert!(super::validate_form(&blank, false).is_err(), "add needs it");
        let kept = super::validate_form(&blank, true).unwrap();
        assert_eq!(kept.secret, None, "edit keeps the stored one");
    }

    #[test]
    fn validation_errors_never_echo_the_secret() {
        let secret = "s3cr3t-value";
        for f in [
            FormFields {
                host: String::new(),
                secret: secret.into(),
                ..fields()
            },
            FormFields {
                port: "x".into(),
                secret: secret.into(),
                ..fields()
            },
            FormFields {
                token_id: "nope".into(),
                secret: secret.into(),
                ..fields()
            },
        ] {
            let e = super::validate_form(&f, false).unwrap_err();
            assert!(!e.contains(secret), "{e}");
        }
        let ok = super::validate_form(
            &FormFields {
                secret: secret.into(),
                ..fields()
            },
            false,
        )
        .unwrap();
        assert!(!format!("{ok:?}").contains(secret));
    }

    #[test]
    fn form_errors_use_api_wording() {
        let host = "pve1.lan".to_owned();
        let cases = [
            (
                ApiError::Unauthorized { host: host.clone() },
                "Proxmox rejected the API token for pve1.lan. Check the token ID and secret.",
            ),
            (
                ApiError::Forbidden {
                    host: host.clone(),
                    reason: "Permission check failed (/, Sys.Audit)".into(),
                },
                "The API token can't do that on pve1.lan: Permission check failed (/, Sys.Audit)",
            ),
            (
                ApiError::Timeout { host: host.clone() },
                "pve1.lan didn't answer within 10 seconds.",
            ),
            (
                ApiError::Connect {
                    host: host.clone(),
                    detail: "connection refused".into(),
                },
                "Couldn't reach pve1.lan: connection refused",
            ),
        ];
        for (e, text) in cases {
            assert_eq!(failure(&e), Failure::Error(text.into()));
        }

        let untrusted = ApiError::Cert {
            host: host.clone(),
            problem: CertProblem::Untrusted {
                presented: fp(0xAB),
            },
        };
        assert_eq!(
            failure(&untrusted),
            Failure::Untrusted {
                host,
                presented: fp(0xAB)
            }
        );
    }

    #[test]
    fn mismatch_is_not_trustable_here() {
        let e = ApiError::Cert {
            host: "pve1.lan".into(),
            problem: CertProblem::Mismatch {
                expected: fp(0x11),
                presented: fp(0x22),
            },
        };
        let Failure::Error(text) = failure(&e) else {
            panic!("a mismatch must not offer Trust");
        };
        assert_eq!(
            text,
            format!(
                "The certificate for pve1.lan changed. Expected {}, got {}. \
                 Xorp won't connect until you trust the new one from the server's menu.",
                fp(0x11),
                fp(0x22)
            )
        );
    }

    fn config() -> ServerConfig {
        ServerConfig {
            id: "0123456789ab".into(),
            label: "pve1.lan".into(),
            host: "pve1.lan".into(),
            port: 8006,
            token_id: "root@pam!xorp".into(),
            cert_sha256: None,
            cert_system_trusted: false,
            node_overrides: BTreeMap::new(),
            guests: Default::default(),
        }
    }

    #[test]
    fn trust_recorded_from_probe() {
        // Trusted at the prompt, then re-probed pinned: pinned.
        let pinned_probe = ObservedTrust {
            presented: Some(fp(0xAA)),
            problem: None,
            accepted_by_system: false,
        };
        let c = with_probed_trust(config(), &pinned_probe, Some(fp(0xAA)));
        assert_eq!(c.cert_sha256, Some(fp(0xAA).to_string()));
        assert!(!c.cert_system_trusted);

        // First probe accepted by the system: system-trusted.
        let system = ObservedTrust {
            presented: Some(fp(0xBB)),
            problem: None,
            accepted_by_system: true,
        };
        let c = with_probed_trust(config(), &system, None);
        assert_eq!(c.cert_sha256, Some(fp(0xBB).to_string()));
        assert!(c.cert_system_trusted);

        // An existing pin that still matched: unchanged.
        let mut pinned = config();
        pinned.record_trust(fp(0xCC), false);
        let still = ObservedTrust {
            presented: Some(fp(0xCC)),
            problem: None,
            accepted_by_system: false,
        };
        assert_eq!(with_probed_trust(pinned.clone(), &still, None), pinned);
    }

    /// Deferred from Task 6: editing keeps the stored certificate only
    /// while the host and port stay the same.
    #[test]
    fn config_for_keeps_the_pin_only_at_the_same_address() {
        let mut existing = config();
        existing.record_trust(fp(0xAA), false);
        existing
            .node_overrides
            .insert("pve2".into(), "pve2.lan".into());
        let form = |host: &str, port: u16, label: &str| ValidForm {
            host: host.into(),
            port,
            token_id: "root@pam!other".into(),
            label: label.into(),
            secret: None,
        };

        let same = config_for(Some(&existing), &form("pve1.lan", 8006, "Lab"));
        assert_eq!(same.cert_sha256, Some(fp(0xAA).to_string()));
        assert_eq!(same.trust(), CertTrust::Pinned(fp(0xAA)));
        assert_eq!(same.id, existing.id, "the id is kept");
        assert_eq!(same.label, "Lab", "the label is edited");
        assert_eq!(same.token_id, "root@pam!other");
        assert_eq!(same.node_overrides, existing.node_overrides);

        let host = config_for(Some(&existing), &form("pve2.lan", 8006, "Lab"));
        assert_eq!(host.cert_sha256, None);
        assert!(!host.cert_system_trusted);
        assert_eq!(host.trust(), CertTrust::Unknown);
        assert_eq!(host.id, existing.id);

        // Only re-cased: the same host, so the pin stays.
        let recased = config_for(Some(&existing), &form(" PVE1.lan", 8006, "Lab"));
        assert_eq!(recased.trust(), CertTrust::Pinned(fp(0xAA)));

        let port = config_for(Some(&existing), &form("pve1.lan", 8007, "Lab"));
        assert_eq!(port.cert_sha256, None);
        assert_eq!(port.trust(), CertTrust::Unknown);

        let mut system = config();
        system.record_trust(fp(0xBB), true);
        let moved = config_for(Some(&system), &form("pve2.lan", 8006, "Lab"));
        assert!(
            !moved.cert_system_trusted,
            "a system trust is forgotten too"
        );
        assert_eq!(moved.trust(), CertTrust::Unknown);

        let new = config_for(None, &form("pve9.lan", 8006, "pve9.lan"));
        assert_eq!(new.trust(), CertTrust::Unknown);
        assert_eq!(new.id.len(), 12);
    }
}

#[cfg(test)]
mod view_tests {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::Arc;

    use gpui::{AppContext, TestAppContext};
    use proxmox_api::{MemorySecrets, SecretStore};

    use super::*;

    #[test]
    fn form_errors_inline_and_links_emit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let mut cx = TestAppContext::single();
        let store: Arc<dyn SecretStore> = Arc::new(MemorySecrets::new());
        let servers = cx.new(|cx| Servers::new(Some(path.clone()), store, cx));
        let window = cx.add_window(|window, cx| AddServer::new(servers.clone(), None, window, cx));
        let view = window.root(&mut cx).unwrap();
        let events = Rc::new(RefCell::new(Vec::new()));
        let seen = events.clone();
        cx.update(|cx| {
            cx.subscribe(&view, move |_, e: &AddServerEvent, _| {
                seen.borrow_mut().push(e.clone())
            })
            .detach()
        });

        // Port prefilled, host blank: an inline error, nothing probed.
        window
            .update(&mut cx, |v, window, cx| {
                assert_eq!(v.fields(cx).port, "8006");
                v.inputs[SECRET].update(cx, |i, cx| i.set_text("s3cr3t", window, cx));
                v.submit(window, cx);
                let State::Error(message) = &v.state else {
                    panic!("expected an inline error");
                };
                assert!(!message.contains("s3cr3t"));
            })
            .unwrap();
        cx.run_until_parked();
        assert_eq!(servers.read_with(&cx, |s, _| s.iter().count()), 0);

        window
            .update(&mut cx, |v, window, cx| {
                v.ssh_only(cx);
                v.cancel(window, cx);
            })
            .unwrap();
        cx.run_until_parked();
        assert_eq!(
            *events.borrow(),
            vec![AddServerEvent::SshOnly, AddServerEvent::Cancel]
        );
    }

    #[test]
    fn unreachable_server_shows_api_wording() {
        // A port nothing listens on: refused at once, on this machine only.
        let port = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port()
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let mut cx = TestAppContext::single();
        let store: Arc<dyn SecretStore> = Arc::new(MemorySecrets::new());
        let servers = cx.new(|cx| Servers::new(Some(path.clone()), store, cx));
        let window = cx.add_window(|window, cx| AddServer::new(servers.clone(), None, window, cx));
        window
            .update(&mut cx, |v, window, cx| {
                for (i, text) in [
                    (HOST, "127.0.0.1".to_owned()),
                    (PORT, port.to_string()),
                    (TOKEN, "root@pam!xorp".to_owned()),
                    (SECRET, "s3cr3t".to_owned()),
                ] {
                    v.inputs[i].update(cx, |input, cx| input.set_text(&text, window, cx));
                }
                v.submit(window, cx);
                assert!(matches!(v.state, State::Connecting { .. }));
            })
            .unwrap();

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let message = loop {
            cx.run_until_parked();
            let error = window
                .update(&mut cx, |v, _, _| match &v.state {
                    State::Error(m) => Some(m.clone()),
                    _ => None,
                })
                .unwrap();
            if let Some(m) = error {
                break m;
            }
            assert!(std::time::Instant::now() < deadline, "no answer");
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        assert!(
            message.starts_with("Couldn't reach 127.0.0.1: "),
            "{message}"
        );
        assert!(!message.contains("s3cr3t"));
        assert_eq!(servers.read_with(&cx, |s, _| s.iter().count()), 0);
    }
}
