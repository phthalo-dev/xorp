//! Modal asking whether to trust an unknown or changed host key, and
//! [`PendingTrust`], the one path from that modal to known_hosts, shared by
//! the connect screen and the terminal's reconnect. The same modal, with its
//! own copy, asks whether to trust a Proxmox server's certificate
//! ([`HostKeyPrompt::certificate`]) or its changed one
//! ([`HostKeyPrompt::changed_certificate`]).
//!
//! The dialog binds no Enter. An unknown key's dialog starts with focus on
//! the dialog itself, not a button; a changed key's starts on **Cancel**,
//! so Enter there cancels. Trusting takes a click, or Tab to the trust
//! button and then Enter/Space on it. Escape cancels.

use gpui::{
    App, AppContext, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight, Hsla,
    InteractiveElement, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Subscription, Window, div, prelude::FluentBuilder, px,
};
use xorp_ssh::{HostSpec, SshConnection, SshError};

use crate::keymap::{CancelPrompt, FocusNext, FocusPrev, HOST_KEY_PROMPT_CONTEXT};
use crate::session::{self, NewHostKey, OpenFailure, SshEnv};
use crate::theme::ActiveThemeExt;
use crate::theme::resolve::ThemeColors;

/// An open prompt for one presented host key. The owner renders `prompt()`
/// outside its own key context (so no Enter binding of the screen behind can
/// fire) and, when the user answers, takes this out and calls [`trust`] only
/// for [`PromptEvent::Trust`]. Cancel writes nothing.
///
/// [`trust`]: PendingTrust::trust
pub struct PendingTrust {
    host: String,
    spec: HostSpec,
    key: NewHostKey,
    prompt: Entity<HostKeyPrompt>,
    _subscription: Subscription,
}

/// What accepting a key started: the host as typed, its spec, and the
/// known_hosts write then connect, running on tokio.
pub type Trusting = (
    String,
    HostSpec,
    std::pin::Pin<Box<dyn Future<Output = Result<SshConnection, SshError>>>>,
);

impl PendingTrust {
    /// Shows the prompt `failure` calls for, about exactly the key the
    /// server presented, and focuses it. `on_answer` gets the user's
    /// choice. A failure that is no host key question comes back as its
    /// text.
    pub fn open<V: 'static>(
        host: String,
        spec: HostSpec,
        failure: OpenFailure,
        window: &mut Window,
        cx: &mut Context<V>,
        on_answer: impl Fn(&mut V, PromptEvent, &mut Window, &mut Context<V>) + 'static,
    ) -> Result<Self, String> {
        let (prompt, key) = match failure {
            OpenFailure::NeedsTrust { fingerprint, key } => (
                cx.new(|cx| HostKeyPrompt::new(&host, &fingerprint, cx)),
                NewHostKey::Unknown(key),
            ),
            OpenFailure::NeedsReplace {
                old,
                new,
                key_type,
                key,
            } => (
                cx.new(|cx| HostKeyPrompt::changed_key(&host, &key_type, &old, &new, cx)),
                NewHostKey::Changed { old, key },
            ),
            OpenFailure::Failed(message) => return Err(message),
        };
        let subscription = cx.subscribe_in(&prompt, window, move |view, _, event, window, cx| {
            on_answer(view, *event, window, cx);
        });
        window.focus(&prompt.read(cx).initial_focus(), cx);
        Ok(Self {
            host,
            spec,
            key,
            prompt,
            _subscription: subscription,
        })
    }

    /// The host as typed.
    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn prompt(&self) -> Entity<HostKeyPrompt> {
        self.prompt.clone()
    }

    /// The app's only writes to known_hosts, reached only from a Trust
    /// click: appends an unknown key, or replaces the changed entry the
    /// user was shown. On tokio, then connects. The writers re-check the
    /// file and refuse a revoked key or a change other than the one shown.
    pub fn trust(self, env: SshEnv) -> Trusting {
        let (host, spec) = (self.host, self.spec);
        let connecting = match self.key {
            NewHostKey::Unknown(key) => {
                Box::pin(session::trust_and_connect(env, spec.clone(), key)) as _
            }
            NewHostKey::Changed { old, key } => {
                Box::pin(session::replace_and_connect(env, spec.clone(), old, key)) as _
            }
        };
        (host, spec, connecting)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptEvent {
    Trust,
    Cancel,
}

pub struct HostKeyPrompt {
    title: SharedString,
    message: SharedString,
    /// Each fingerprint shown, with its label.
    fingerprints: Vec<(SharedString, SharedString)>,
    note: SharedString,
    trust_label: SharedString,
    /// Fingerprints as `{label}  {fingerprint}` lines, in a monospaced font.
    inline_fingerprints: bool,
    /// Focus starts on Cancel, not the dialog.
    starts_on_cancel: bool,
    focus_handle: FocusHandle,
    trust_focus: FocusHandle,
    cancel_focus: FocusHandle,
}

const CANCEL_LABEL: &str = "Cancel";

impl EventEmitter<PromptEvent> for HostKeyPrompt {}

impl HostKeyPrompt {
    /// For an unknown SSH host key.
    pub fn new(host: &str, fingerprint: &str, cx: &mut Context<Self>) -> Self {
        Self {
            title: "Unknown host key".into(),
            message: format!("The authenticity of host {host} can't be established.").into(),
            fingerprints: vec![("Key fingerprint:".into(), fingerprint.to_owned().into())],
            note: "Trusting adds this key to ~/.ssh/known_hosts.".into(),
            trust_label: "Trust and Connect".into(),
            inline_fingerprints: false,
            starts_on_cancel: false,
            focus_handle: cx.focus_handle(),
            trust_focus: cx.focus_handle(),
            cancel_focus: cx.focus_handle(),
        }
    }

    /// For a Proxmox server's certificate the system doesn't trust.
    pub fn certificate(host: &str, fingerprint: &str, cx: &mut Context<Self>) -> Self {
        Self {
            title: "Untrusted certificate".into(),
            message: format!("{host} presented a certificate your Mac doesn't trust.").into(),
            fingerprints: vec![("SHA-256".into(), two_lines(fingerprint).into())],
            note: "Trusting pins this certificate: Xorp will accept only it from this server."
                .into(),
            trust_label: "Trust".into(),
            inline_fingerprints: false,
            starts_on_cancel: false,
            focus_handle: cx.focus_handle(),
            trust_focus: cx.focus_handle(),
            cancel_focus: cx.focus_handle(),
        }
    }

    /// For a configured Proxmox server whose certificate changed:
    /// `expected` is the one on record, `presented` the one it shows now,
    /// which Trust pins.
    pub fn changed_certificate(
        host: &str,
        expected: &str,
        presented: &str,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            title: "Changed certificate".into(),
            message: format!("The certificate for {host} changed.").into(),
            fingerprints: vec![
                ("Expected".into(), two_lines(expected).into()),
                ("Presented".into(), two_lines(presented).into()),
            ],
            note: "Trusting checks the server with the presented certificate, then pins it: \
                   Xorp will accept only it from this server."
                .into(),
            trust_label: "Trust new certificate".into(),
            inline_fingerprints: false,
            starts_on_cancel: false,
            focus_handle: cx.focus_handle(),
            trust_focus: cx.focus_handle(),
            cancel_focus: cx.focus_handle(),
        }
    }

    /// For an SSH host whose key differs from known_hosts': `old` is the
    /// fingerprint on record, `new` the presented one, which Trust writes
    /// in its place. Focus starts on Cancel.
    pub fn changed_key(
        host: &str,
        key_type: &str,
        old: &str,
        new: &str,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            title: "Host key changed".into(),
            message: format!(
                "{host} presented a different {key_type} key than the one in known_hosts."
            )
            .into(),
            fingerprints: vec![
                ("Old".into(), old.to_owned().into()),
                ("New".into(), new.to_owned().into()),
            ],
            note: SharedString::default(),
            trust_label: "Trust new key".into(),
            inline_fingerprints: true,
            starts_on_cancel: true,
            focus_handle: cx.focus_handle(),
            trust_focus: cx.focus_handle(),
            cancel_focus: cx.focus_handle(),
        }
    }

    /// The fingerprints shown, label and text (split over two lines).
    pub fn fingerprints(&self) -> &[(SharedString, SharedString)] {
        &self.fingerprints
    }

    /// Each fingerprint as one line, `{label}  {fingerprint}`.
    pub fn fingerprint_lines(&self) -> Vec<String> {
        self.fingerprints
            .iter()
            .map(|(label, fp)| format!("{label}  {}", fp.replace('\n', "")))
            .collect()
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    pub fn trust_label(&self) -> &str {
        &self.trust_label
    }

    pub fn cancel_label(&self) -> &str {
        CANCEL_LABEL
    }

    pub fn starts_on_cancel(&self) -> bool {
        self.starts_on_cancel
    }

    /// Where focus goes when the prompt opens.
    pub fn initial_focus(&self) -> FocusHandle {
        if self.starts_on_cancel {
            self.cancel_focus.clone()
        } else {
            self.focus_handle.clone()
        }
    }

    pub fn cancel_focused(&self, window: &Window) -> bool {
        self.cancel_focus.is_focused(window)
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

/// A colon-hex fingerprint split after its 16th pair, so it fits the
/// dialog.
fn two_lines(fingerprint: &str) -> String {
    match fingerprint.match_indices(':').nth(15) {
        Some((i, _)) => format!("{}:\n{}", &fingerprint[..i], &fingerprint[i + 1..]),
        None => fingerprint.to_owned(),
    }
}

/// A dialog button: `fill`, outlined in `border_focused` while focused.
pub(crate) fn button(
    id: &'static str,
    label: SharedString,
    focus: &FocusHandle,
    focused: bool,
    fill: Hsla,
    c: &ThemeColors,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .track_focus(focus)
        .px(px(14.))
        .py(px(6.))
        .rounded(px(5.))
        .border_2()
        .border_color(if focused { c.border_focused } else { fill })
        .bg(fill)
        .text_color(c.text)
        .cursor_pointer()
        .child(label)
}

impl Render for HostKeyPrompt {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = &cx.theme().colors;
        let mono = "Menlo";
        let trust = button(
            "trust-host-key",
            self.trust_label.clone(),
            &self.trust_focus,
            self.trust_focus.is_focused(window),
            c.info.background,
            c,
        )
        .on_click(cx.listener(|_, _, _, cx| cx.emit(PromptEvent::Trust)));
        let cancel = button(
            "cancel-host-key",
            CANCEL_LABEL.into(),
            &self.cancel_focus,
            self.cancel_focus.is_focused(window),
            c.element_background,
            c,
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
            // A scrim that dims the window behind; no role for it.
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
                    .border_color(c.border)
                    .bg(c.surface_background)
                    .text_color(c.text)
                    .text_size(px(14.))
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .child(
                        div()
                            .font_weight(FontWeight::BOLD)
                            .child(self.title.clone()),
                    )
                    .child(div().child(self.message.clone()))
                    .children(self.fingerprints.iter().map(|(label, fingerprint)| {
                        if self.inline_fingerprints {
                            return div()
                                .font_family(mono)
                                .child(format!("{label}  {fingerprint}"));
                        }
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(6.))
                            .child(label.clone())
                            .child(
                                div().font_family(mono).flex().flex_col().children(
                                    fingerprint.lines().map(|l| div().child(l.to_owned())),
                                ),
                            )
                    }))
                    .when(!self.note.is_empty(), |d| {
                        d.child(
                            div()
                                .text_size(px(12.))
                                .text_color(c.text_muted)
                                .child(self.note.clone()),
                        )
                    })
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The changed-certificate prompt's copy: both fingerprints, labelled
    /// `Expected` and `Presented`, and `Trust new certificate` / `Cancel`.
    #[test]
    fn changed_certificate_shows_both_fingerprints() {
        let expected = vec!["11"; 32].join(":");
        let presented = vec!["22"; 32].join(":");
        let mut cx = gpui::TestAppContext::single();
        let prompt =
            cx.new(|cx| HostKeyPrompt::changed_certificate("pve1.lan", &expected, &presented, cx));
        prompt.read_with(&cx, |p, _| {
            assert_eq!(p.message.as_ref(), "The certificate for pve1.lan changed.");
            let shown: Vec<(String, String)> = p
                .fingerprints()
                .iter()
                .map(|(l, f)| (l.to_string(), f.replace('\n', "")))
                .collect();
            assert_eq!(
                shown,
                vec![
                    ("Expected".to_owned(), expected.clone()),
                    ("Presented".to_owned(), presented.clone())
                ]
            );
            assert_eq!(p.trust_label(), "Trust new certificate");
        });
    }

    /// The changed-host-key prompt's copy, byte for byte (the copy table).
    #[test]
    fn changed_key_copy() {
        let old = "SHA256:abcdefghijklmnopqrstuvwxyz0123456789ABCDEFG";
        let new = "SHA256:ZYXWVUTSRQPONMLKJIHGFEDCBA9876543210zyxwvut";
        let mut cx = gpui::TestAppContext::single();
        let prompt = cx.new(|cx| HostKeyPrompt::changed_key("pve1", "ssh-ed25519", old, new, cx));
        prompt.read_with(&cx, |p, _| {
            assert_eq!(p.title(), "Host key changed");
            assert_eq!(
                p.message(),
                "pve1 presented a different ssh-ed25519 key than the one in known_hosts."
            );
            assert_eq!(
                p.fingerprint_lines(),
                vec![format!("Old  {old}"), format!("New  {new}")]
            );
            assert_eq!(p.trust_label(), "Trust new key");
            assert_eq!(p.cancel_label(), "Cancel");
            assert!(p.starts_on_cancel());
        });
    }

    #[test]
    fn certificate_fingerprint_splits_in_half() {
        let fp = vec!["AB"; 32].join(":");
        let split = two_lines(&fp);
        let lines: Vec<&str> = split.lines().collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0], format!("{}:", vec!["AB"; 16].join(":")));
        assert_eq!(lines[1], vec!["AB"; 16].join(":"));
        assert_eq!(two_lines("SHA256:abc"), "SHA256:abc");
    }
}
