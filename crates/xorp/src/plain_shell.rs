//! `PlainShell`: M1's connection lifecycle around one `TerminalPane` over a
//! PTY. It runs the output pump, owns the status, reconnect, the host key
//! prompt and "back to connect"; the pane does the rest (screen, input,
//! selection, find, links).
//!
//! When the session ends the last screen stays visible; the Terminal panel
//! veils it under a "Disconnected" banner ([`PlainShell::banner_text`]). Reconnect (⌘R or the banner button) opens a new PTY
//! to the same `HostSpec` and gives the pane a fresh model and the new
//! channel. If the host key is now unknown or changed, the shared host key
//! prompt opens over the terminal for exactly the presented key. "Back to
//! connect" (⌘⇧N or the banner button) asks the workspace to drop this node
//! and open the SSH connect overlay, prefilled with its host.
//!
//! Reconnect (⌘R) and add-server (⌘⇧N) are workspace bindings; their
//! listeners here sit on this view's root, an ancestor of the pane, so the
//! actions reach them first from the focused pane. While connected, ⌘⇧N
//! goes on to the workspace as a plain add-server.
//!
//! The window title belongs to the workspace (the active tab's label), so
//! titles set by the remote side are not shown.

use async_channel::Receiver;
use gpui::{
    App, AppContext, Context, Entity, EventEmitter, FocusHandle, Focusable, InteractiveElement,
    IntoElement, ParentElement, Render, StyleRefinement, Styled, Task, Window, div, px,
};
use xorp_ssh::{HostSpec, PtyChannel, PtyEvent, SshError};

use crate::host_key_prompt::{PendingTrust, PromptEvent};
use crate::keymap::{AddServer, Reconnect};
use crate::session::{self, OpenFailure, SshEnv, error_message};
use crate::terminal::pump::{Batch, run_pump, yield_to_ui};
use crate::terminal::{INITIAL_SIZE, PaneIo, TerminalPane};
use crate::theme::ActiveThemeExt;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TerminalStatus {
    Connecting,
    Connected,
    Disconnected(String),
}

/// Requests for the window's root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TerminalEvent {
    /// Leave this (disconnected) session for the connect screen, with `host`
    /// pre-filled.
    BackToConnect { host: String },
}

pub struct PlainShell {
    /// The host as the user typed it, for messages and the window title.
    host: String,
    spec: HostSpec,
    pane: Entity<TerminalPane>,
    status: TerminalStatus,
    /// The host key prompt, open after a reconnect met an unknown key.
    host_key: Option<PendingTrust>,
    /// A one-line notice above the terminal (why this is a plain shell).
    notice: Option<String>,
    _pump: Task<()>,
    _reconnect: Option<Task<()>>,
}

impl EventEmitter<TerminalEvent> for PlainShell {}

impl PlainShell {
    /// `channel` was opened at `INITIAL_SIZE`; the first layout corrects it.
    pub fn new(
        channel: PtyChannel,
        host: String,
        spec: HostSpec,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let pump = Self::start_pump(channel.events.clone(), window, cx);
        let pane = cx.new(|cx| TerminalPane::new(PaneIo::Pty(channel), INITIAL_SIZE, window, cx));
        Self {
            host,
            spec,
            pane,
            status: TerminalStatus::Connected,
            host_key: None,
            notice: None,
            _pump: pump,
            _reconnect: None,
        }
    }

    fn start_pump(
        events: Receiver<PtyEvent>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        cx.spawn_in(window, async move |this, cx| {
            let (apply_cx, yield_cx) = (cx.clone(), cx.clone());
            run_pump(
                &events,
                move |batch| {
                    let mut cx = apply_cx.clone();
                    this.update_in(&mut cx, |shell, window, cx| {
                        shell.apply_batch(batch, window, cx);
                    })
                    .is_ok()
                },
                move || yield_to_ui(yield_cx.clone()),
            )
            .await;
        })
    }

    /// Output first, then the close: the pane keeps the last screen and
    /// drops input from here on.
    fn apply_batch(&mut self, batch: Batch, window: &mut Window, cx: &mut Context<Self>) {
        self.pane
            .update(cx, |pane, cx| pane.feed(&batch.data, window, cx));
        if let Some(reason) = batch.closed {
            self.pane
                .update(cx, |pane, _| pane.set_io(PaneIo::Detached));
            self.set_status(TerminalStatus::Disconnected(reason), cx);
        }
    }

    fn reconnect(&mut self, _: &Reconnect, window: &mut Window, cx: &mut Context<Self>) {
        self.start_reconnect(window, cx);
    }

    /// Only from `Disconnected` with no prompt open; shows `Connecting`
    /// until the attempt ends.
    pub fn start_reconnect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_disconnected() {
            return;
        }
        let open = session::spawn_open(
            SshEnv::global(cx),
            self.spec.clone(),
            self.pane.read(cx).size(),
        );
        self.await_open(open, window, cx);
    }

    /// `Connecting` until `open` ends: attached, or back to the banner
    /// (and the prompt, for a host key).
    fn await_open(
        &mut self,
        open: impl Future<Output = Result<PtyChannel, SshError>> + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self._reconnect = Some(cx.spawn_in(window, async move |this, cx| {
            let result = open.await;
            let _ = this.update_in(cx, |shell, window, cx| {
                shell._reconnect = None;
                match result {
                    Ok(channel) => shell.attach(channel, window, cx),
                    Err(e) => shell.reconnect_failed(e, window, cx),
                }
            });
        }));
        self.set_status(TerminalStatus::Connecting, cx);
    }

    /// Back to the Disconnected banner; an unknown or changed host key also
    /// opens the prompt (a reconnect here is always the user's). A revoked
    /// key only ever gets the banner text.
    fn reconnect_failed(&mut self, e: SshError, window: &mut Window, cx: &mut Context<Self>) {
        let message = error_message(&e, &self.host);
        let failure = OpenFailure::from_error(e, &self.host);
        if !matches!(failure, OpenFailure::Failed(_)) {
            self.pane.update(cx, |pane, cx| pane.dismiss_find(cx));
            self.host_key = PendingTrust::open(
                self.host.clone(),
                self.spec.clone(),
                failure,
                window,
                cx,
                Self::on_host_key_answer,
            )
            .ok();
        }
        self.set_status(TerminalStatus::Disconnected(message), cx);
    }

    /// Cancel leaves the Disconnected banner and writes nothing; Trust
    /// writes the presented key to known_hosts (on tokio) and reconnects.
    fn on_host_key_answer(
        &mut self,
        event: PromptEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pending) = self.host_key.take() else {
            return;
        };
        window.focus(&self.focus_handle(cx), cx);
        match event {
            PromptEvent::Cancel => cx.notify(),
            PromptEvent::Trust => {
                let (_, _, connecting) = pending.trust(SshEnv::global(cx));
                let size = self.pane.read(cx).size();
                self.await_open(
                    async move { session::spawn_open_pty(connecting.await?, size).await },
                    window,
                    cx,
                );
            }
        }
    }

    fn is_disconnected(&self) -> bool {
        matches!(self.status, TerminalStatus::Disconnected(_)) && self.host_key.is_none()
    }

    /// ⌘⇧N: back to connect while disconnected, else the workspace's
    /// add-server.
    fn add_server(&mut self, _: &AddServer, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_disconnected() {
            self.request_connect_screen(cx);
        } else {
            cx.propagate();
        }
    }

    /// Only while disconnected: a live session is never dropped this way.
    pub fn request_connect_screen(&mut self, cx: &mut Context<Self>) {
        if self.is_disconnected() {
            cx.emit(TerminalEvent::BackToConnect {
                host: self.host.clone(),
            });
        }
    }

    /// A fresh model and pump for a new channel, at the current grid size.
    fn attach(&mut self, channel: PtyChannel, window: &mut Window, cx: &mut Context<Self>) {
        self._pump = Self::start_pump(channel.events.clone(), window, cx);
        self.pane.update(cx, |pane, cx| {
            pane.replace_model(cx);
            pane.set_io(PaneIo::Pty(channel));
        });
        self.set_status(TerminalStatus::Connected, cx);
    }

    /// Shows `notice` as one line above the terminal, or removes it.
    pub fn set_notice(&mut self, notice: Option<String>) {
        self.notice = notice;
    }

    /// The Terminal panel veils the screen and shows [`Self::banner_text`]
    /// whenever the session is not connected.
    pub fn set_status(&mut self, s: TerminalStatus, cx: &mut Context<Self>) {
        self.status = s;
        cx.notify();
    }

    /// The line the Terminal panel shows over the screen while not
    /// connected; `None` while connected.
    pub fn banner_text(&self) -> Option<String> {
        match &self.status {
            TerminalStatus::Connected => None,
            TerminalStatus::Connecting => Some("Connecting…".to_string()),
            TerminalStatus::Disconnected(reason) => Some(format!("Disconnected: {reason}")),
        }
    }

    /// Back to connect and Reconnect are offered: disconnected, and not
    /// while the host key prompt is open (it is the way forward).
    pub fn offers_actions(&self) -> bool {
        self.is_disconnected()
    }
}

impl Focusable for PlainShell {
    /// The pane's: focusing the shell focuses its terminal.
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.pane.read(cx).focus_handle(cx)
    }
}

impl Render for PlainShell {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let c = &theme.colors;
        // With a notice, a column: the notice's line, then the terminal.
        let body = match &self.notice {
            None => self.pane.clone().into_any_element(),
            Some(text) => div()
                .size_full()
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex_none()
                        .px(px(10.))
                        .py(px(4.))
                        .bg(c.elevated_surface_background)
                        .text_color(c.text)
                        .text_size(px(13.))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(text.clone()),
                )
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        // Redrawn only when the pane notifies (or on focus
                        // and resize): not on every window notify.
                        .child(
                            self.pane
                                .clone()
                                .cached(StyleRefinement::default().size_full()),
                        ),
                )
                .into_any_element(),
        };

        // The prompt sits outside the pane's Terminal key context, so no
        // terminal binding or key handler sees keys while it is focused.
        div()
            .relative()
            .size_full()
            .on_action(cx.listener(Self::reconnect))
            .on_action(cx.listener(Self::add_server))
            .child(body)
            .children(self.host_key.as_ref().map(PendingTrust::prompt))
    }
}
