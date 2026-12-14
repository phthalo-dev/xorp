//! The status bar along the window's bottom: an icon per available panel,
//! on its dock's side (left-dock panels on the left; right- and bottom-dock
//! panels on the right, as in Zed). A click shows the panel, or hides its
//! dock if it is already shown; a right press opens the panel's menu. The
//! Tasks icon carries the running count.

use gpui::{
    AnyElement, AppContext, Context, InteractiveElement, IntoElement, MouseButton, MouseDownEvent,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, px,
};

use super::Workspace;
use super::title_bar::STATUS_BAR_HEIGHT;
use crate::dock::{DockLayout, DockSide, PanelId};
use crate::icons::{Icon, icon};
use crate::sidebar::Tooltip;
use crate::theme::ActiveThemeExt;

/// An icon button's side (the Terminal strip's buttons too).
pub(super) const BUTTON: f32 = 22.;

/// The panels whose icons go on the bar's left and right: the left dock's,
/// then the right dock's followed by the bottom dock's, each in its dock's
/// order, leaving out those not `available`.
pub(super) fn status_sides(
    layout: &DockLayout,
    available: impl Fn(PanelId) -> bool,
) -> (Vec<PanelId>, Vec<PanelId>) {
    let drawn = |side: DockSide| {
        layout
            .dock(side)
            .panels
            .iter()
            .copied()
            .filter(|p| available(*p))
            .collect::<Vec<_>>()
    };
    let mut right = drawn(DockSide::Right);
    right.extend(drawn(DockSide::Bottom));
    (drawn(DockSide::Left), right)
}

pub(super) fn panel_icon(panel: PanelId) -> Icon {
    match panel {
        PanelId::Resources => Icon::PanelLeft,
        PanelId::Terminal => Icon::Terminal,
        PanelId::Tasks => Icon::ListChecks,
    }
}

/// A panel's name, its icon's tooltip.
pub(super) fn panel_name(panel: PanelId) -> &'static str {
    match panel {
        PanelId::Resources => "Resources",
        PanelId::Terminal => "Terminal",
        PanelId::Tasks => "Tasks",
    }
}

impl Workspace {
    /// A click on `panel`'s icon: hides its dock if it is shown; otherwise
    /// shows its dock (ending a maximized bottom dock for a side panel)
    /// with it active and focused. Not over an overlay.
    pub(super) fn status_click(
        &mut self,
        panel: PanelId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.modal_open() || !self.panel_available(panel) {
            return;
        }
        let side = self.layout.dock_of(panel);
        if self.panel_shown(panel) {
            self.toggle_dock(side, window, cx);
            return;
        }
        if self.maximized() && side != DockSide::Bottom {
            self.update_layout(|l| l.clear_maximized(), cx);
        }
        // Activating a panel doesn't show its dock.
        if !self.layout.dock(side).visible {
            self.update_layout(|l| l.toggle(side), cx);
        }
        self.activate_panel(panel, window, cx);
    }

    /// The status bar: the panels' icons on their docks' sides.
    pub(super) fn status_bar(&self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (left, right) = status_sides(&self.layout, |p| self.panel_available(p));
        let colors = cx.theme().colors.clone();
        let icons = |panels: Vec<PanelId>, cx: &mut Context<Self>| {
            panels
                .into_iter()
                .map(|panel| self.status_icon(panel, cx))
                .collect::<Vec<_>>()
        };
        let left = icons(left, cx);
        let right = icons(right, cx);
        div()
            .id("status-bar")
            .debug_selector(|| "status-bar".into())
            .flex_none()
            .h(px(STATUS_BAR_HEIGHT))
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .px(px(6.))
            .bg(colors.status_bar_background)
            .border_t_1()
            .border_color(colors.border_variant)
            .child(div().flex().items_center().gap(px(2.)).children(left))
            .child(div().flex().items_center().gap(px(2.)).children(right))
    }

    /// `panel`'s icon button, and for Tasks the running count's badge.
    fn status_icon(&self, panel: PanelId, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let c = &theme.colors;
        let shown = self.panel_shown(panel);
        let name = panel_name(panel);
        let button = div()
            .id(("status-icon", panel as usize))
            .debug_selector(move || format!("status-icon-{}", name.to_lowercase()))
            .flex_none()
            .size(px(BUTTON))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .cursor_pointer()
            .when(shown, |d| d.bg(c.ghost_element_selected))
            .hover(|s| s.bg(c.ghost_element_hover))
            .child(icon(
                panel_icon(panel),
                if shown { c.icon } else { c.icon_muted },
            ))
            .tooltip(move |_, cx| cx.new(|_| Tooltip(SharedString::from(name))).into())
            .on_click(cx.listener(move |ws, _, window, cx| ws.status_click(panel, window, cx)))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |ws, e: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    ws.open_panel_menu(panel, e.position.x, window, cx);
                }),
            );
        let running = match panel {
            PanelId::Tasks => self.tasks_panel.read(cx).running_count(),
            _ => 0,
        };
        div()
            .flex()
            .items_center()
            .gap(px(2.))
            .child(button)
            .when(running > 0, |d| {
                d.child(
                    div()
                        .debug_selector(|| "status-tasks-badge".into())
                        .flex_none()
                        .px(px(4.))
                        .rounded(px(3.))
                        .bg(c.element_selected)
                        .text_color(c.text)
                        .text_size(px(11.))
                        .child(
                            div()
                                .debug_selector(move || format!("status-tasks-count-{running}"))
                                .child(running.to_string()),
                        ),
                )
            })
            .into_any_element()
    }
}
