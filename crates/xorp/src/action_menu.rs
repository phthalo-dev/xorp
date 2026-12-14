//! The ⌘↩ action menu: which items a row offers ([`menu_items`]), which
//! need a confirm ([`needs_confirm`]) and the single-letter accelerators
//! ([`accelerated`]), all pure; and [`ActionMenu`], the popup the workspace
//! anchors at the row.
//!
//! Keys (the `ActionMenu` context): S D T R fire Start, Shutdown, Stop and
//! Reboot if shown and enabled; ↑ ↓ move, Enter chooses; Esc closes. An item
//! that needs a confirm replaces the list with its text and Cancel / Confirm
//! buttons, Cancel focused; Tab moves between them and Enter presses the
//! focused one.

use gpui::{
    App, Context, EventEmitter, FocusHandle, Focusable, FontWeight, InteractiveElement,
    IntoElement, MouseButton, ParentElement, Render, SharedString, StatefulInteractiveElement,
    Styled, Window, div, prelude::FluentBuilder, px,
};
use proxmox_api::PowerAction;
use proxmox_api::tls::Fingerprint;

use crate::host_key_prompt::button;
use crate::keymap::{
    ACTION_MENU_CONTEXT, FocusNext, FocusPrev, MenuClose, MenuDown, MenuEnter, MenuReboot,
    MenuShutdown, MenuStart, MenuStop, MenuUp,
};
use crate::servers::{ServerState, Servers, retrust_offer};
use crate::settings::ServerConfig;
use crate::theme::{ActiveThemeExt, TerminalTheme};
use crate::tree::{RowKey, guest_label};
use crate::tree_shell::GuestInfo;

const MENU_WIDTH: f32 = 220.;
const CONFIRM_WIDTH: f32 = 280.;

/// One entry of a row's action menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuItem {
    /// Select the row and focus its overview (what ⌘I does too).
    OpenDetails,
    /// An SSH session into the guest itself (what Enter on its row does
    /// too).
    SshToGuest,
    /// A container's shell through its node: a tmux window running `pct
    /// enter` (what Enter on a running container did in M3).
    PctEnter,
    Power(PowerAction),
    /// A stopped container: start it, then open its shell.
    StartAndEnter,
    /// A node's shell.
    Shell,
    /// A node's SSH address override.
    SetSshAddress,
    /// The add-server form, editing the server.
    EditServer,
    /// Enabled only on a certificate mismatch.
    TrustNewCertificate,
    /// Asks first.
    RemoveServer,
}

impl MenuItem {
    pub fn label(self) -> &'static str {
        match self {
            MenuItem::OpenDetails => "Open details",
            MenuItem::SshToGuest => "SSH to guest",
            MenuItem::PctEnter => "Shell (pct enter)",
            MenuItem::Power(PowerAction::Start) => "Start",
            MenuItem::Power(PowerAction::Shutdown) => "Shutdown",
            MenuItem::Power(PowerAction::Stop) => "Stop",
            MenuItem::Power(PowerAction::Reboot) => "Reboot",
            MenuItem::StartAndEnter => "Start and enter",
            MenuItem::Shell => "Open shell",
            MenuItem::SetSshAddress => "Set SSH address…",
            MenuItem::EditServer => "Edit…",
            MenuItem::TrustNewCertificate => "Trust new certificate…",
            MenuItem::RemoveServer => "Remove…",
        }
    }

    /// The accelerator shown beside the item.
    pub fn key_hint(self) -> Option<&'static str> {
        match self {
            MenuItem::Power(PowerAction::Start) => Some("S"),
            MenuItem::Power(PowerAction::Shutdown) => Some("D"),
            MenuItem::Power(PowerAction::Stop) => Some("T"),
            MenuItem::Power(PowerAction::Reboot) => Some("R"),
            _ => None,
        }
    }
}

/// The items a row's menu shows, each with whether it is enabled.
///
/// - A guest (`guest_status` is its `/cluster/resources` status): Open
///   details first, always (a template offers nothing else). Then SSH to
///   guest and, for a container (`lxc`), Shell (pct enter), both enabled
///   only while it runs. Then its power items: running offers Shutdown,
///   Reboot and Stop; stopped offers Start; paused offers Stop; any other
///   status none. A stopped container offers Start and enter before them.
///   While a power action is `pending` for it, every power and start item
///   is disabled.
/// - A node: Open details, Shell and Set SSH address….
/// - A server: Edit, Trust new certificate… (enabled only when
///   `cert_mismatch`) and Remove.
/// - Storage rows: nothing.
pub fn menu_items(
    row: &RowKey,
    guest_status: Option<&str>,
    template: bool,
    pending: bool,
    cert_mismatch: bool,
    lxc: bool,
) -> Vec<(MenuItem, bool)> {
    use PowerAction::*;
    match row {
        RowKey::Guest { .. } => {
            let mut items = vec![(MenuItem::OpenDetails, true)];
            if template {
                return items;
            }
            let running = guest_status == Some("running");
            items.push((MenuItem::SshToGuest, running));
            if lxc {
                items.push((MenuItem::PctEnter, running));
            }
            let power: &[PowerAction] = match guest_status {
                Some("running") => &[Shutdown, Reboot, Stop],
                Some("stopped") => &[Start],
                Some("paused") => &[Stop],
                _ => &[],
            };
            let enter = (lxc && guest_status == Some("stopped")).then_some(MenuItem::StartAndEnter);
            items.extend(
                enter
                    .into_iter()
                    .chain(power.iter().map(|&a| MenuItem::Power(a)))
                    .map(|item| (item, !pending)),
            );
            items
        }
        RowKey::Node { .. } => vec![
            (MenuItem::OpenDetails, true),
            (MenuItem::Shell, true),
            (MenuItem::SetSshAddress, true),
        ],
        RowKey::Server(_) => vec![
            (MenuItem::EditServer, true),
            (MenuItem::TrustNewCertificate, cert_mismatch),
            (MenuItem::RemoveServer, true),
        ],
        RowKey::StorageGroup { .. } | RowKey::Storage { .. } => Vec::new(),
    }
}

/// The menu for `row` as the servers stand now: its title and items.
/// `None` when the row offers nothing (storage) or is gone. A guest always
/// gets a menu (a template: Open details only).
pub fn menu_for(row: &RowKey, servers: &Servers) -> Option<(String, Vec<(MenuItem, bool)>)> {
    let state = servers.state(row.server())?;
    let (title, guest_status, template, pending, lxc) = match row {
        RowKey::Guest { vmid, .. } => {
            let g = GuestInfo::find(&state.resources, *vmid)?;
            let label = guest_label(*vmid, g.name);
            let lxc = g.kind == proxmox_api::GuestKind::Lxc;
            (
                label,
                Some(g.status),
                g.template,
                state.pending.contains(vmid),
                lxc,
            )
        }
        RowKey::Node { node, .. } => (node.clone(), None, false, false, false),
        RowKey::Server(_) => (state.config.label.clone(), None, false, false, false),
        RowKey::StorageGroup { .. } | RowKey::Storage { .. } => return None,
    };
    let mismatch = retrust_offer(state.cert_problem.as_ref()).is_some();
    let items = menu_items(row, guest_status, template, pending, mismatch, lxc);
    if items.is_empty() && !matches!(row, RowKey::Guest { .. }) {
        return None;
    }
    Some((title, items))
}

/// What a server row's item does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerAction {
    /// The add-server form in edit mode, prefilled with this config.
    Edit(ServerConfig),
    /// The changed-certificate prompt for `host`: these two fingerprints,
    /// and on Trust a probe pinned to `presented`.
    TrustNew {
        host: String,
        expected: Fingerprint,
        presented: Fingerprint,
    },
    /// Remove the server (already confirmed).
    Remove,
}

/// What choosing `item` on a server's row does as the server stands now
/// (`state`): `None` for a non-server item, and for Trust new
/// certificate… unless the server is halted on a changed certificate
/// ([`retrust_offer`]); never for an untrusted one.
pub fn server_action(item: MenuItem, state: &ServerState) -> Option<ServerAction> {
    match item {
        MenuItem::EditServer => Some(ServerAction::Edit(state.config.clone())),
        MenuItem::TrustNewCertificate => {
            let (expected, presented) = retrust_offer(state.cert_problem.as_ref())?;
            Some(ServerAction::TrustNew {
                host: state.config.host.clone(),
                expected,
                presented,
            })
        }
        MenuItem::RemoveServer => Some(ServerAction::Remove),
        _ => None,
    }
}

/// Whether choosing `item` asks first: Stop, Reboot and Remove.
/// Derived from [`confirm_text`], the one place that decides it.
pub fn needs_confirm(item: &MenuItem) -> bool {
    confirm_text(item, "").is_some()
}

/// The confirm's text for `item` on the row labelled `label` (a guest's
/// `{vmid} {name}`, a server's label); `None` if it needs none. The single
/// source of which items ask first: [`needs_confirm`] and the menu's
/// choice both go by it.
pub fn confirm_text(item: &MenuItem, label: &str) -> Option<String> {
    match item {
        MenuItem::Power(PowerAction::Stop) => Some(format!("Stop {label}?")),
        MenuItem::Power(PowerAction::Reboot) => Some(format!("Reboot {label}?")),
        MenuItem::RemoveServer => Some(format!(
            "Remove {label}? Its API token is deleted from Keychain."
        )),
        _ => None,
    }
}

/// The item a typed letter stands for: S start, D shutdown, T stop, R
/// reboot (either case).
pub fn accelerator(key: &str) -> Option<MenuItem> {
    let action = match key.to_ascii_lowercase().as_str() {
        "s" => PowerAction::Start,
        "d" => PowerAction::Shutdown,
        "t" => PowerAction::Stop,
        "r" => PowerAction::Reboot,
        _ => return None,
    };
    Some(MenuItem::Power(action))
}

/// The item `key` fires in a menu showing `items`: its accelerator's item,
/// if shown and enabled.
pub fn accelerated(items: &[(MenuItem, bool)], key: &str) -> Option<MenuItem> {
    let item = accelerator(key)?;
    items
        .iter()
        .any(|&(i, enabled)| i == item && enabled)
        .then_some(item)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionMenuEvent {
    /// An enabled item was chosen (and confirmed, if it needs it).
    Run(MenuItem),
    /// Esc, Cancel, or a click outside.
    Close,
}

/// The open menu for one row.
pub struct ActionMenu {
    /// The row's label: the menu's heading and the confirm's subject.
    title: SharedString,
    items: Vec<(MenuItem, bool)>,
    /// The highlighted item (↑ ↓, Enter), if any is enabled.
    highlighted: Option<usize>,
    /// The item awaiting confirmation and its text.
    confirm: Option<(MenuItem, SharedString)>,
    focus_handle: FocusHandle,
    cancel_focus: FocusHandle,
    confirm_focus: FocusHandle,
}

impl EventEmitter<ActionMenuEvent> for ActionMenu {}

impl ActionMenu {
    pub fn new(title: String, items: Vec<(MenuItem, bool)>, cx: &mut Context<Self>) -> Self {
        let highlighted = items.iter().position(|&(_, enabled)| enabled);
        ActionMenu {
            title: title.into(),
            items,
            highlighted,
            confirm: None,
            focus_handle: cx.focus_handle(),
            cancel_focus: cx.focus_handle(),
            confirm_focus: cx.focus_handle(),
        }
    }

    pub fn items(&self) -> &[(MenuItem, bool)] {
        &self.items
    }

    /// The confirm's text while one is shown.
    pub fn confirming(&self) -> Option<&str> {
        self.confirm.as_ref().map(|(_, text)| text.as_ref())
    }

    /// Chooses `item` if it is shown and enabled: asks first if it needs
    /// it, else emits `Run`.
    fn choose(&mut self, item: MenuItem, window: &mut Window, cx: &mut Context<Self>) {
        if self.confirm.is_some() || !self.items.contains(&(item, true)) {
            return;
        }
        match confirm_text(&item, &self.title) {
            Some(text) => {
                self.confirm = Some((item, text.into()));
                window.focus(&self.cancel_focus, cx);
                cx.notify();
            }
            None => cx.emit(ActionMenuEvent::Run(item)),
        }
    }

    fn accelerate(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.confirm.is_some() {
            return;
        }
        if let Some(item) = accelerated(&self.items, key) {
            self.choose(item, window, cx);
        }
    }

    /// Moves the highlight to the next enabled item, not wrapping.
    fn step(&mut self, down: bool, cx: &mut Context<Self>) {
        if self.confirm.is_some() {
            return;
        }
        let enabled: Vec<usize> = (0..self.items.len()).filter(|&i| self.items[i].1).collect();
        let next = match (self.highlighted, down) {
            (None, _) => enabled.first().copied(),
            (Some(h), true) => enabled.iter().copied().find(|&i| i > h).or(Some(h)),
            (Some(h), false) => enabled.iter().rev().copied().find(|&i| i < h).or(Some(h)),
        };
        if next != self.highlighted {
            self.highlighted = next;
            cx.notify();
        }
    }

    fn enter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match &self.confirm {
            Some((item, _)) => {
                if self.confirm_focus.is_focused(window) {
                    cx.emit(ActionMenuEvent::Run(*item));
                } else {
                    cx.emit(ActionMenuEvent::Close);
                }
            }
            None => {
                if let Some(&(item, _)) = self.highlighted.and_then(|i| self.items.get(i)) {
                    self.choose(item, window, cx);
                }
            }
        }
    }

    fn focus_step(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.confirm.is_none() {
            return;
        }
        let target = if self.cancel_focus.is_focused(window) {
            &self.confirm_focus
        } else {
            &self.cancel_focus
        };
        window.focus(target, cx);
        cx.notify();
    }

    fn render_list(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = TerminalTheme::from_theme(cx.theme());
        let muted = theme.ansi[8];
        let rows = self.items.iter().enumerate().map(|(i, &(item, enabled))| {
            let highlighted = self.highlighted == Some(i);
            div()
                .id(("action-menu-item", i))
                .h(px(24.))
                .px(px(10.))
                .flex()
                .items_center()
                .justify_between()
                .rounded(px(4.))
                .text_color(if enabled { theme.foreground } else { muted })
                .when(highlighted, |d| d.bg(theme.selection))
                .when(enabled && !highlighted, |d| {
                    d.hover(|s| s.bg(theme.selection.opacity(0.5)))
                })
                .when(enabled, |d| d.cursor_pointer())
                .child(item.label())
                .children(
                    item.key_hint()
                        .map(|k| div().text_size(px(11.)).text_color(muted).child(k)),
                )
                .on_click(cx.listener(move |menu, _, window, cx| menu.choose(item, window, cx)))
        });
        let empty = self.items.is_empty().then(|| {
            div()
                .px(px(10.))
                .py(px(4.))
                .text_color(muted)
                .child("No actions")
        });
        div()
            .w(px(MENU_WIDTH))
            .p(px(4.))
            .flex()
            .flex_col()
            .child(
                div()
                    .px(px(10.))
                    .py(px(4.))
                    .text_size(px(11.))
                    .text_color(muted)
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(self.title.clone()),
            )
            .children(rows)
            .children(empty)
            .into_any_element()
    }

    fn render_confirm(
        &self,
        item: MenuItem,
        text: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let theme = TerminalTheme::from_theme(cx.theme());
        let cancel = button(
            "action-menu-cancel",
            "Cancel".into(),
            &self.cancel_focus,
            self.cancel_focus.is_focused(window),
            theme.selection,
            &theme,
        )
        .on_click(cx.listener(|menu, _, _, cx| {
            if menu.confirm.is_some() {
                cx.emit(ActionMenuEvent::Close);
            }
        }));
        let confirm = button(
            "action-menu-confirm",
            item.label().trim_end_matches('…').to_owned().into(),
            &self.confirm_focus,
            self.confirm_focus.is_focused(window),
            theme.ansi[1].opacity(0.55),
            &theme,
        )
        .on_click(cx.listener(move |menu, _, _, cx| {
            if menu.confirm.is_some() {
                cx.emit(ActionMenuEvent::Run(item));
            }
        }));
        div()
            .w(px(CONFIRM_WIDTH))
            .p(px(14.))
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(div().font_weight(FontWeight::MEDIUM).child(text))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(cancel)
                    .child(confirm),
            )
            .into_any_element()
    }
}

impl Focusable for ActionMenu {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ActionMenu {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = TerminalTheme::from_theme(cx.theme());
        let body = match self.confirm.clone() {
            Some((item, text)) => self.render_confirm(item, text, window, cx),
            None => self.render_list(cx),
        };
        div()
            .id("action-menu")
            .key_context(ACTION_MENU_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|m, _: &MenuStart, w, cx| m.accelerate("s", w, cx)))
            .on_action(cx.listener(|m, _: &MenuShutdown, w, cx| m.accelerate("d", w, cx)))
            .on_action(cx.listener(|m, _: &MenuStop, w, cx| m.accelerate("t", w, cx)))
            .on_action(cx.listener(|m, _: &MenuReboot, w, cx| m.accelerate("r", w, cx)))
            .on_action(cx.listener(|m, _: &MenuUp, _, cx| m.step(false, cx)))
            .on_action(cx.listener(|m, _: &MenuDown, _, cx| m.step(true, cx)))
            .on_action(cx.listener(|m, _: &MenuEnter, w, cx| m.enter(w, cx)))
            .on_action(cx.listener(|_, _: &MenuClose, _, cx| cx.emit(ActionMenuEvent::Close)))
            .on_action(cx.listener(|m, _: &FocusNext, w, cx| m.focus_step(w, cx)))
            .on_action(cx.listener(|m, _: &FocusPrev, w, cx| m.focus_step(w, cx)))
            // A press inside never reaches the backdrop behind.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .rounded(px(6.))
            .border_1()
            .border_color(theme.selection)
            .bg(theme.background)
            .shadow_lg()
            .text_color(theme.foreground)
            .text_size(px(13.))
            .child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn guest() -> RowKey {
        RowKey::Guest {
            server: "s1".into(),
            vmid: 102,
        }
    }

    fn power(action: PowerAction) -> MenuItem {
        MenuItem::Power(action)
    }

    /// A VM's items after Open details and SSH to guest: its power items.
    fn vm_power(status: &str, template: bool, pending: bool) -> Vec<(MenuItem, bool)> {
        let items = menu_items(&guest(), Some(status), template, pending, false, false);
        if template {
            assert_eq!(items, vec![(MenuItem::OpenDetails, true)], "template");
            return Vec::new();
        }
        assert_eq!(items[0], (MenuItem::OpenDetails, true));
        assert_eq!(items[1], (MenuItem::SshToGuest, status == "running"));
        items[2..].to_vec()
    }

    /// ⌘↩ on a node: Open details first, then the M3 items.
    #[test]
    fn node_menu_open_details_first() {
        let node = RowKey::Node {
            server: "s1".into(),
            node: "pve1".into(),
        };
        let items = menu_items(&node, None, false, false, false, false);
        assert_eq!(items[0], (MenuItem::OpenDetails, true));
        assert_eq!(
            &items[1..],
            &[(MenuItem::Shell, true), (MenuItem::SetSshAddress, true)]
        );
    }

    #[test]
    fn menu_items_by_status() {
        use PowerAction::*;
        let items = vm_power;
        assert_eq!(
            items("running", false, false),
            vec![
                (power(Shutdown), true),
                (power(Reboot), true),
                (power(Stop), true)
            ]
        );
        assert_eq!(items("stopped", false, false), vec![(power(Start), true)]);
        assert_eq!(items("paused", false, false), vec![(power(Stop), true)]);
        assert_eq!(items("unknown", false, false), vec![]);
        assert_eq!(items("stopped", true, false), vec![], "template");
        assert_eq!(items("running", true, false), vec![], "template");
        assert_eq!(
            items("running", false, true),
            vec![
                (power(Shutdown), false),
                (power(Reboot), false),
                (power(Stop), false)
            ],
            "pending: shown, all disabled"
        );
        assert_eq!(items("stopped", false, true), vec![(power(Start), false)]);

        let node = RowKey::Node {
            server: "s1".into(),
            node: "pve1".into(),
        };
        assert_eq!(
            menu_items(&node, None, false, false, false, false),
            vec![
                (MenuItem::OpenDetails, true),
                (MenuItem::Shell, true),
                (MenuItem::SetSshAddress, true)
            ]
        );
        let storage = RowKey::Storage {
            server: "s1".into(),
            node: "pve1".into(),
            storage: "local".into(),
        };
        assert_eq!(
            menu_items(&storage, None, false, false, false, false),
            vec![]
        );
        let group = RowKey::StorageGroup {
            server: "s1".into(),
            node: "pve1".into(),
        };
        assert_eq!(menu_items(&group, None, false, false, false, false), vec![]);
    }

    /// A container's items after Open details, SSH to guest and Shell (pct
    /// enter): Start and enter and its power items.
    fn ct_power(status: &str, template: bool, pending: bool) -> Vec<(MenuItem, bool)> {
        let items = menu_items(&guest(), Some(status), template, pending, false, true);
        if template {
            assert_eq!(items, vec![(MenuItem::OpenDetails, true)], "template");
            return Vec::new();
        }
        let running = status == "running";
        assert_eq!(
            items[..3],
            [
                (MenuItem::OpenDetails, true),
                (MenuItem::SshToGuest, running),
                (MenuItem::PctEnter, running)
            ]
        );
        items[3..].to_vec()
    }

    #[test]
    fn stopped_container_offers_start_and_enter_first() {
        use PowerAction::*;
        let items = ct_power;
        assert_eq!(
            items("stopped", false, false),
            vec![(MenuItem::StartAndEnter, true), (power(Start), true)]
        );
        assert_eq!(
            items("stopped", false, true),
            vec![(MenuItem::StartAndEnter, false), (power(Start), false)],
            "pending: disabled"
        );
        assert_eq!(items("stopped", true, false), vec![], "template: none");
        assert_eq!(items("running", false, false).len(), 3, "no start item");
        assert_eq!(items("paused", false, false), vec![(power(Stop), true)]);
        // A stopped VM: Start only.
        assert_eq!(
            vm_power("stopped", false, false),
            vec![(power(Start), true)]
        );
        assert_eq!(MenuItem::StartAndEnter.label(), "Start and enter");
        assert_eq!(MenuItem::SetSshAddress.label(), "Set SSH address…");
    }

    /// Every guest's menu starts with Open details, templates included.
    #[test]
    fn guest_menu_has_open_details_first() {
        for lxc in [false, true] {
            for status in ["running", "stopped", "paused", "unknown"] {
                for template in [false, true] {
                    let items = menu_items(&guest(), Some(status), template, false, false, lxc);
                    assert_eq!(
                        items.first(),
                        Some(&(MenuItem::OpenDetails, true)),
                        "{lxc} {status} {template}"
                    );
                }
            }
        }
        assert_eq!(MenuItem::OpenDetails.label(), "Open details");
        assert!(!needs_confirm(&MenuItem::OpenDetails));
    }

    /// SSH to guest: VMs and containers, not templates; enabled only while
    /// the guest runs (a pending power action doesn't disable it).
    #[test]
    fn ssh_disabled_when_stopped() {
        let ssh = |status, template, pending, lxc| {
            menu_items(&guest(), Some(status), template, pending, false, lxc)
                .into_iter()
                .find(|(item, _)| *item == MenuItem::SshToGuest)
                .map(|(_, enabled)| enabled)
        };
        for lxc in [false, true] {
            assert_eq!(ssh("running", false, false, lxc), Some(true));
            assert_eq!(ssh("running", false, true, lxc), Some(true), "pending");
            assert_eq!(ssh("stopped", false, false, lxc), Some(false));
            assert_eq!(ssh("paused", false, false, lxc), Some(false));
            assert_eq!(ssh("running", true, false, lxc), None, "template");
        }
        assert_eq!(MenuItem::SshToGuest.label(), "SSH to guest");
        assert!(!needs_confirm(&MenuItem::SshToGuest));
    }

    /// A container keeps M3's Enter path as Shell (pct enter); a VM has
    /// none.
    #[test]
    fn container_keeps_pct_enter_item() {
        let pct = |status, template, lxc| {
            menu_items(&guest(), Some(status), template, false, false, lxc)
                .into_iter()
                .find(|(item, _)| *item == MenuItem::PctEnter)
                .map(|(_, enabled)| enabled)
        };
        assert_eq!(pct("running", false, true), Some(true));
        assert_eq!(pct("stopped", false, true), Some(false));
        assert_eq!(pct("running", true, true), None, "template");
        assert_eq!(pct("running", false, false), None, "VM");
        assert_eq!(MenuItem::PctEnter.label(), "Shell (pct enter)");
        assert!(!needs_confirm(&MenuItem::PctEnter));
    }

    #[test]
    fn server_menu_trust_only_on_mismatch() {
        let server = RowKey::Server("s1".into());
        assert_eq!(
            menu_items(&server, None, false, false, false, false),
            vec![
                (MenuItem::EditServer, true),
                (MenuItem::TrustNewCertificate, false),
                (MenuItem::RemoveServer, true)
            ]
        );
        assert_eq!(
            menu_items(&server, None, false, false, true, false),
            vec![
                (MenuItem::EditServer, true),
                (MenuItem::TrustNewCertificate, true),
                (MenuItem::RemoveServer, true)
            ]
        );
    }

    #[test]
    fn confirm_only_destructive() {
        use PowerAction::*;
        assert!(needs_confirm(&power(Stop)));
        assert!(needs_confirm(&power(Reboot)));
        assert!(needs_confirm(&MenuItem::RemoveServer));
        for item in [
            MenuItem::OpenDetails,
            MenuItem::SshToGuest,
            MenuItem::PctEnter,
            power(Start),
            power(Shutdown),
            MenuItem::StartAndEnter,
            MenuItem::Shell,
            MenuItem::SetSshAddress,
            MenuItem::EditServer,
            MenuItem::TrustNewCertificate,
        ] {
            assert!(!needs_confirm(&item), "{item:?}");
            assert_eq!(confirm_text(&item, "102 db"), None);
        }
        assert_eq!(
            confirm_text(&power(Stop), "102 db").as_deref(),
            Some("Stop 102 db?")
        );
        assert_eq!(
            confirm_text(&power(Reboot), "102 db").as_deref(),
            Some("Reboot 102 db?")
        );
        assert_eq!(
            confirm_text(&MenuItem::RemoveServer, "Lab").as_deref(),
            Some("Remove Lab? Its API token is deleted from Keychain.")
        );
    }

    #[test]
    fn accelerators_map() {
        use PowerAction::*;
        assert_eq!(accelerator("s"), Some(power(Start)));
        assert_eq!(accelerator("d"), Some(power(Shutdown)));
        assert_eq!(accelerator("t"), Some(power(Stop)));
        assert_eq!(accelerator("r"), Some(power(Reboot)));
        assert_eq!(accelerator("T"), Some(power(Stop)));
        assert_eq!(accelerator("x"), None);
        assert_eq!(accelerator(""), None);

        let running = menu_items(&guest(), Some("running"), false, false, false, false);
        assert_eq!(accelerated(&running, "t"), Some(power(Stop)));
        assert_eq!(accelerated(&running, "d"), Some(power(Shutdown)));
        assert_eq!(accelerated(&running, "r"), Some(power(Reboot)));
        assert_eq!(accelerated(&running, "s"), None, "not shown: nothing");
        let stopped = menu_items(&guest(), Some("stopped"), false, false, false, false);
        assert_eq!(accelerated(&stopped, "s"), Some(power(Start)));
        assert_eq!(accelerated(&stopped, "t"), None);
        let pending = menu_items(&guest(), Some("running"), false, true, false, false);
        for key in ["s", "d", "t", "r"] {
            assert_eq!(accelerated(&pending, key), None, "disabled: nothing");
        }
    }
}

#[cfg(test)]
mod view_tests {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::Arc;

    use gpui::{AppContext, Entity, TestAppContext, VisualTestContext};
    use proxmox_api::{GuestKind, MemorySecrets, Resource, SecretStore};

    use super::*;
    use crate::settings::{ServerConfig, Settings};

    /// A server with no secret (it never connects) holding a running
    /// container 100 and a stopped VM 101.
    fn lab(cx: &mut TestAppContext) -> Entity<Servers> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let mut settings = Settings::default();
        settings.upsert_server(ServerConfig {
            id: "s1".into(),
            label: "Lab".into(),
            host: "pve.invalid".into(),
            port: 8006,
            token_id: "root@pam!xorp".into(),
            cert_sha256: None,
            cert_system_trusted: false,
            node_overrides: Default::default(),
            guests: Default::default(),
        });
        settings.save(&path).unwrap();
        let store: Arc<dyn SecretStore> = Arc::new(MemorySecrets::new());
        let servers = cx.new(|cx| Servers::new(Some(path), store, cx));
        cx.run_until_parked();
        let guest = |kind, vmid, name: &str, status: &str| Resource::Guest {
            kind,
            vmid,
            node: "pve1".into(),
            name: Some(name.into()),
            status: status.into(),
            template: false,
            cpu: None,
            maxcpu: None,
            mem: None,
            maxmem: None,
            memhost: None,
            disk: None,
            maxdisk: None,
            netin: None,
            netout: None,
        };
        let resources = vec![
            guest(GuestKind::Lxc, 100, "web", "running"),
            guest(GuestKind::Qemu, 101, "win", "stopped"),
        ];
        servers.update(cx, |s, cx| s.set_resources_for_test("s1", resources, cx));
        servers
    }

    fn row(vmid: u32) -> RowKey {
        RowKey::Guest {
            server: "s1".into(),
            vmid,
        }
    }

    #[test]
    fn menu_for_reads_status_and_pending() {
        use PowerAction::*;
        let mut cx = TestAppContext::single();
        let servers = lab(&mut cx);
        let menu =
            |cx: &mut TestAppContext, key: RowKey| servers.read_with(cx, |s, _| menu_for(&key, s));
        let (title, items) = menu(&mut cx, row(100)).unwrap();
        assert_eq!(title, "100 web");
        // Open details, SSH to guest, Shell (pct enter), three power items.
        assert_eq!(items.len(), 6);
        assert!(items.iter().all(|&(_, enabled)| enabled));
        assert_eq!(
            menu(&mut cx, row(101)).unwrap().1,
            vec![
                (MenuItem::OpenDetails, true),
                (MenuItem::SshToGuest, false),
                (MenuItem::Power(Start), true)
            ]
        );
        assert_eq!(menu(&mut cx, row(999)), None, "gone");
        let storage = RowKey::Storage {
            server: "s1".into(),
            node: "pve1".into(),
            storage: "local".into(),
        };
        assert_eq!(menu(&mut cx, storage), None);

        servers.update(&mut cx, |s, cx| s.mark_pending_for_test("s1", 100, cx));
        let (_, items) = menu(&mut cx, row(100)).unwrap();
        assert!(
            items[3..].iter().all(|&(_, enabled)| !enabled),
            "pending: power items disabled"
        );
        assert!(items[..3].iter().all(|&(_, enabled)| enabled));
    }

    fn open(
        cx: &mut TestAppContext,
        items: Vec<(MenuItem, bool)>,
    ) -> (
        Entity<ActionMenu>,
        VisualTestContext,
        Rc<RefCell<Vec<ActionMenuEvent>>>,
    ) {
        cx.update(crate::keymap::bind_keys);
        let window = cx.add_window(|_, cx| ActionMenu::new("100 web".into(), items, cx));
        let view = window.root(cx).unwrap();
        let events = Rc::new(RefCell::new(Vec::new()));
        let seen = events.clone();
        cx.update(|cx| {
            cx.subscribe(&view, move |_, e: &ActionMenuEvent, _| {
                seen.borrow_mut().push(*e)
            })
            .detach()
        });
        window
            .update(cx, |m, window, cx| window.focus(&m.focus_handle(cx), cx))
            .unwrap();
        let vcx = VisualTestContext::from_window(window.into(), cx);
        (view, vcx, events)
    }

    fn running() -> Vec<(MenuItem, bool)> {
        menu_items(&row(100), Some("running"), false, false, false, false)
    }

    /// T on a running guest asks first, Cancel focused: Enter cancels.
    #[test]
    fn stop_asks_for_confirmation() {
        let mut cx = TestAppContext::single();
        let (view, mut vcx, events) = open(&mut cx, running());

        vcx.simulate_keystrokes("s");
        assert!(events.borrow().is_empty(), "no Start on a running guest");
        assert!(view.read_with(&vcx, |m, _| m.confirming().is_none()));

        vcx.simulate_keystrokes("t");
        assert_eq!(
            view.read_with(&vcx, |m, _| m.confirming().map(str::to_owned)),
            Some("Stop 100 web?".to_owned())
        );
        assert!(
            events.borrow().is_empty(),
            "nothing runs before the confirm"
        );
        // Accelerators are inert in the confirm.
        vcx.simulate_keystrokes("d");
        assert!(events.borrow().is_empty());

        vcx.simulate_keystrokes("enter");
        assert_eq!(*events.borrow(), vec![ActionMenuEvent::Close]);
    }

    #[test]
    fn confirm_runs_after_tab_and_shutdown_runs_at_once() {
        let mut cx = TestAppContext::single();
        let (_view, mut vcx, events) = open(&mut cx, running());
        vcx.simulate_keystrokes("t tab enter");
        assert_eq!(
            *events.borrow(),
            vec![ActionMenuEvent::Run(MenuItem::Power(PowerAction::Stop))]
        );

        let mut cx = TestAppContext::single();
        let (_view, mut vcx, events) = open(&mut cx, running());
        vcx.simulate_keystrokes("d");
        assert_eq!(
            *events.borrow(),
            vec![ActionMenuEvent::Run(MenuItem::Power(PowerAction::Shutdown))]
        );

        // Arrows and Enter: the first item (Open details) is highlighted,
        // ↓ moves on: past SSH to guest and Shutdown to Reboot.
        let mut cx = TestAppContext::single();
        let (_view, mut vcx, events) = open(&mut cx, running());
        vcx.simulate_keystrokes("down down down down down up enter");
        assert_eq!(*events.borrow(), vec![], "Reboot needs a confirm");
        vcx.simulate_keystrokes("escape");
        assert_eq!(*events.borrow(), vec![ActionMenuEvent::Close]);
    }

    #[test]
    fn pending_menu_fires_nothing() {
        let mut cx = TestAppContext::single();
        let items = menu_items(&row(100), Some("running"), false, true, false, false);
        let (view, mut vcx, events) = open(&mut cx, items);
        vcx.simulate_keystrokes("s d t r");
        assert!(events.borrow().is_empty());
        assert!(view.read_with(&vcx, |m, _| m.confirming().is_none()));
        // Only Open details and SSH to guest are left to choose.
        vcx.simulate_keystrokes("down down down enter");
        assert_eq!(
            *events.borrow(),
            vec![ActionMenuEvent::Run(MenuItem::SshToGuest)]
        );
    }

    fn fp(byte: u8) -> proxmox_api::tls::Fingerprint {
        vec![format!("{byte:02X}"); 32].join(":").parse().unwrap()
    }

    /// The server row's menu and what each item does, per server state:
    /// connected, a changed certificate, an untrusted one, connecting.
    #[test]
    fn server_menu_dispatch_per_state() {
        use proxmox_api::tls::CertProblem;
        let mut cx = TestAppContext::single();
        let servers = lab(&mut cx);
        let key = RowKey::Server("s1".into());
        let mismatch = CertProblem::Mismatch {
            expected: fp(0x11),
            presented: fp(0x22),
        };
        let untrusted = CertProblem::Untrusted {
            presented: fp(0x22),
        };
        let states: [(&str, Option<CertProblem>, bool); 4] = [
            ("connected", None, false),
            ("mismatch", Some(mismatch), false),
            ("untrusted", Some(untrusted), false),
            ("connecting", None, true),
        ];
        for (name, problem, connecting) in states {
            servers.update(&mut cx, |s, cx| {
                s.edit_state_for_test(
                    "s1",
                    |state| {
                        state.cert_problem = problem.clone();
                        state.connecting = connecting;
                    },
                    cx,
                )
            });
            let (title, items, actions) = servers.read_with(&cx, |s, _| {
                let (title, items) = menu_for(&key, s).unwrap();
                let state = s.state("s1").unwrap();
                let actions: Vec<_> = items
                    .iter()
                    .map(|&(item, _)| server_action(item, state))
                    .collect();
                (title, items, actions)
            });
            assert_eq!(title, "Lab", "{name}");
            let is_mismatch = name == "mismatch";
            assert_eq!(
                items,
                vec![
                    (MenuItem::EditServer, true),
                    (MenuItem::TrustNewCertificate, is_mismatch),
                    (MenuItem::RemoveServer, true)
                ],
                "{name}"
            );
            let config = servers.read_with(&cx, |s, _| s.state("s1").unwrap().config.clone());
            assert_eq!(actions[0], Some(ServerAction::Edit(config)), "{name}");
            let trust = is_mismatch.then(|| ServerAction::TrustNew {
                host: "pve.invalid".into(),
                expected: fp(0x11),
                presented: fp(0x22),
            });
            assert_eq!(actions[1], trust, "{name}: never on an untrusted cert");
            assert_eq!(actions[2], Some(ServerAction::Remove), "{name}");
        }
        // Not a server item: no server action.
        servers.read_with(&cx, |s, _| {
            let state = s.state("s1").unwrap();
            assert_eq!(server_action(MenuItem::Shell, state), None);
        });
    }

    /// Remove asks first, with the copy table's text, Cancel focused.
    #[test]
    fn remove_asks_with_the_exact_copy() {
        let mut cx = TestAppContext::single();
        let items = menu_items(
            &RowKey::Server("s1".into()),
            None,
            false,
            false,
            false,
            false,
        );
        cx.update(crate::keymap::bind_keys);
        let window = cx.add_window(|_, cx| ActionMenu::new("Lab".into(), items, cx));
        let view = window.root(&mut cx).unwrap();
        let events = Rc::new(RefCell::new(Vec::new()));
        let seen = events.clone();
        cx.update(|cx| {
            cx.subscribe(&view, move |_, e: &ActionMenuEvent, _| {
                seen.borrow_mut().push(*e)
            })
            .detach()
        });
        window
            .update(&mut cx, |m, window, cx| {
                window.focus(&m.focus_handle(cx), cx);
                m.choose(MenuItem::TrustNewCertificate, window, cx);
                assert!(m.confirming().is_none(), "disabled: nothing");
                m.choose(MenuItem::RemoveServer, window, cx);
            })
            .unwrap();
        assert_eq!(
            view.read_with(&cx, |m, _| m.confirming().map(str::to_owned)),
            Some("Remove Lab? Its API token is deleted from Keychain.".to_owned())
        );
        assert!(events.borrow().is_empty());
        let mut vcx = VisualTestContext::from_window(window.into(), &cx);
        vcx.simulate_keystrokes("tab enter");
        assert_eq!(
            *events.borrow(),
            vec![ActionMenuEvent::Run(MenuItem::RemoveServer)]
        );
    }
}
