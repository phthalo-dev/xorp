//! "Set SSH address…": one field for a tree node's SSH address override,
//! prefilled with the address it is reached at now. Enter saves (an empty
//! field clears the override), Esc cancels.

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
    /// The field's text, trimmed; empty clears the override.
    Save(String),
    Cancel,
}

pub struct SshAddressForm {
    node: String,
    input: Entity<TextInput>,
    focus_handle: FocusHandle,
}

impl EventEmitter<SshAddressEvent> for SshAddressForm {}

impl SshAddressForm {
    /// For Proxmox node `node`, the field holding `current`, focused.
    pub fn new(node: &str, current: &str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let theme = TerminalTheme::default_dark();
        let input = cx.new(|cx| TextInput::new(PLACEHOLDER, theme.foreground, theme.cursor, cx));
        input.update(cx, |input, cx| input.set_text(current, window, cx));
        window.focus(&input.focus_handle(cx), cx);
        Self {
            node: node.to_owned(),
            input,
            focus_handle: cx.focus_handle(),
        }
    }

    fn submit(&mut self, _: &SubmitAddress, _: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).text().trim().to_owned();
        cx.emit(SshAddressEvent::Save(text));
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
        let window =
            cx.add_window(|window, cx| SshAddressForm::new("pve2", "10.0.0.2", window, cx));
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
                SshAddressEvent::Save("10.0.0.2".into()),
                SshAddressEvent::Save("10.0.0.2 x".into()),
                SshAddressEvent::Cancel
            ]
        );
    }
}
