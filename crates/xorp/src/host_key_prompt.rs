//! Modal asking whether to trust an unknown host key, and [`PendingTrust`],
//! the one path from that modal to known_hosts, shared by the connect screen
//! and the terminal's reconnect.
//!
//! Focus starts on the dialog itself, not a button, and the dialog binds no
//! Enter: trusting takes a click, or Tab to **Trust and Connect** and then
//! Enter/Space on it. Escape cancels.

use gpui::{
    App, AppContext, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight, Hsla,
    InteractiveElement, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Subscription, Window, div, px,
};
use xorp_ssh::{HostSpec, PublicKey, SshError, trust_host_key};

use crate::keymap::{CancelPrompt, FocusNext, FocusPrev, HOST_KEY_PROMPT_CONTEXT};
use crate::session;
use crate::theme::TerminalTheme;

/// An open prompt for one presented host key. The owner renders `prompt()`
/// outside its own key context (so no Enter binding of the screen behind can
/// fire) and, when the user answers, takes this out and calls [`trust`] only
/// for [`PromptEvent::Trust`].
///
/// [`trust`]: PendingTrust::trust
pub struct PendingTrust {
    host: String,
    spec: HostSpec,
    key: Box<PublicKey>,
    prompt: Entity<HostKeyPrompt>,
    _subscription: Subscription,
}

impl PendingTrust {
    /// Show the prompt for `key` (exactly the key the server presented) and
    /// focus it. `on_answer` gets the user's choice.
    pub fn open<V: 'static>(
        host: String,
        spec: HostSpec,
        fingerprint: &str,
        key: Box<PublicKey>,
        window: &mut Window,
        cx: &mut Context<V>,
        on_answer: impl Fn(&mut V, PromptEvent, &mut Window, &mut Context<V>) + 'static,
    ) -> Self {
        let prompt = cx.new(|cx| HostKeyPrompt::new(&host, fingerprint, cx));
        let subscription = cx.subscribe_in(&prompt, window, move |view, _, event, window, cx| {
            on_answer(view, *event, window, cx);
        });
        window.focus(&prompt.focus_handle(cx), cx);
        Self {
            host,
            spec,
            key,
            prompt,
            _subscription: subscription,
        }
    }

    pub fn prompt(&self) -> Entity<HostKeyPrompt> {
        self.prompt.clone()
    }

    /// Append the presented key to known_hosts: the app's only write to it,
    /// reached only from a Trust click. `trust_host_key` itself refuses
    /// changed and revoked keys. Gives back the host and spec to connect to.
    pub fn trust(self) -> Result<(String, HostSpec), (String, SshError)> {
        let trusted = session::known_hosts_path()
            .and_then(|path| trust_host_key(&path, &self.spec, &self.key));
        match trusted {
            Ok(()) => Ok((self.host, self.spec)),
            Err(e) => Err((self.host, e)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptEvent {
    Trust,
    Cancel,
}

pub struct HostKeyPrompt {
    host: SharedString,
    fingerprint: SharedString,
    focus_handle: FocusHandle,
    trust_focus: FocusHandle,
    cancel_focus: FocusHandle,
}

impl EventEmitter<PromptEvent> for HostKeyPrompt {}

impl HostKeyPrompt {
    pub fn new(host: &str, fingerprint: &str, cx: &mut Context<Self>) -> Self {
        Self {
            host: host.to_owned().into(),
            fingerprint: fingerprint.to_owned().into(),
            focus_handle: cx.focus_handle(),
            trust_focus: cx.focus_handle(),
            cancel_focus: cx.focus_handle(),
        }
    }

    fn cancel(&mut self, _: &CancelPrompt, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(PromptEvent::Cancel);
    }

    /// Cycle within the dialog only; the screen behind it is inert.
    fn focus_step(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        // Cancel first: Tab must never land on Trust before the safe choice.
        let order = [&self.cancel_focus, &self.trust_focus];
        let current = order.iter().position(|h| h.is_focused(window));
        let next = match (current, forward) {
            (None, true) | (Some(1), true) => 0,
            (None, false) | (Some(0), false) => 1,
            (Some(i), true) => i + 1,
            (Some(i), _) => i - 1,
        };
        window.focus(order[next], cx);
        cx.notify();
    }

    fn focus_next(&mut self, _: &FocusNext, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_step(true, window, cx);
    }

    fn focus_prev(&mut self, _: &FocusPrev, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_step(false, window, cx);
    }
}

impl Focusable for HostKeyPrompt {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

fn button(
    id: &'static str,
    label: &'static str,
    focus: &FocusHandle,
    focused: bool,
    fill: Hsla,
    theme: &TerminalTheme,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .track_focus(focus)
        .px(px(14.))
        .py(px(6.))
        .rounded(px(5.))
        .border_2()
        .border_color(if focused { theme.cursor } else { fill })
        .bg(fill)
        .text_color(theme.ansi[15])
        .cursor_pointer()
        .child(label)
}

impl Render for HostKeyPrompt {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = TerminalTheme::default_dark();
        let mono = "Menlo";
        let trust = button(
            "trust-host-key",
            "Trust and Connect",
            &self.trust_focus,
            self.trust_focus.is_focused(window),
            theme.ansi[4].opacity(0.45),
            &theme,
        )
        .on_click(cx.listener(|_, _, _, cx| cx.emit(PromptEvent::Trust)));
        let cancel = button(
            "cancel-host-key",
            "Cancel",
            &self.cancel_focus,
            self.cancel_focus.is_focused(window),
            theme.selection,
            &theme,
        )
        .on_click(cx.listener(|_, _, _, cx| cx.emit(PromptEvent::Cancel)));

        // Backdrop: dims and blocks the connect screen.
        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(gpui::black().opacity(0.55))
            .occlude()
            .child(
                div()
                    .key_context(HOST_KEY_PROMPT_CONTEXT)
                    .track_focus(&self.focus_handle)
                    .on_action(cx.listener(Self::cancel))
                    .on_action(cx.listener(Self::focus_next))
                    .on_action(cx.listener(Self::focus_prev))
                    .w(px(520.))
                    .p(px(20.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(theme.selection)
                    .bg(theme.background)
                    .text_color(theme.foreground)
                    .text_size(px(14.))
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .child(
                        div()
                            .font_weight(FontWeight::BOLD)
                            .child("Unknown host key"),
                    )
                    .child(div().child(format!(
                        "The authenticity of host {} can't be established.",
                        self.host
                    )))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(6.))
                            .child("Key fingerprint:")
                            .child(div().font_family(mono).child(self.fingerprint.clone())),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(theme.ansi[8])
                            .child("Trusting adds this key to ~/.ssh/known_hosts."),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap(px(8.))
                            .child(cancel)
                            .child(trust),
                    ),
            )
    }
}
