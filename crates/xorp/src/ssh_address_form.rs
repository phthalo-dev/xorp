//! "Set SSH address…": one field for a tree node's SSH address override.
//! It holds the override, if there is one; the address the node is reached
//! at without one (its cluster address) is the placeholder. Enter saves: an
//! empty field, or one holding just that derived address, clears the
//! override. Esc cancels.

use gpui::{
    App, AppContext, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight,
    InteractiveElement, IntoElement, ParentElement, Render, Styled, Window, div, px,
};

use crate::keymap::{CancelAddress, SSH_ADDRESS_CONTEXT, SubmitAddress};
use crate::text_input::TextInput;
use crate::theme::TerminalTheme;

const PLACEHOLDER: &str = "e.g. 10.0.0.2 or root@pve2.lan";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SshAddressEvent {
    /// The override to save; `None` clears it.
    Save(Option<String>),
    Cancel,
}

/// The override `text` saves when the node is reached at `derived` without
/// one: none for an empty field or the derived address itself.
pub fn override_to_save(text: &str, derived: Option<&str>) -> Option<String> {
    let text = text.trim();
    (!text.is_empty() && Some(text) != derived.map(str::trim)).then(|| text.to_owned())
}

pub struct SshAddressForm {
    node: String,
    /// The address without an override, if the cluster gives one.
    derived: Option<String>,
    input: Entity<TextInput>,
    focus_handle: FocusHandle,
}

impl EventEmitter<SshAddressEvent> for SshAddressForm {}

impl SshAddressForm {
    /// For Proxmox node `node`, focused: the field holds `current` (its
    /// override), with `derived` (its address without one) as the
    /// placeholder.
    pub fn new(
        node: &str,
        current: Option<&str>,
        derived: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let theme = TerminalTheme::default_dark();
        let placeholder = derived.unwrap_or(PLACEHOLDER).to_owned();
        let input = cx.new(|cx| TextInput::new(placeholder, theme.foreground, theme.cursor, cx));
        if let Some(current) = current {
            input.update(cx, |input, cx| input.set_text(current, window, cx));
        }
        window.focus(&input.focus_handle(cx), cx);
        Self {
            node: node.to_owned(),
            derived: derived.map(str::to_owned),
            input,
            focus_handle: cx.focus_handle(),
        }
    }

    fn submit(&mut self, _: &SubmitAddress, _: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).text();
        let save = override_to_save(text, self.derived.as_deref());
        cx.emit(SshAddressEvent::Save(save));
    }

    fn cancel(&mut self, _: &CancelAddress, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(SshAddressEvent::Cancel);
    }
}

impl Focusable for SshAddressForm {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for SshAddressForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = TerminalTheme::default_dark();
        div()
            .key_context(SSH_ADDRESS_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::submit))
            .on_action(cx.listener(Self::cancel))
            .size_full()
            .p(px(20.))
            .flex()
            .flex_col()
            .gap(px(12.))
            .bg(theme.background)
            .text_color(theme.foreground)
            .text_size(px(14.))
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .child(format!("SSH address for {}", self.node)),
            )
            .child(
                div()
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(theme.selection)
                    .bg(theme.ansi[0].opacity(0.5))
                    .child(self.input.clone()),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(theme.ansi[8])
                    .child("Enter saves, Esc cancels. Empty uses the cluster's address."),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use gpui::{TestAppContext, VisualTestContext};

    use super::*;

    #[test]
    fn enter_saves_trimmed_and_escape_cancels() {
        let mut cx = TestAppContext::single();
        cx.update(crate::keymap::bind_keys);
        let window = cx.add_window(|window, cx| {
            SshAddressForm::new("pve2", Some("pve9.lan"), None, window, cx)
        });
        let view = window.root(&mut cx).unwrap();
        let events = Rc::new(RefCell::new(Vec::new()));
        let seen = events.clone();
        cx.update(|cx| {
            cx.subscribe(&view, move |_, e: &SshAddressEvent, _| {
                seen.borrow_mut().push(e.clone())
            })
            .detach()
        });
        let mut vcx = VisualTestContext::from_window(window.into(), &cx);
        vcx.simulate_keystrokes("enter");
        vcx.simulate_input(" x");
        vcx.simulate_keystrokes("enter escape");
        assert_eq!(
            *events.borrow(),
            vec![
                SshAddressEvent::Save(Some("pve9.lan".into())),
                SshAddressEvent::Save(Some("pve9.lan x".into())),
                SshAddressEvent::Cancel
            ]
        );
    }

    /// Deferred minor (d): the field holds only an existing override; the
    /// derived address is the placeholder, and saving it saves no override.
    #[test]
    fn prefills_only_an_override_and_derived_text_saves_none() {
        assert_eq!(override_to_save("", Some("10.0.0.2")), None);
        assert_eq!(override_to_save("  ", None), None);
        assert_eq!(override_to_save(" 10.0.0.2 ", Some("10.0.0.2")), None);
        assert_eq!(
            override_to_save("pve2.lan", Some("10.0.0.2")).as_deref(),
            Some("pve2.lan")
        );
        assert_eq!(
            override_to_save(" root@pve2 ", None).as_deref(),
            Some("root@pve2")
        );

        let mut cx = TestAppContext::single();
        cx.update(crate::keymap::bind_keys);
        // No override: the field starts empty, the derived address shown
        // as its placeholder.
        let window = cx.add_window(|window, cx| {
            SshAddressForm::new("pve2", None, Some("10.0.0.2"), window, cx)
        });
        let view = window.root(&mut cx).unwrap();
        view.read_with(&cx, |f, cx| {
            assert_eq!(f.input.read(cx).text(), "");
            assert_eq!(f.input.read(cx).placeholder(), "10.0.0.2");
        });
        let events = Rc::new(RefCell::new(Vec::new()));
        let seen = events.clone();
        cx.update(|cx| {
            cx.subscribe(&view, move |_, e: &SshAddressEvent, _| {
                seen.borrow_mut().push(e.clone())
            })
            .detach()
        });
        let mut vcx = VisualTestContext::from_window(window.into(), &cx);
        vcx.simulate_keystrokes("enter");
        vcx.simulate_input("10.0.0.2");
        vcx.simulate_keystrokes("enter");
        assert_eq!(
            *events.borrow(),
            vec![SshAddressEvent::Save(None), SshAddressEvent::Save(None)]
        );

        // An override: in the field.
        let window = cx.add_window(|window, cx| {
            SshAddressForm::new("pve2", Some("pve2.lan"), Some("10.0.0.2"), window, cx)
        });
        let view = window.root(&mut cx).unwrap();
        view.read_with(&cx, |f, cx| assert_eq!(f.input.read(cx).text(), "pve2.lan"));
        // No address at all: the generic hint.
        let window =
            cx.add_window(|window, cx| SshAddressForm::new("pve2", None, None, window, cx));
        let view = window.root(&mut cx).unwrap();
        view.read_with(&cx, |f, cx| {
            assert_eq!(f.input.read(cx).placeholder(), PLACEHOLDER)
        });
    }
}
