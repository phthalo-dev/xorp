//! Tab rows: which tabs exist, in what order, and which one takes focus
//! when the active one goes away (pure, tested), plus a row's element. The
//! Terminal panel's strip holds the nodes' tabs (`Window`, `Plain` and
//! `Status` keys). The centre has no tabs: it shows the selected row's
//! overview.

use std::rc::Rc;

use gpui::{
    App, Div, InteractiveElement, MouseButton, ParentElement, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};
use xorp_tmux::WindowId;

use crate::icons::{Icon, icon};
use crate::theme::resolve::ThemeColors;

/// Height of the tab bar.
pub const TAB_BAR_HEIGHT: f32 = 32.;

/// One tab. `node` is the node's index in the workspace, in the order nodes
/// were added.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum TabKey {
    /// A tmux window.
    Window { node: usize, window: WindowId },
    /// The node's plain shell (no usable tmux).
    Plain { node: usize },
    /// A tmux node with no window to show: connecting, disconnected before
    /// any window was seen, or the session ended.
    Status { node: usize },
}

impl TabKey {
    /// The node the tab belongs to. Always one: kept an `Option` for the
    /// callers that chain it.
    pub fn node(&self) -> Option<usize> {
        match *self {
            TabKey::Window { node, .. } | TabKey::Plain { node } | TabKey::Status { node } => {
                Some(node)
            }
        }
    }
}

/// What a node contributes to the tab bar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NodeTabs {
    /// Its tmux windows as `(id, index)`, in any order. Empty means a status
    /// tab.
    Windows(Vec<(WindowId, u32)>),
    Plain,
    Status,
}

/// Tabs in the order their nodes were opened; a node's tabs together, by
/// tmux window index.
pub fn tab_order(nodes: &[NodeTabs]) -> Vec<TabKey> {
    let mut order = Vec::new();
    for (node, tabs) in nodes.iter().enumerate() {
        match tabs {
            NodeTabs::Windows(windows) if !windows.is_empty() => {
                let mut windows = windows.clone();
                windows.sort_by_key(|&(id, index)| (index, id));
                order.extend(
                    windows
                        .into_iter()
                        .map(|(window, _)| TabKey::Window { node, window }),
                );
            }
            NodeTabs::Plain => order.push(TabKey::Plain { node }),
            NodeTabs::Windows(_) | NodeTabs::Status => order.push(TabKey::Status { node }),
        }
    }
    order
}

/// Of `order`, the tab to focus when the tab at `closed` goes: the next one,
/// else the previous one; `None` when it was the only tab. An index into
/// `order`.
pub fn focus_after_close(order: &[TabKey], closed: usize) -> Option<usize> {
    if closed + 1 < order.len() {
        Some(closed + 1)
    } else if closed > 0 && closed < order.len() {
        Some(closed - 1)
    } else {
        None
    }
}

/// ⌘1…⌘9: the index of tab `n` (1-based), or `None` when there is no such
/// tab, which leaves the selection as it is.
pub fn select_tab(order: &[TabKey], n: usize) -> Option<usize> {
    n.checked_sub(1).filter(|&i| i < order.len())
}

/// ⌘⇧[ / ⌘⇧]: the tab after (or before) `current` of `len`, wrapping
/// around.
pub fn step_tab(len: usize, current: usize, forward: bool) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let current = current.min(len - 1);
    Some(if forward {
        (current + 1) % len
    } else {
        (current + len - 1) % len
    })
}

/// `key` once node `removed` is gone: `None` for its own tabs, later nodes
/// move down one.
pub fn without_node(key: TabKey, removed: usize) -> Option<TabKey> {
    let Some(node) = key.node() else {
        return Some(key);
    };
    let node = match node.cmp(&removed) {
        std::cmp::Ordering::Less => node,
        std::cmp::Ordering::Equal => return None,
        std::cmp::Ordering::Greater => node - 1,
    };
    Some(match key {
        TabKey::Window { window, .. } => TabKey::Window { node, window },
        TabKey::Plain { .. } => TabKey::Plain { node },
        TabKey::Status { .. } => TabKey::Status { node },
    })
}

/// The tab to make active after the tabs went from `old` to `new`.
/// `active` indexes `old`; `map` renumbers an old key for `new` (`None`: its
/// node is gone). The active tab itself if it survived; else its node's
/// status or plain tab (a session that ended or fell back keeps its place),
/// or, for a status or plain tab, the node's first tab (it attached); else
/// the nearest survivor after it, then before it
/// ([`focus_after_close`]'s order); else the first tab.
pub fn retarget(
    old: &[TabKey],
    new: &[TabKey],
    active: usize,
    map: impl Fn(TabKey) -> Option<TabKey>,
) -> Option<usize> {
    let find = |key: TabKey| new.iter().position(|k| *k == key);
    let first = (!new.is_empty()).then_some(0);
    let Some(key) = old.get(active).cloned() else {
        return first;
    };
    if let Some(key) = map(key) {
        if let Some(i) = find(key.clone()) {
            return Some(i);
        }
        // A status or plain tab that went away (the node attached): the
        // node's first tab. A closed window: the node's status tab if the
        // session ended or fell back; else a neighbour, below, as for any
        // closed tab.
        let same_node = |k: &TabKey| k.node().is_some() && k.node() == key.node();
        let successor = match key {
            TabKey::Window { .. } => new
                .iter()
                .position(|k| same_node(k) && !matches!(k, TabKey::Window { .. })),
            TabKey::Plain { .. } | TabKey::Status { .. } => new.iter().position(same_node),
        };
        if successor.is_some() {
            return successor;
        }
    }
    if let Some(i) = focus_after_close(old, active)
        .and_then(|next| map(old[next].clone()))
        .and_then(find)
    {
        return Some(i);
    }
    let after = old.iter().skip(active + 1);
    let before = old[..active].iter().rev();
    after
        .chain(before)
        .find_map(|k| map(k.clone()).and_then(find))
        .or(first)
}

/// One tab as drawn.
pub struct TabView {
    pub label: String,
    pub active: bool,
    /// The node is not attached: muted further.
    pub dimmed: bool,
}

/// A row of tabs in the Zed manner: each tab outlined on its right, the
/// inactive ones muted on the tab bar with a line under them, the active one
/// on the theme's active-tab background with no line under it, so it opens
/// onto the content below. A filler after the tabs carries the line on to
/// the row's end. Hovering a tab shows its close button. `on_select` and
/// `on_close` get the tab's index.
pub fn render_tab_bar(
    tabs: Vec<TabView>,
    colors: &ThemeColors,
    on_select: impl Fn(usize, &mut Window, &mut App) + 'static,
    on_close: impl Fn(usize, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let on_select = Rc::new(on_select);
    let on_close = Rc::new(on_close);
    let line = colors.border;
    div()
        .id("tab-bar")
        .flex_none()
        .h_full()
        .w_full()
        .flex()
        .overflow_x_scroll()
        .bg(colors.tab_bar_background)
        .text_size(px(13.))
        .children(tabs.into_iter().enumerate().map(|(i, tab)| {
            let on_select = on_select.clone();
            let on_close = on_close.clone();
            let group = SharedString::from(format!("tab-{i}"));
            let fg = if tab.dimmed {
                colors.text_disabled
            } else if tab.active {
                colors.text
            } else {
                colors.text_muted
            };
            // Always laid out, shown only while the tab is hovered, so the
            // tab's width doesn't jump.
            let close = div()
                .id(("tab-close", i))
                .debug_selector(move || format!("tab-close-{i}"))
                .flex_none()
                .size(px(18.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .opacity(0.)
                .group_hover(group.clone(), |s| s.opacity(1.))
                .hover(|s| s.bg(colors.ghost_element_hover))
                .cursor_pointer()
                .child(icon(Icon::Close, colors.icon_muted).size(px(12.)))
                // Closes on the press, as the strip's ⌄ opens its menu, and
                // the press stops here: it doesn't select the tab.
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    cx.stop_propagation();
                    on_close(i, window, cx)
                });
            div()
                .id(("tab", i))
                .group(group)
                .flex_none()
                .h_full()
                .max_w(px(240.))
                .pl(px(16.))
                .pr(px(6.))
                .flex()
                .items_center()
                .gap(px(6.))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_color(fg)
                .border_r_1()
                .border_color(line)
                .when(tab.active, |d| d.bg(colors.tab_active_background))
                .when(!tab.active, |d| {
                    d.bg(colors.tab_inactive_background)
                        .border_b_1()
                        .hover(|s| s.bg(colors.ghost_element_hover))
                })
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    on_select(i, window, cx)
                })
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(tab.label),
                )
                .child(close)
        }))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .h_full()
                .border_b_1()
                .border_color(line),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(node: usize, window: u32) -> TabKey {
        TabKey::Window {
            node,
            window: WindowId(window),
        }
    }

    #[test]
    fn tab_order_groups_by_node_then_index() {
        let nodes = [
            // Window ids and indexes disagree: the index orders.
            NodeTabs::Windows(vec![(WindowId(7), 2), (WindowId(3), 0), (WindowId(5), 1)]),
            NodeTabs::Plain,
            NodeTabs::Windows(vec![(WindowId(1), 1), (WindowId(0), 0)]),
            NodeTabs::Status,
            NodeTabs::Windows(vec![]),
        ];
        assert_eq!(
            tab_order(&nodes),
            vec![
                w(0, 3),
                w(0, 5),
                w(0, 7),
                TabKey::Plain { node: 1 },
                w(2, 0),
                w(2, 1),
                TabKey::Status { node: 3 },
                TabKey::Status { node: 4 },
            ]
        );
        assert_eq!(tab_order(&[]), vec![]);
    }

    #[test]
    fn focus_after_pane_close() {
        let order = [w(0, 0), w(0, 1), w(1, 0)];
        // Middle: the next tab.
        assert_eq!(focus_after_close(&order, 1), Some(2));
        // Last: the previous tab.
        assert_eq!(focus_after_close(&order, 2), Some(1));
        // First: the next tab.
        assert_eq!(focus_after_close(&order, 0), Some(1));
        // Only: nothing.
        assert_eq!(focus_after_close(&order[..1], 0), None);
        assert_eq!(focus_after_close(&[], 0), None);
    }

    #[test]
    fn select_tab_out_of_range_is_noop() {
        let order = [w(0, 0), w(0, 1), TabKey::Plain { node: 1 }];
        assert_eq!(select_tab(&order, 1), Some(0));
        assert_eq!(select_tab(&order, 3), Some(2));
        assert_eq!(select_tab(&order, 4), None);
        assert_eq!(select_tab(&order, 9), None);
        assert_eq!(select_tab(&order, 0), None);
        assert_eq!(select_tab(&[], 1), None);
    }

    #[test]
    fn active_tab_follows_order_changes() {
        let same = |k: TabKey| Some(k);
        let old = [w(0, 0), w(0, 1), w(1, 0)];
        // Still there: stays, wherever it moved.
        assert_eq!(retarget(&old, &[w(0, 1), w(1, 0)], 1, same), Some(0));
        // Window closed in the middle: the next tab.
        assert_eq!(retarget(&old, &[w(0, 0), w(1, 0)], 1, same), Some(1));
        // The last tab closed: the previous one.
        assert_eq!(retarget(&old, &[w(0, 0), w(0, 1)], 2, same), Some(1));
        // A status tab whose node attached: that node's first window, not
        // a neighbour on another host.
        let old_status = [w(0, 0), TabKey::Status { node: 1 }];
        assert_eq!(retarget(&old_status, &[w(0, 0), w(1, 0)], 1, same), Some(1));
        // Reconnect after Ended, another node present: the reattached
        // node's first window.
        let ended_first = [TabKey::Status { node: 0 }, w(1, 0)];
        assert_eq!(
            retarget(&ended_first, &[w(0, 5), w(0, 6), w(1, 0)], 0, same),
            Some(0)
        );
        // Session ended: the node's status tab.
        let ended = [TabKey::Status { node: 0 }, w(1, 0)];
        assert_eq!(retarget(&old, &ended, 1, same), Some(0));
        // Node 0 removed: node 1 renumbers to 0 and takes focus.
        assert_eq!(
            retarget(&old, &[w(0, 0)], 0, |k| without_node(k, 0)),
            Some(0)
        );
        assert_eq!(
            without_node(TabKey::Plain { node: 2 }, 1),
            Some(TabKey::Plain { node: 1 })
        );
        assert_eq!(
            without_node(TabKey::Status { node: 0 }, 1),
            Some(TabKey::Status { node: 0 })
        );
        // Neighbours gone too: walks on until a survivor.
        let old = [w(0, 0), w(1, 0), w(1, 1), w(2, 0)];
        assert_eq!(retarget(&old, &[w(0, 0)], 1, same), Some(0));
        assert_eq!(retarget(&old, &[w(2, 0)], 1, same), Some(0));
        // Nothing left.
        assert_eq!(retarget(&old, &[], 1, same), None);
    }

    #[test]
    fn step_tab_wraps() {
        assert_eq!(step_tab(3, 0, true), Some(1));
        assert_eq!(step_tab(3, 2, true), Some(0));
        assert_eq!(step_tab(3, 0, false), Some(2));
        assert_eq!(step_tab(1, 0, false), Some(0));
        assert_eq!(step_tab(0, 0, true), None);
    }
}
