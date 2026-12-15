//! [`ControlClient`]: the tmux control-mode state machine. Bytes from tmux go
//! in through [`ControlClient::feed`]; window/pane state, per-pane output and
//! command lines to write back come out. No I/O and no terminal model here:
//! pane content leaves as bytes for the app's own model.

use std::collections::{HashMap, HashSet, VecDeque};

use crate::command::{capture_pane, list_panes, list_windows, pane_modes, set_window_size_latest};
use crate::layout::{LayoutNode, parse_layout};
use crate::protocol::{Line, LineSplitter, Notification, PaneId, WindowId, parse_line_in};
use crate::seed::{PaneModes, SEED_CAPTURES, seed_bytes};

/// One tmux window of the session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Window {
    pub id: WindowId,
    pub index: u32,
    pub name: String,
    pub layout: LayoutNode,
    /// tmux's active pane, as of the last `list_panes` that named one.
    pub active_pane: Option<PaneId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientEvent {
    /// Initial state is known: [`ControlClient::windows`] is complete and
    /// every pane's seed `PaneOutput` follows in the same batch. Structural
    /// events (windows, layouts, pane closes) are only emitted after this.
    Attached,
    WindowAdded(WindowId),
    WindowClosed(WindowId),
    WindowRenamed(WindowId),
    LayoutChanged(WindowId),
    /// Bytes to feed into the pane's terminal model. A pane's first
    /// `PaneOutput` is its seed: screen, scrollback and modes.
    PaneOutput {
        pane: PaneId,
        data: Vec<u8>,
    },
    PaneClosed(PaneId),
    /// Reply to a command sent with `send_with_reply`.
    Reply {
        token: u64,
        ok: bool,
        lines: Vec<String>,
    },
    Exit(Option<String>),
}

/// What the reply to one sent command line is for.
#[derive(Debug)]
enum Expect {
    Ignore,
    Reply(u64),
    ListWindows,
    ListPanes,
    Modes { pane: PaneId },
    Capture { pane: PaneId, alternate: bool },
}

impl Expect {
    /// The pane whose seed batch this reply belongs to.
    fn seed_pane(&self) -> Option<PaneId> {
        match self {
            Expect::Modes { pane } | Expect::Capture { pane, .. } => Some(*pane),
            _ => None,
        }
    }
}

/// A pane whose seed is being collected.
#[derive(Debug)]
struct Seed {
    /// From the batch's modes reply; `None` if it failed.
    modes: Option<PaneModes>,
    /// Replies of the seed batch still to come.
    outstanding: usize,
    /// A `%begin` of the batch has arrived: output from here on is not in
    /// what has been captured so far, and is held for after the seed.
    started: bool,
    /// The `-a` capture.
    saved: Vec<Vec<u8>>,
    /// The plain capture.
    active: Vec<Vec<u8>>,
    held: Vec<u8>,
}

#[derive(Debug)]
struct Block {
    number: u64,
    /// Answers a command we sent (`%begin` flags bit 0); tmux's own block for
    /// the attaching `new-session` has flags 0 and matches nothing.
    ours: bool,
    lines: Vec<Vec<u8>>,
}

#[derive(Debug, Default)]
pub struct ControlClient {
    splitter: LineSplitter,
    block: Option<Block>,
    expect: VecDeque<Expect>,
    next_token: u64,
    /// Ordered by index.
    windows: Vec<Window>,
    /// Seeded panes: their output passes straight through.
    live: HashSet<PaneId>,
    /// Panes being seeded, or seeded and waiting for `Attached`.
    seeds: HashMap<PaneId, Seed>,
    /// Panes seen in a layout with a `list_panes` in flight for them.
    awaiting: HashSet<PaneId>,
    list_panes_in_flight: usize,
    windows_listed: bool,
    panes_listed: bool,
    attached: bool,
}

/// Output of one `feed` step.
#[derive(Default)]
struct Out {
    events: Vec<ClientEvent>,
    commands: Vec<u8>,
}

impl ControlClient {
    pub fn new() -> Self {
        Self::default()
    }

    /// Commands to write on attach: set_window_size_latest, list_windows,
    /// list_panes.
    pub fn start(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        self.command(&set_window_size_latest(), Expect::Ignore, &mut out);
        self.command(&list_windows(), Expect::ListWindows, &mut out);
        self.request_panes(&mut out);
        out
    }

    pub fn feed(&mut self, bytes: &[u8]) -> (Vec<ClientEvent>, Vec<u8>) {
        let mut out = Out::default();
        for line in self.splitter.push(bytes) {
            self.line(&line, &mut out);
        }
        (out.events, out.commands)
    }

    /// Commands to read the window and pane lists again; windows gone from
    /// the new list come back as `ClientEvent::WindowClosed`. For when tmux
    /// may not have announced a change, such as a window killed by command.
    pub fn refresh(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        self.command(&list_windows(), Expect::ListWindows, &mut out);
        self.request_panes(&mut out);
        out
    }

    /// One command line (without newline); its reply is discarded.
    ///
    /// `command` must be a single tmux command: no newline and no unquoted
    /// `;`. Each `;`-separated command gets its own reply block, which would
    /// put reply matching out of step.
    pub fn send(&mut self, command: &str) -> Vec<u8> {
        let mut out = Vec::new();
        self.command(command, Expect::Ignore, &mut out);
        out
    }

    /// One command line (without newline); its reply comes back as
    /// `ClientEvent::Reply` with the returned token. Same single-command rule
    /// as [`ControlClient::send`].
    pub fn send_with_reply(&mut self, command: &str) -> (u64, Vec<u8>) {
        self.next_token += 1;
        let token = self.next_token;
        let mut out = Vec::new();
        self.command(command, Expect::Reply(token), &mut out);
        (token, out)
    }

    /// Ordered by index.
    pub fn windows(&self) -> &[Window] {
        &self.windows
    }

    pub fn window_of(&self, pane: PaneId) -> Option<WindowId> {
        self.windows
            .iter()
            .find(|w| w.layout.panes().iter().any(|(p, _)| *p == pane))
            .map(|w| w.id)
    }

    fn command(&mut self, command: &str, expect: Expect, out: &mut Vec<u8>) {
        debug_assert!(!command.contains('\n'), "one command per line");
        self.expect.push_back(expect);
        out.extend_from_slice(command.as_bytes());
        out.push(b'\n');
    }

    fn request_panes(&mut self, out: &mut Vec<u8>) {
        self.list_panes_in_flight += 1;
        self.command(&list_panes(), Expect::ListPanes, out);
    }

    fn line(&mut self, line: &[u8], out: &mut Out) {
        let open = self.block.as_ref().map(|b| Some(b.number));
        match parse_line_in(line, open) {
            Line::Begin { number, flags, .. } => {
                let ours = flags & 1 != 0 && !self.expect.is_empty();
                if ours
                    && let Some(pane) = self.expect.front().and_then(Expect::seed_pane)
                    && let Some(seed) = self.seeds.get_mut(&pane)
                {
                    // Everything before this point is in this reply or in
                    // the batch's later captures.
                    seed.started = true;
                    seed.held.clear();
                }
                self.block = Some(Block {
                    number,
                    ours,
                    lines: Vec::new(),
                });
            }
            Line::End { .. } => self.close_block(true, out),
            Line::Error { .. } => self.close_block(false, out),
            Line::Body(_) => {
                if let Some(block) = &mut self.block {
                    block.lines.push(line.to_vec());
                }
            }
            Line::Notification(n) => self.notification(n, out),
        }
    }

    fn close_block(&mut self, ok: bool, out: &mut Out) {
        if let Some(block) = self.block.take()
            && block.ours
            && let Some(expect) = self.expect.pop_front()
        {
            self.reply(expect, ok, block.lines, out);
        }
    }

    fn reply(&mut self, expect: Expect, ok: bool, lines: Vec<Vec<u8>>, out: &mut Out) {
        match expect {
            Expect::Ignore => {}
            Expect::Reply(token) => out.events.push(ClientEvent::Reply {
                token,
                ok,
                lines: lines
                    .iter()
                    .map(|l| String::from_utf8_lossy(l).into_owned())
                    .collect(),
            }),
            Expect::ListWindows => {
                if ok {
                    self.apply_windows(&lines, out);
                }
                self.windows_listed = true;
            }
            Expect::ListPanes => {
                self.list_panes_in_flight = self.list_panes_in_flight.saturating_sub(1);
                if ok {
                    self.apply_panes(&lines, out);
                }
                if self.list_panes_in_flight == 0 {
                    self.awaiting.clear();
                }
                self.panes_listed = true;
            }
            Expect::Modes { pane } => {
                if let Some(seed) = self.seeds.get_mut(&pane) {
                    if ok {
                        seed.modes = lines
                            .first()
                            .and_then(|l| PaneModes::parse(&String::from_utf8_lossy(l)));
                    }
                    seed.outstanding = seed.outstanding.saturating_sub(1);
                }
            }
            Expect::Capture { pane, alternate } => {
                if let Some(seed) = self.seeds.get_mut(&pane) {
                    if ok {
                        if alternate {
                            seed.saved = lines;
                        } else {
                            seed.active = lines;
                        }
                    }
                    seed.outstanding = seed.outstanding.saturating_sub(1);
                }
            }
        }
        self.finish_seeds(out);
    }

    fn notification(&mut self, n: Notification, out: &mut Out) {
        match n {
            Notification::Output { pane, data } => {
                if let Some(seed) = self.seeds.get_mut(&pane) {
                    // Before the first capture's %begin the bytes are already
                    // in the capture; drop them.
                    if seed.started {
                        seed.held.extend_from_slice(&data);
                    }
                } else if self.live.contains(&pane) {
                    out.events.push(ClientEvent::PaneOutput { pane, data });
                }
                // Unknown panes: not yet listed, so their first capture will
                // hold these bytes.
            }
            Notification::WindowAdd(_) => {
                self.command(&list_windows(), Expect::ListWindows, &mut out.commands);
                self.request_panes(&mut out.commands);
            }
            // Some tmux versions announce a window killed in this session
            // as unlinked; any window in the list is this session's.
            Notification::WindowClose(id) | Notification::UnlinkedWindowClose(id) => {
                let before = self.windows.len();
                self.windows.retain(|w| w.id != id);
                if self.windows.len() != before {
                    self.prune_panes(out);
                    if self.attached {
                        out.events.push(ClientEvent::WindowClosed(id));
                    }
                    self.finish_seeds(out);
                }
            }
            Notification::WindowRenamed { window, name } => {
                if let Some(w) = self.windows.iter_mut().find(|w| w.id == window) {
                    w.name = name;
                    if self.attached {
                        out.events.push(ClientEvent::WindowRenamed(window));
                    }
                }
            }
            Notification::LayoutChange { window, layout, .. } => {
                let Ok(layout) = parse_layout(&layout) else {
                    return;
                };
                let Some(w) = self.windows.iter_mut().find(|w| w.id == window) else {
                    // A new window: its list_windows reply brings the layout.
                    return;
                };
                w.layout = layout;
                if self.attached {
                    out.events.push(ClientEvent::LayoutChanged(window));
                }
                self.prune_panes(out);
                self.request_unseen(out);
                self.finish_seeds(out);
            }
            Notification::Exit(reason) => out.events.push(ClientEvent::Exit(reason)),
            // Other sessions' windows, focus and session changes, pane modes
            // and unknown lines need nothing here.
            _ => {}
        }
    }

    fn layout_panes(&self) -> HashSet<PaneId> {
        self.windows
            .iter()
            .flat_map(|w| w.layout.panes())
            .map(|(p, _)| p)
            .collect()
    }

    fn pane_rows(&self, pane: PaneId) -> Option<u16> {
        self.windows
            .iter()
            .flat_map(|w| w.layout.panes())
            .find(|(p, _)| *p == pane)
            .map(|(_, r)| r.height)
    }

    /// Forgets panes that are in no window's layout, reporting the ones the
    /// app knows about.
    fn prune_panes(&mut self, out: &mut Out) {
        let present = self.layout_panes();
        let mut gone: Vec<PaneId> = self
            .live
            .iter()
            .chain(self.seeds.keys())
            .filter(|p| !present.contains(p))
            .copied()
            .collect();
        gone.sort();
        for pane in gone {
            self.live.remove(&pane);
            self.seeds.remove(&pane);
            if self.attached {
                out.events.push(ClientEvent::PaneClosed(pane));
            }
        }
    }

    /// Sends `list_panes` when a layout names a pane we have not listed yet.
    fn request_unseen(&mut self, out: &mut Out) {
        let unseen: Vec<PaneId> = self
            .layout_panes()
            .into_iter()
            .filter(|p| {
                !self.live.contains(p) && !self.seeds.contains_key(p) && !self.awaiting.contains(p)
            })
            .collect();
        if !unseen.is_empty() {
            self.awaiting.extend(unseen);
            self.request_panes(&mut out.commands);
        }
    }

    /// Applies a `list_windows` reply: `window_id window_index window_layout
    /// window_active window_name`.
    fn apply_windows(&mut self, lines: &[Vec<u8>], out: &mut Out) {
        let mut windows = Vec::new();
        for line in lines {
            let line = String::from_utf8_lossy(line);
            let mut it = line.splitn(5, ' ');
            let (Some(id), Some(index), Some(layout), Some(_active)) =
                (it.next(), it.next(), it.next(), it.next())
            else {
                continue;
            };
            let (Some(id), Ok(index)) = (
                id.strip_prefix('@').and_then(|n| n.parse().ok()),
                index.parse(),
            ) else {
                continue;
            };
            let id = WindowId(id);
            match parse_layout(layout) {
                Ok(layout) => windows.push(Window {
                    id,
                    index,
                    name: it.next().unwrap_or("").to_string(),
                    layout,
                    // Only `list_panes` says; keep what it last said.
                    active_pane: self
                        .windows
                        .iter()
                        .find(|w| w.id == id)
                        .and_then(|w| w.active_pane),
                }),
                // Keep what we had rather than treat the window as closed.
                Err(_) => windows.extend(self.windows.iter().find(|w| w.id == id).cloned()),
            }
        }
        windows.sort_by_key(|w| w.index);
        if self.attached {
            for w in &windows {
                match self.windows.iter().find(|o| o.id == w.id) {
                    None => out.events.push(ClientEvent::WindowAdded(w.id)),
                    Some(old) => {
                        if old.name != w.name {
                            out.events.push(ClientEvent::WindowRenamed(w.id));
                        }
                        if old.layout != w.layout {
                            out.events.push(ClientEvent::LayoutChanged(w.id));
                        }
                    }
                }
            }
        }
        let closed: Vec<WindowId> = self
            .windows
            .iter()
            .filter(|o| !windows.iter().any(|w| w.id == o.id))
            .map(|o| o.id)
            .collect();
        self.windows = windows;
        // Every list_windows is followed by a list_panes, which seeds the
        // new panes; only closures are handled here.
        self.prune_panes(out);
        if self.attached {
            out.events
                .extend(closed.into_iter().map(ClientEvent::WindowClosed));
        }
    }

    /// Applies a `list_panes` reply (`pane_id window_id pane_active`): each
    /// window's active pane, and seeding for panes not yet known.
    fn apply_panes(&mut self, lines: &[Vec<u8>], out: &mut Out) {
        for line in lines {
            let line = String::from_utf8_lossy(line);
            let mut fields = line.split(' ');
            let (Some(pane), Some(window)) = (fields.next(), fields.next()) else {
                continue;
            };
            let active = fields.next() == Some("1");
            let (Some(pane), Some(window)) = (
                pane.strip_prefix('%').and_then(|n| n.parse().ok()),
                window.strip_prefix('@').and_then(|n| n.parse().ok()),
            ) else {
                continue;
            };
            let (pane, window) = (PaneId(pane), WindowId(window));
            self.awaiting.remove(&pane);
            if active && let Some(w) = self.windows.iter_mut().find(|w| w.id == window) {
                w.active_pane = Some(pane);
            }
            // Only panes in their window's current layout: a pane of a window
            // we have not listed yet is seeded by the list_panes that follows
            // that window's list_windows.
            if self.window_of(pane) != Some(window)
                || self.live.contains(&pane)
                || self.seeds.contains_key(&pane)
            {
                continue;
            }
            // The seed batch: modes, then the captures, in one write. This
            // relies on tmux running one write's commands without reading
            // pane output in between, so the modes match the captures
            // (Task 5 checks this on real tmux).
            self.command(&pane_modes(pane), Expect::Modes { pane }, &mut out.commands);
            for alternate in SEED_CAPTURES {
                self.command(
                    &capture_pane(pane, alternate),
                    Expect::Capture { pane, alternate },
                    &mut out.commands,
                );
            }
            self.seeds.insert(
                pane,
                Seed {
                    modes: None,
                    outstanding: 1 + SEED_CAPTURES.len(),
                    started: false,
                    saved: Vec::new(),
                    active: Vec::new(),
                    held: Vec::new(),
                },
            );
        }
    }

    /// Emits complete seeds; before attach, waits until the whole initial
    /// state is in and then emits `Attached` followed by every seed.
    fn finish_seeds(&mut self, out: &mut Out) {
        if !self.attached {
            if !(self.windows_listed
                && self.panes_listed
                && self.seeds.values().all(|s| s.outstanding == 0))
            {
                return;
            }
            self.attached = true;
            out.events.push(ClientEvent::Attached);
        }
        let mut ready: Vec<PaneId> = self
            .seeds
            .iter()
            .filter(|(_, s)| s.outstanding == 0)
            .map(|(p, _)| *p)
            .collect();
        ready.sort();
        for pane in ready {
            let Some(seed) = self.seeds.remove(&pane) else {
                continue;
            };
            let rows = self.pane_rows(pane).unwrap_or(0);
            let modes = seed.modes.unwrap_or(PaneModes {
                scroll_region: (0, rows.saturating_sub(1)),
                ..PaneModes::default()
            });
            let modes = PaneModes { rows, ..modes };
            let data = seed_bytes(&modes, &seed.saved, &seed.active, &seed.held);
            self.live.insert(pane);
            out.events.push(ClientEvent::PaneOutput { pane, data });
        }
    }
}
