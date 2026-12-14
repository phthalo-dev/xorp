//! Buttons in Zed's styles, coloured from the active theme: one place, so every
//! button in the app reads the same roles.

use gpui::{
    Div, ElementId, Hsla, InteractiveElement, ParentElement, SharedString, Stateful, Styled, div,
    px,
};

use crate::theme::resolve::ThemeColors;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonStyle {
    /// The everyday button: a quiet fill and a faint outline.
    Filled,
    /// No fill until hovered.
    Subtle,
    /// The one action a dialog is for.
    Accent,
    /// A destructive confirmation.
    Danger,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ButtonColors {
    pub bg: Hsla,
    pub hover: Hsla,
    pub border: Hsla,
    pub text: Hsla,
}

/// What a button in `style` draws with. A disabled one has no hover.
pub fn colors(style: ButtonStyle, enabled: bool, c: &ThemeColors) -> ButtonColors {
    let (bg, hover, border) = match style {
        ButtonStyle::Filled => (c.button_background, c.element_hover, c.border_variant),
        ButtonStyle::Subtle => (
            c.ghost_element_background,
            c.ghost_element_hover,
            c.ghost_element_background,
        ),
        // Tinted buttons hover by laying the theme's hover over their tint.
        ButtonStyle::Accent => (
            c.info.background,
            c.info.background.blend(c.element_hover),
            c.info.border,
        ),
        ButtonStyle::Danger => (
            c.error.background,
            c.error.background.blend(c.element_hover),
            c.error.border,
        ),
    };
    if enabled {
        ButtonColors {
            bg,
            hover,
            border,
            text: c.text,
        }
    } else {
        ButtonColors {
            bg: if style == ButtonStyle::Subtle {
                bg
            } else {
                c.element_disabled
            },
            hover: if style == ButtonStyle::Subtle {
                bg
            } else {
                c.element_disabled
            },
            border,
            text: c.text_disabled,
        }
    }
}

/// A button labelled `label`. The caller adds `on_click`.
pub fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    style: ButtonStyle,
    enabled: bool,
    c: &ThemeColors,
) -> Stateful<Div> {
    let k = colors(style, enabled, c);
    let el = div()
        .id(id)
        .flex_none()
        .px(px(10.))
        .py(px(3.))
        .rounded(px(6.))
        .border_1()
        .border_color(k.border)
        .bg(k.bg)
        .text_color(k.text)
        .child(label.into());
    if enabled {
        el.cursor_pointer().hover(move |s| s.bg(k.hover))
    } else {
        el
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::resolve::xorp_dark;

    #[test]
    fn filled_reads_button_and_hover_roles() {
        let c = &xorp_dark().colors;
        let k = colors(ButtonStyle::Filled, true, c);
        assert_eq!(k.bg, c.button_background);
        assert_eq!(k.hover, c.element_hover);
        assert_eq!(k.border, c.border_variant);
        assert_eq!(k.text, c.text);
    }

    #[test]
    fn disabled_has_no_hover_and_dim_text() {
        let c = &xorp_dark().colors;
        let k = colors(ButtonStyle::Filled, false, c);
        assert_eq!(k.bg, k.hover);
        assert_eq!(k.text, c.text_disabled);
    }

    #[test]
    fn tints_follow_status_roles() {
        let c = &xorp_dark().colors;
        assert_eq!(colors(ButtonStyle::Accent, true, c).bg, c.info.background);
        assert_eq!(colors(ButtonStyle::Danger, true, c).bg, c.error.background);
        assert_eq!(colors(ButtonStyle::Danger, true, c).border, c.error.border);
    }
}
