//! The theme picker: ⌘K ⌘T lists every theme in the catalog with its
//! source. Typing filters the list, the highlighted theme is previewed live,
//! Enter keeps it and Esc goes back to the theme from before (both handled
//! by the workspace, through [`ThemePickerEvent`]).

use gpui::{
    App, AppContext, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight,
    InteractiveElement, IntoElement, MouseButton, ParentElement, Render, ScrollHandle,
    SharedString, StatefulInteractiveElement, Styled, Subscription, Window, div,
    prelude::FluentBuilder, px,
};

use super::global::{ThemeState, preview};
use super::registry::CatalogEntry;
use crate::keymap::THEME_PICKER_CONTEXT;
use crate::keymap::theme_picker::{PickerCancel, PickerConfirm, PickerDown, PickerUp};
use crate::text_input::TextInput;
use crate::theme::ActiveThemeExt;

const PLACEHOLDER: &str = "Filter themes";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ThemePickerEvent {
    /// Enter (or a click) on this theme.
    Confirmed(SharedString),
    /// Esc.
    Cancelled,
}

/// The entries whose name contains `query`, case-insensitive, in catalog
/// order.
pub fn matching<'a>(entries: &'a [CatalogEntry], query: &str) -> Vec<&'a CatalogEntry> {
    let query = query.trim().to_lowercase();
    entries
        .iter()
        .filter(|e| query.is_empty() || e.name.to_lowercase().contains(&query))
        .collect()
}

pub struct ThemePicker {
    input: Entity<TextInput>,
    focus_handle: FocusHandle,
    scroll: ScrollHandle,
    /// The highlighted theme, by name: it survives a rescan that reorders
    /// the list. Not necessarily listed (filtered out, or its file gone).
    highlighted: Option<SharedString>,
    last_query: String,
    _input_changed: Subscription,
    _theme_changed: Subscription,
}

impl EventEmitter<ThemePickerEvent> for ThemePicker {}

impl ThemePicker {
    /// The picker, focused on its filter, highlighting the active theme and
    /// scrolled to it.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| TextInput::new(PLACEHOLDER, cx));
        let input_changed =
            cx.observe(&input, |picker: &mut Self, _, cx| picker.filter_changed(cx));
        // A rescan changes the list even when the active theme stays put.
        let theme_changed = cx.observe_global::<ThemeState>(|_, cx| cx.notify());
        window.focus(&input.focus_handle(cx), cx);
        let picker = Self {
            input,
            focus_handle: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            highlighted: Some(cx.theme().name.clone()),
            last_query: String::new(),
            _input_changed: input_changed,
            _theme_changed: theme_changed,
        };
        if let Some(i) = picker.highlighted_index(&picker.rows(cx)) {
            picker.scroll.scroll_to_item(i);
        }
        picker
    }

    fn query(&self, cx: &App) -> String {
        self.input.read(cx).text().to_owned()
    }

    /// The themes now listed, by name and source label, read from the
    /// catalog as it is now.
    pub fn rows(&self, cx: &App) -> Vec<(SharedString, &'static str)> {
        let Some(state) = cx.try_global::<ThemeState>() else {
            return Vec::new();
        };
        matching(state.catalog.entries(), &self.query(cx))
            .into_iter()
            .map(|e| (e.name.clone(), e.source.label()))
            .collect()
    }

    /// The highlighted row's index among `rows`, if it is listed.
    fn highlighted_index(&self, rows: &[(SharedString, &'static str)]) -> Option<usize> {
        let name = self.highlighted.as_ref()?;
        rows.iter().position(|(n, _)| n == name)
    }

    /// Highlights `name` and previews it.
    fn highlight(&mut self, name: SharedString, cx: &mut Context<Self>) {
        if self.highlighted.as_ref() != Some(&name) {
            self.highlighted = Some(name.clone());
            preview(Some(name), cx);
        }
        cx.notify();
    }

    /// A new filter keeps the highlight if it is still listed, else moves it
    /// to the first row. A filter listing nothing leaves it (and the
    /// preview) where it was.
    fn filter_changed(&mut self, cx: &mut Context<Self>) {
        let query = self.query(cx);
        if query == self.last_query {
            return;
        }
        self.last_query = query;
        let rows = self.rows(cx);
        if self.highlighted_index(&rows).is_none()
            && let Some((first, _)) = rows.first()
        {
            self.highlight(first.clone(), cx);
            self.scroll.scroll_to_item(0);
        }
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let rows = self.rows(cx);
        if rows.is_empty() {
            return;
        }
        let next = match self.highlighted_index(&rows) {
            None => 0,
            Some(i) if forward => (i + 1).min(rows.len() - 1),
            Some(i) => i.saturating_sub(1),
        };
        self.scroll.scroll_to_item(next);
        self.highlight(rows[next].0.clone(), cx);
    }

    /// Enter: keeps the highlighted theme, if it is listed.
    fn confirm(&mut self, _: &PickerConfirm, _: &mut Window, cx: &mut Context<Self>) {
        let rows = self.rows(cx);
        if let Some(i) = self.highlighted_index(&rows) {
            cx.emit(ThemePickerEvent::Confirmed(rows[i].0.clone()));
        }
    }

    fn cancel(&mut self, _: &PickerCancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(ThemePickerEvent::Cancelled);
    }

    /// A click on the picker's chrome keeps typing going to the filter.
    fn focus_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.input.focus_handle(cx), cx);
    }
}

impl Focusable for ThemePicker {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ThemePicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors.clone();
        let rows = self.rows(cx);
        let highlighted = self.highlighted_index(&rows);

        let body = if rows.is_empty() {
            div()
                .text_color(colors.text_muted)
                .child("No matching themes.")
                .into_any_element()
        } else {
            let items: Vec<_> = rows
                .into_iter()
                .enumerate()
                .map(|(i, (name, source))| {
                    let chosen = name.clone();
                    let selector = format!("theme-row:{name}");
                    div()
                        .id(("theme", i))
                        .debug_selector(move || selector.clone())
                        .flex()
                        .gap(px(12.))
                        .px(px(8.))
                        .py(px(4.))
                        .rounded(px(4.))
                        .cursor_pointer()
                        .text_color(colors.text)
                        // The keyboard highlight is the selection; the
                        // mouse only hovers, and never hides the highlight.
                        .map(|d| {
                            if highlighted == Some(i) {
                                d.bg(colors.element_selected)
                            } else {
                                d.hover(|s| s.bg(colors.ghost_element_hover))
                            }
                        })
                        .on_click(cx.listener(move |picker, _, _, cx| {
                            picker.highlight(chosen.clone(), cx);
                            cx.emit(ThemePickerEvent::Confirmed(chosen.clone()));
                        }))
                        .child(div().flex_1().min_w_0().child(name))
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(12.))
                                .text_color(colors.text_muted)
                                .child(source),
                        )
                })
                .collect();
            div()
                .id("theme-list")
                .debug_selector(|| "theme-list".into())
                .flex()
                .flex_col()
                .gap(px(2.))
                .max_h(px(340.))
                .overflow_y_scroll()
                .track_scroll(&self.scroll)
                .children(items)
                .into_any_element()
        };

        div()
            .key_context(THEME_PICKER_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|p, _, window, cx| p.focus_filter(window, cx)),
            )
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(|p, _: &PickerUp, _, cx| p.step(false, cx)))
            .on_action(cx.listener(|p, _: &PickerDown, _, cx| p.step(true, cx)))
            .size_full()
            .flex()
            .flex_col()
            .gap(px(12.))
            .p(px(20.))
            .bg(colors.surface_background)
            .text_color(colors.text)
            .text_size(px(14.))
            .child(
                div()
                    .text_size(px(18.))
                    .font_weight(FontWeight::BOLD)
                    .child("Select theme"),
            )
            .child(
                div()
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(colors.border)
                    .text_size(px(15.))
                    .child(self.input.clone()),
            )
            .child(body)
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(colors.text_muted)
                    .child("↑↓ preview · Enter keeps it · Esc goes back"),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::registry::{Catalog, ThemeDirs, scan};

    fn builtins() -> Catalog {
        let tmp = tempfile::tempdir().unwrap();
        scan(&ThemeDirs::for_home(tmp.path()), &Catalog::default()).0
    }

    fn names(entries: Vec<&CatalogEntry>) -> Vec<&str> {
        entries.iter().map(|e| e.name.as_ref()).collect()
    }

    #[test]
    fn matching_is_a_case_insensitive_substring() {
        let catalog = builtins();
        let all = catalog.entries();
        assert_eq!(names(matching(all, "")), ["Xorp Dark", "Xorp Light"]);
        assert_eq!(names(matching(all, "  ")), ["Xorp Dark", "Xorp Light"]);
        assert_eq!(names(matching(all, "LIGHT")), ["Xorp Light"]);
        assert_eq!(names(matching(all, "orp d")), ["Xorp Dark"]);
        assert_eq!(names(matching(all, "xOrP")), ["Xorp Dark", "Xorp Light"]);
        assert!(matching(all, "gruvbox").is_empty());
    }
}
