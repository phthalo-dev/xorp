//! The centre: the overview of the selected sidebar row.
//!
//! The centre is a [`PaneTree`] with one leaf, the row shown (split-ready:
//! no split UI or key in M6). Overviews are made the first time their row
//! is selected and cached by [`RowKey`] while the app runs, so a guest's
//! section and unsaved Config edits, and a node's chart range, survive
//! selecting another row; a cached overview is dropped only when its server
//! is removed. A reset (another endpoint) keeps them (Ruling G): their data
//! refetches, and unsaved Config edits are rebased, not lost. Only the
//! shown overview's data is visible (polls), and none while the window is
//! hidden or the bottom dock is maximized (the centre isn't drawn).
//!
//! A guest row shows the M4 detail view, a node row the M5 node page, a
//! server row its cluster health, a storage pool row the node page in pool
//! mode, and a storage branch row a placeholder: its name, then "Overview
//! coming soon". With no server configured but a session open, the centre
//! offers Add server… instead.

use super::details::{DetailEntry, NodeDetailEntry, ServerHealthEntry};
use super::*;
use crate::pane_tree::PaneTree;
use crate::sidebar::find_row_in;

/// The placeholder's line under the row's name.
pub(super) const PLACEHOLDER_TEXT: &str = "Overview coming soon";
/// How long the selection must stay put before it is saved: holding an
/// arrow key writes the settings file once, not once per row.
pub(super) const SELECTION_SAVE_DELAY: Duration = Duration::from_millis(500);
/// The centre's line with no server configured.
pub(super) const NO_SERVER_TEXT: &str = "Add a Proxmox server to see overviews";

/// One row's overview.
pub(super) enum Overview {
    Guest(DetailEntry),
    Node(NodeDetailEntry),
    Server(ServerHealthEntry),
    /// A storage pool: the node page in pool mode.
    Storage(NodeDetailEntry),
    /// A storage branch row (M7 fills it in).
    Placeholder(RowKey),
}

impl Overview {
    /// Its view's focus; `None` for a placeholder (the centre's own).
    fn focus_handle(&self, cx: &App) -> Option<FocusHandle> {
        match self {
            Overview::Guest(d) => Some(d.view.focus_handle(cx)),
            Overview::Node(d) | Overview::Storage(d) => Some(d.view.focus_handle(cx)),
            Overview::Server(d) => Some(d.view.focus_handle(cx)),
            Overview::Placeholder(_) => None,
        }
    }

    /// Shows or hides its data: only a visible one polls.
    fn set_visible(&self, visible: bool, cx: &mut App) {
        match self {
            Overview::Guest(d) => d.data.update(cx, |d, cx| d.set_visible(visible, cx)),
            Overview::Node(d) | Overview::Storage(d) => {
                d.data.update(cx, |d, cx| d.set_visible(visible, cx))
            }
            Overview::Server(d) => d.data.update(cx, |d, cx| d.set_visible(visible, cx)),
            Overview::Placeholder(_) => {}
        }
    }
}

/// The centre's pane tree and the overviews made so far.
pub(super) struct Overviews {
    /// The row each pane shows; one pane in M6.
    pub(super) centre: PaneTree<Option<RowKey>>,
    pub(super) cache: HashMap<RowKey, Overview>,
}

impl Overviews {
    pub(super) fn new() -> Self {
        Overviews {
            centre: PaneTree::Leaf(None),
            cache: HashMap::new(),
        }
    }

    /// The row the centre shows.
    pub(super) fn shown(&self) -> Option<&RowKey> {
        self.centre.leaves().into_iter().next()?.as_ref()
    }

    fn set_shown(&mut self, key: Option<RowKey>) {
        if let Some(leaf) = self.centre.leaf_mut() {
            *leaf = key;
        }
    }

    pub(super) fn guests(&self) -> impl Iterator<Item = &DetailEntry> {
        self.cache.values().filter_map(|o| match o {
            Overview::Guest(d) => Some(d),
            _ => None,
        })
    }

    /// The node pages, storage pool pages included.
    pub(super) fn nodes(&self) -> impl Iterator<Item = &NodeDetailEntry> {
        self.cache.values().filter_map(|o| match o {
            Overview::Node(d) | Overview::Storage(d) => Some(d),
            _ => None,
        })
    }

    pub(super) fn servers(&self) -> impl Iterator<Item = &ServerHealthEntry> {
        self.cache.values().filter_map(|o| match o {
            Overview::Server(d) => Some(d),
            _ => None,
        })
    }

    /// Guest `vmid` of server `server`'s overview, if made.
    pub(super) fn guest(&self, server: &str, vmid: u32) -> Option<&DetailEntry> {
        match self.cache.get(&RowKey::Guest {
            server: server.to_owned(),
            vmid,
        }) {
            Some(Overview::Guest(d)) => Some(d),
            _ => None,
        }
    }

    /// Node `node` of server `server`'s overview, if made.
    #[cfg(test)]
    pub(super) fn node(&self, server: &str, node: &str) -> Option<&NodeDetailEntry> {
        match self.cache.get(&RowKey::Node {
            server: server.to_owned(),
            node: node.to_owned(),
        }) {
            Some(Overview::Node(d)) => Some(d),
            _ => None,
        }
    }

    /// Storage pool `storage` on node `node` of server `server`'s overview,
    /// if made.
    #[cfg(test)]
    pub(super) fn storage(
        &self,
        server: &str,
        node: &str,
        storage: &str,
    ) -> Option<&NodeDetailEntry> {
        match self.cache.get(&RowKey::Storage {
            server: server.to_owned(),
            node: node.to_owned(),
            storage: storage.to_owned(),
        }) {
            Some(Overview::Storage(d)) => Some(d),
            _ => None,
        }
    }

    /// Server `server`'s overview, if made.
    #[cfg(test)]
    pub(super) fn server(&self, server: &str) -> Option<&ServerHealthEntry> {
        match self.cache.get(&RowKey::Server(server.to_owned())) {
            Some(Overview::Server(d)) => Some(d),
            _ => None,
        }
    }
}

impl Workspace {
    /// Shows `key`'s overview in the centre, making it the first time
    /// (reused after). Only it polls. Focus stays where it is, unless it
    /// was in the centre: then it moves into the new overview. The
    /// selection is saved once it settles ([`SELECTION_SAVE_DELAY`]). A row
    /// of a server that isn't configured shows nothing.
    pub(super) fn select(
        &mut self,
        key: Option<RowKey>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let centre_focused = self.centre_focus.contains_focused(window, cx);
        self.show_row(key, centre_focused, window, cx);
    }

    /// [`Self::select`], told whether the centre held focus (asked before
    /// an overview holding it was dropped).
    fn show_row(
        &mut self,
        key: Option<RowKey>,
        centre_focused: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = key.filter(|k| self.servers.read(cx).state(k.server()).is_some());
        if let Some(key) = &key
            && !self.overviews.cache.contains_key(key)
        {
            let overview = match key {
                RowKey::Guest { server, vmid } => {
                    Overview::Guest(self.new_guest_overview(server.clone(), *vmid, window, cx))
                }
                RowKey::Node { server, node } => {
                    Overview::Node(self.new_node_overview(server.clone(), node.clone(), window, cx))
                }
                RowKey::Server(server) => {
                    Overview::Server(self.new_server_overview(server.clone(), window, cx))
                }
                RowKey::Storage {
                    server,
                    node,
                    storage,
                } => Overview::Storage(self.new_storage_overview(
                    server.clone(),
                    node.clone(),
                    storage.clone(),
                    window,
                    cx,
                )),
                _ => Overview::Placeholder(key.clone()),
            };
            self.overviews.cache.insert(key.clone(), overview);
        }
        // Unchanged, and still cached: nothing to redo.
        let cached = key
            .as_ref()
            .is_none_or(|k| self.overviews.cache.contains_key(k));
        if self.overviews.shown() == key.as_ref() && cached {
            return;
        }
        self.overviews.set_shown(key);
        self.sync_overview_visibility(cx);
        self.save_selection_later(cx);
        self.update_title(window, cx);
        if centre_focused {
            self.zone = Zone::Centre;
            self.focus_active(true, window, cx);
        } else if self.zone == Zone::Centre {
            // Applied without moving focus (it stays in Resources): a later
            // move leaves focus be until the target changes again.
            self.last_target = Some(self.centre_target(cx));
        }
        cx.notify();
    }

    /// Saves the layout (with the selection) once the selection has stayed
    /// put for [`SELECTION_SAVE_DELAY`]; each change restarts the wait.
    fn save_selection_later(&mut self, cx: &mut Context<Self>) {
        self._selection_save = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SELECTION_SAVE_DELAY).await;
            let _ = this.update(cx, |ws, cx| {
                ws._selection_save = None;
                ws.save_layout(cx);
            });
        }));
    }

    /// Selects `key` in the sidebar (opening its ancestors) and shows its
    /// overview: a who list's guest, Open details, a restored selection.
    /// Whether the row exists.
    pub(super) fn select_row(
        &mut self,
        key: &RowKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let found = self.sidebar.update(cx, |s, cx| s.select_key(key, cx));
        if found {
            self.pending_selection = None;
            self.select(Some(key.clone()), window, cx);
        }
        found
    }

    /// A guest clicked in a who list: its row, or, while the tree doesn't
    /// have it yet, its overview at once and the row once it is there.
    pub(super) fn select_who_guest(
        &mut self,
        key: RowKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.select_row(&key, window, cx) {
            self.pending_selection = Some(key.clone());
            self.select(Some(key), window, cx);
        }
    }

    /// A row clicked on a server's health page: its row, if it exists;
    /// otherwise nothing (no pending selection, unlike
    /// [`Self::select_who_guest`]).
    pub(super) fn select_existing(
        &mut self,
        key: RowKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_row(&key, window, cx);
    }

    /// ⌘I and Open details: selects `key` and focuses its overview.
    pub(super) fn show_overview(
        &mut self,
        key: &RowKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.modal_open() || !self.select_row(key, window, cx) {
            return;
        }
        self.zone = Zone::Centre;
        self.focus_active(true, window, cx);
        self.update_title(window, cx);
    }

    /// Shows the shown overview's data (polling) and hides every other
    /// one's; none while the window is hidden or the centre isn't drawn
    /// (the bottom dock maximized, no server).
    pub(super) fn sync_overview_visibility(&mut self, cx: &mut Context<Self>) {
        let shown = self.overviews.shown().cloned();
        // Maximized, the bottom dock is drawn in the centre's place.
        let drawn = self.window_visible && !self.maximized() && self.has_servers;
        for (key, overview) in &self.overviews.cache {
            let visible = drawn && shown.as_ref() == Some(key);
            overview.set_visible(visible, cx);
        }
    }

    /// The saved selection once its row exists (until then the first
    /// server stands in), once. Forgotten if its server is gone, or its
    /// server's resources came without it.
    pub(super) fn apply_pending_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.pending_selection.clone() else {
            return;
        };
        let loaded = match self.servers.read(cx).state(key.server()) {
            None => {
                self.pending_selection = None;
                return;
            }
            Some(state) => state.resources_seq() > 0,
        };
        if !self.select_row(&key, window, cx) && loaded {
            self.pending_selection = None;
        }
    }

    /// With nothing shown (or a row of a server gone), the first server's
    /// row; with no server, nothing.
    pub(super) fn ensure_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let servers = self.servers.read(cx);
        if self
            .pending_selection
            .as_ref()
            .is_some_and(|k| servers.state(k.server()).is_none())
        {
            self.pending_selection = None;
        }
        let ok = self
            .overviews
            .shown()
            .is_some_and(|k| servers.state(k.server()).is_some());
        if ok {
            return;
        }
        let first = servers.iter().next().map(|s| s.config.id.clone());
        match first {
            Some(id) => {
                let key = RowKey::Server(id);
                self.sidebar.update(cx, |s, cx| s.select_key(&key, cx));
                self.select(Some(key), window, cx);
            }
            None => self.select(None, window, cx),
        }
    }

    /// Server `server` was removed: its overviews go, hidden first so none
    /// polls on. The row shown, if its, gives way to `next` (else the first
    /// server, else none), with the same title and focus steps as any
    /// selection: focus held in the centre moves to the new overview. A
    /// pending selection of its is forgotten. Nothing if it is still
    /// configured (a reset keeps its overviews: their data refetches, and
    /// unsaved Config edits are rebased, not lost).
    pub(super) fn server_removed(
        &mut self,
        server: &str,
        next: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.servers.read(cx).state(server).is_some() {
            return;
        }
        if self
            .pending_selection
            .as_ref()
            .is_some_and(|k| k.server() == server)
        {
            self.pending_selection = None;
        }
        // Asked while the overview holding it is still there.
        let centre_focused = self.centre_focus.contains_focused(window, cx);
        if self.overviews.shown().is_some_and(|k| k.server() == server) {
            let next = next
                .filter(|id| self.servers.read(cx).state(id).is_some())
                .or_else(|| {
                    self.servers
                        .read(cx)
                        .iter()
                        .next()
                        .map(|s| s.config.id.clone())
                })
                .map(RowKey::Server);
            if let Some(key) = &next {
                self.sidebar.update(cx, |s, cx| s.select_key(key, cx));
            }
            self.show_row(next, centre_focused, window, cx);
        }
        let gone: Vec<RowKey> = self
            .overviews
            .cache
            .keys()
            .filter(|k| k.server() == server)
            .cloned()
            .collect();
        for key in gone {
            if let Some(overview) = self.overviews.cache.remove(&key) {
                overview.set_visible(false, cx);
            }
        }
    }

    /// The row's name as the tree shows it, else what is known of it.
    pub(super) fn overview_label(&self, key: &RowKey, cx: &App) -> String {
        let servers = self.servers.read(cx);
        match key {
            RowKey::Guest { server, vmid } => detail_label(servers, server, *vmid),
            RowKey::Node { node, .. } => node.clone(),
            _ => find_row_in(servers, key)
                .map(|(label, _)| label)
                .unwrap_or_else(|| match key {
                    RowKey::Storage { storage, .. } => storage.clone(),
                    _ => key.server().to_owned(),
                }),
        }
    }

    /// The placeholder's two lines: the row's name and
    /// [`PLACEHOLDER_TEXT`].
    pub(super) fn placeholder_text(&self, key: &RowKey, cx: &App) -> (String, &'static str) {
        (self.overview_label(key, cx), PLACEHOLDER_TEXT)
    }

    /// The window's title: the tab or overview of the place focus goes
    /// to, else the other's, else the app's name.
    pub(super) fn title(&self, cx: &App) -> String {
        let terminal = || self.active_key().map(|key| self.label(&key, cx));
        let overview = || {
            self.overviews
                .shown()
                .map(|key| self.overview_label(key, cx))
        };
        let title = match self.zone {
            Zone::Terminal => terminal().or_else(overview),
            Zone::Centre => overview().or_else(terminal),
        };
        title.unwrap_or_else(|| APP_TITLE.to_owned())
    }

    pub(super) fn update_title(&self, window: &mut Window, cx: &App) {
        window.set_window_title(&self.title(cx));
    }

    /// The centre's focus target: the shown overview's own focus, else the
    /// centre itself (a placeholder, the no-server page).
    pub(super) fn centre_target(&self, cx: &App) -> FocusHandle {
        self.overviews
            .shown()
            .and_then(|key| self.overviews.cache.get(key))
            .and_then(|o| o.focus_handle(cx))
            .unwrap_or_else(|| self.centre_focus.clone())
    }

    /// The centre: the shown overview (cached like a pane: redrawn when its
    /// view notifies), a placeholder, or with no server the Add server…
    /// page; with the window's notice.
    pub(super) fn centre(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let body = if !self.has_servers {
            self.no_server_page(cx)
        } else {
            match self
                .overviews
                .shown()
                .and_then(|key| self.overviews.cache.get(key))
            {
                Some(Overview::Guest(d)) => d
                    .view
                    .clone()
                    .cached(StyleRefinement::default().size_full())
                    .into_any_element(),
                Some(Overview::Node(d) | Overview::Storage(d)) => d
                    .view
                    .clone()
                    .cached(StyleRefinement::default().size_full())
                    .into_any_element(),
                Some(Overview::Server(d)) => d
                    .view
                    .clone()
                    .cached(StyleRefinement::default().size_full())
                    .into_any_element(),
                Some(Overview::Placeholder(key)) => self.placeholder_page(key, cx),
                None => div().size_full().into_any_element(),
            }
        };
        div()
            .id("centre")
            .key_context(CENTRE_CONTEXT)
            .track_focus(&self.centre_focus)
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(body),
            )
            .children(self.window_notice())
            .into_any_element()
    }

    /// A storage row's page until its M7 page: its name, and a line saying
    /// the overview comes later.
    fn placeholder_page(&self, key: &RowKey, cx: &App) -> gpui::AnyElement {
        let (name, line) = self.placeholder_text(key, cx);
        div()
            .debug_selector(|| "overview-placeholder".into())
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(6.))
            .child(
                div()
                    .text_size(px(18.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(self.theme.foreground)
                    .child(name),
            )
            .child(div().text_color(self.theme.ansi[8]).child(line))
            .into_any_element()
    }

    /// No server configured, a session open: a line and Add server…,
    /// which opens the add-server overlay.
    fn no_server_page(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(12.))
            .child(div().text_color(self.theme.ansi[8]).child(NO_SERVER_TEXT))
            .child(
                div()
                    .id("no-server-add")
                    .debug_selector(|| "no-server-add".into())
                    .px(px(14.))
                    .py(px(6.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(self.theme.selection)
                    .bg(self.theme.selection.opacity(0.4))
                    .hover(|s| s.bg(self.theme.selection))
                    .cursor_pointer()
                    .child("Add server…")
                    .on_click(cx.listener(|ws, _, window, cx| {
                        if !ws.modal_open() {
                            ws.open_add_server(window, cx);
                        }
                    })),
            )
            .into_any_element()
    }
}
