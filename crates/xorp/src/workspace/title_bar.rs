//! The window's title bar, drawn by Xorp over a transparent macOS title
//! bar: the traffic lights on its left, then a breadcrumb for the row the
//! user chose in Resources (`server › node › guest`, as deep as the
//! choice goes), or "Xorp" with none. The server's name opens that
//! server's row menu. Dragging the bar's empty area moves the window; a
//! double-click does what the user's macOS setting says (zoom or
//! minimise). The bar dims while the window is inactive.

use gpui::{
    ClickEvent, Context, FontWeight, InteractiveElement, IntoElement, MouseButton, MouseMoveEvent,
    ParentElement, StatefulInteractiveElement, Styled, Window, canvas, div, point, px,
};

use super::{APP_TITLE, Workspace};
use crate::servers::Servers;
use crate::sidebar::find_row_in;
use crate::theme::ActiveThemeExt;
use crate::tree::RowKey;

pub(super) const TITLE_BAR_HEIGHT: f32 = 34.;
pub(super) const STATUS_BAR_HEIGHT: f32 = 28.;
/// Where the bar's content starts: clear of the traffic lights.
const LEFT_INSET: f32 = 80.;
const SEPARATOR: &str = " › ";

/// Row `key`'s path in `servers`' tree, as row labels from its server's
/// down to its own. Empty with no key or no such row.
pub(super) fn breadcrumb(servers: &Servers, key: Option<&RowKey>) -> Vec<String> {
    let Some((label, ancestors)) = key.and_then(|key| find_row_in(servers, key)) else {
        return Vec::new();
    };
    let mut crumbs: Vec<String> = ancestors
        .iter()
        .filter_map(|ancestor| find_row_in(servers, ancestor).map(|(label, _)| label))
        .collect();
    crumbs.push(label);
    crumbs
}

impl Workspace {
    /// The docks' frame's height: the window less the title bar and, when
    /// drawn, the status bar.
    pub(super) fn frame_height(&self, window: &Window) -> f32 {
        // The full-window form draws no docks, so nothing reads this branch;
        // it keeps the answer true if one ever does.
        let bars = if self.full_window() {
            TITLE_BAR_HEIGHT
        } else {
            TITLE_BAR_HEIGHT + STATUS_BAR_HEIGHT
        };
        (f32::from(window.viewport_size().height) - bars).max(0.)
    }

    /// The title bar: the breadcrumb of the row the user chose ("Xorp" in
    /// the full-window form), over the bar's drag and double-click.
    pub(super) fn title_bar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors.clone();
        let chosen = (!self.full_window())
            .then(|| self.sidebar.read(cx).chosen().cloned())
            .flatten();
        let crumbs = breadcrumb(self.servers.read(cx), chosen.as_ref());
        let content = match (chosen, crumbs.split_first()) {
            (Some(key), Some((server, rest))) => {
                let server_id = key.server().to_owned();
                let bounds = self.title_server_bounds.clone();
                let segment = div()
                    .id("title-server")
                    .debug_selector(|| "title-server".into())
                    .relative()
                    .flex_none()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(colors.text)
                    .child(server.clone())
                    .child(
                        canvas(move |b, _, _| bounds.set(Some(b)), |_, _, _, _| {})
                            .absolute()
                            .top_0()
                            .left_0()
                            .size_full(),
                    )
                    // A press here opens the menu and doesn't move the window.
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |ws, _, window, cx| {
                            cx.stop_propagation();
                            let anchor = ws
                                .title_server_bounds
                                .get()
                                .map_or(point(px(LEFT_INSET), px(TITLE_BAR_HEIGHT)), |b| {
                                    b.bottom_left()
                                });
                            // Focus goes back to where the press found it.
                            let back = window.focused(cx);
                            ws.open_menu_returning(
                                RowKey::Server(server_id.clone()),
                                anchor,
                                back,
                                window,
                                cx,
                            );
                        }),
                    );
                let mut tail = String::new();
                for crumb in rest {
                    tail.push_str(SEPARATOR);
                    tail.push_str(crumb);
                }
                div().flex().items_center().min_w_0().child(segment).child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_color(colors.text_muted)
                        .child(tail),
                )
            }
            _ => div().text_color(colors.text_muted).child(APP_TITLE),
        };
        let background = if window.is_window_active() {
            colors.title_bar_background
        } else {
            colors.title_bar_inactive_background
        };
        div()
            .id("title-bar")
            .debug_selector(|| "title-bar".into())
            .flex_none()
            .h(px(TITLE_BAR_HEIGHT))
            .w_full()
            .flex()
            .items_center()
            .pl(px(LEFT_INSET))
            .pr(px(8.))
            .overflow_hidden()
            .whitespace_nowrap()
            .bg(background)
            .border_b_1()
            .border_color(colors.border_variant)
            // A press arms the move; the first drag starts it, so a click
            // (and a double-click) still reaches the bar.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|ws, _, _, _| ws.title_drag = true),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|ws, _, _, _| ws.title_drag = false),
            )
            // A release, or the next press, elsewhere disarms it: a later
            // drag that wanders onto the bar (a selection) doesn't move
            // the window.
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|ws, _, _, _| ws.title_drag = false),
            )
            .on_mouse_down_out(cx.listener(|ws, _, _, _| ws.title_drag = false))
            .on_mouse_move(cx.listener(|ws, e: &MouseMoveEvent, window, _| {
                if std::mem::take(&mut ws.title_drag) && e.pressed_button == Some(MouseButton::Left)
                {
                    window.start_window_move();
                }
            }))
            .on_click(|e: &ClickEvent, window, _| {
                if e.click_count() == 2 {
                    window.titlebar_double_click();
                }
            })
            .child(content)
    }
}
