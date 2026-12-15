//! `NodeSession`: one SSH node. It probes tmux, attaches to the node's `xorp`
//! session in control mode over a channel without a PTY, drives the
//! [`ControlClient`] and owns a [`TerminalPane`] per tmux pane. Without a
//! usable tmux it falls back to M1's [`PlainShell`] with a one-line hint.
//!
//! Every command line, keystrokes from panes included, goes through the
//! client's `send`/`send_with_reply`, so replies match commands in order.
//! Panes queue their lines on an unbounded [`TmuxSink`]; this entity drains
//! it onto the channel.
//!
//! Pane grid sizes come only from the tmux layout (`set_grid_size`). The
//! client size (`refresh-client -C`) is sent only by [`NodeSession::
//! set_client_size`] (and once at attach), never in answer to a layout
//! change: another client resizing the window must not start a ping-pong.
//!
//! Losing the channel without `%exit` leaves the panes on screen, detached
//! and dimmed, under `Disconnected`; [`NodeSession::reconnect`] re-attaches
//! with a fresh client and keeps every pane and window whose id survived.
//! Dropping the session only closes the channel, which detaches: the tmux
//! session lives on.
//!
//! A node restored on launch ([`NodeSession::restore`]) starts without an
//! SSH connection or a resolved spec: its first open resolves the host as
//! the connect view does and connects itself. Every open without a live
//! connection resolves the host again (keeping the last good spec if that
//! fails). It never prompts for a host
//! key; an unknown or changed key leaves it `Disconnected` with
//! [`NodeSession::needs_trust`], and the connect view (which can prompt)
//! hands it a connection through [`NodeSession::adopt`].
//!
//! A node of the resource tree ([`NodeOrigin::Tree`]) can start
//! [`NodeSession::waiting`] for its SSH address, which its server's data
//! gives; [`NodeSession::set_address`] then opens it like a restored node
//! (and later points it at a new address, reconnecting).
//!
//! A guest's session ([`NodeOrigin::Guest`]) is labelled with the guest's
//! name and opens at a list of addresses ([`NodeSession::set_guest_hosts`]):
//! when one can't be reached (refused, timed out, unreachable:
//! [`falls_through`]) the next is tried, once each, with the failover text
//! as its status. An auth or host-key failure never moves on; a refused
//! login offers "Change user…" ([`NodeSession::change_user_offered`]).

use std::collections::{HashMap, HashSet};

use async_channel::Receiver;
use gpui::{AppContext, Context, Entity, EventEmitter, Task, Window};
use xorp_ssh::{HostSpec, PtyChannel, SshConnection};
use xorp_terminal::TermSize;
use xorp_tmux::{
    Axis, ClientEvent, ControlClient, PaneId, WindowId, kill_pane, kill_window, new_window,
    refresh_client_size, resize_pane, select_pane, split_window,
};

use crate::guest_addr::falls_through;
use crate::plain_shell::PlainShell;
use crate::session::{self, NodeOpen, SshEnv, error_message, node_failure, plain_hint};
use crate::terminal::pump::{Batch, run_pump, yield_to_ui};
use crate::terminal::{INITIAL_SIZE, PaneIo, TerminalPane, TmuxSink};
use crate::tree_shell::host_key;
use crate::tree_shell::{GuestHost, NodeOrigin, failover_text};

pub use crate::session::{TmuxSupport, parse_tmux_version};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NodeState {
    /// A tree node whose SSH address isn't known yet (its server is still
    /// connecting): nothing to connect to, so nothing to reconnect; ⌘W
    /// closes it. `reason` is its status text.
    Waiting {
        reason: String,
    },
    /// Connecting, probing or attaching; panes from before (if any) stay
    /// detached until the attach completes.
    Connecting,
    Attached,
    /// No usable tmux: [`NodeSession::plain_shell`] is the node's shell.
    Plain {
        hint: String,
    },
    Disconnected {
        reason: String,
    },
    /// tmux sent `%exit`, with its reason if it gave one: this attach is
    /// over. Reconnect attaches again (a new session if it is gone).
    Ended {
        reason: Option<String>,
    },
}

impl NodeState {
    /// Only a dead tmux attach reconnects: not while one is in progress or
    /// live, and a plain shell reconnects itself.
    pub fn can_reconnect(&self) -> bool {
        matches!(
            self,
            NodeState::Disconnected { .. } | NodeState::Ended { .. }
        )
    }

    /// What the status tab says once `%exit` came: another client's
    /// `detach-client` by name, any other reason as tmux gave it.
    pub fn ended_text(&self) -> Option<String> {
        let NodeState::Ended { reason } = self else {
            return None;
        };
        let reason = reason.as_deref().map(str::trim).filter(|r| !r.is_empty());
        Some(match reason {
            None => "Session ended".to_owned(),
            Some(r) if r.starts_with("detached") => "Detached by another client".to_owned(),
            Some(r) => format!("Session ended: {r}"),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NodeEvent {
    /// Windows were added, closed or renamed, or the list was replaced on
    /// attach. Window ids survive reattach.
    WindowsChanged,
    /// The window's layout changed; its panes already have their new sizes.
    WindowLayout(WindowId),
    /// The pane is gone; its entity has been dropped.
    PaneClosed(PaneId),
    StateChanged,
    /// A window opened by [`NodeSession::new_window`], emitted once it is in
    /// [`NodeSession::windows`] and its pane exists, for focus.
    NewWindow(WindowId, PaneId),
    /// A pane made by [`NodeSession::split`], emitted once it exists.
    NewPane(PaneId),
    /// A command the user gave (⌘T, ⌘D) failed: tmux's message.
    Notice(String),
}

/// Sends `refresh-client -C` only when the size changes. Driven only by the
/// workspace's size (and attach), never by layout events.
#[derive(Debug, Default)]
pub struct ClientSizer {
    sent: Option<TermSize>,
}

impl ClientSizer {
    pub fn update(&mut self, size: TermSize) -> Option<String> {
        if self.sent == Some(size) {
            return None;
        }
        self.sent = Some(size);
        Some(refresh_client_size(size.cols, size.rows))
    }
}

/// `(kept, added, removed)` going from `old` to `new`, each in its list's
/// order.
pub fn reconcile<T: Copy + PartialEq>(old: &[T], new: &[T]) -> (Vec<T>, Vec<T>, Vec<T>) {
    let kept = old.iter().filter(|o| new.contains(o)).copied().collect();
    let added = new.iter().filter(|n| !old.contains(n)).copied().collect();
    let removed = old.iter().filter(|o| !new.contains(o)).copied().collect();
    (kept, added, removed)
}

/// The `-P -F '#{window_id} #{pane_id}'` reply of `new_window`.
fn parse_new_window_reply(line: &str) -> Option<(WindowId, PaneId)> {
    let (window, pane) = line.trim().split_once(' ')?;
    Some((
        WindowId(window.strip_prefix('@')?.parse().ok()?),
        parse_pane_id(pane)?,
    ))
}

/// What to tell the user about a reply: tmux's first non-blank line when a
/// command they gave (one this attach is waiting on) failed, else nothing.
fn reply_notice(pending: Option<Pending>, ok: bool, lines: &[String]) -> Option<String> {
    if ok || pending.is_none() {
        return None;
    }
    let first = lines.iter().map(|l| l.trim()).find(|l| !l.is_empty());
    Some(first.unwrap_or("tmux command failed").to_owned())
}

fn parse_pane_id(s: &str) -> Option<PaneId> {
    Some(PaneId(s.trim().strip_prefix('%')?.parse().ok()?))
}

/// The spec to open with: the cached one while `live` (a live connection
/// was made with it), else freshly resolved, falling back to the cached one
/// when resolving fails.
fn spec_for_open<E>(
    live: bool,
    cached: Option<&HostSpec>,
    resolve: impl FnOnce() -> Result<HostSpec, E>,
) -> Result<HostSpec, E> {
    match cached {
        Some(spec) if live => Ok(spec.clone()),
        Some(spec) => Ok(resolve().unwrap_or_else(|_| spec.clone())),
        None => resolve(),
    }
}

/// tmux takes one command per line: user text must not break it. Every
/// control character (newline, NUL, tab, escape...) becomes a space.
fn one_line(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

fn grid_size(rect: xorp_tmux::Rect) -> TermSize {
    TermSize {
        cols: rect.width.max(1),
        rows: rect.height.max(1),
    }
}

/// A command whose reply we wait for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pending {
    NewWindow,
    Split,
    KillWindow,
}

/// What [`NodeSession`] does for a client event: [`Mirror`]'s output.
#[derive(Debug, PartialEq, Eq)]
enum Action {
    /// The attach completed.
    Attached,
    /// A new pane entity at `size`, on the current sink.
    Create {
        pane: PaneId,
        size: TermSize,
    },
    /// A pane kept across reattach: fresh model at `size`, back on the
    /// current sink, undimmed. Its seed follows.
    Reseed {
        pane: PaneId,
        size: TermSize,
    },
    Feed {
        pane: PaneId,
        data: Vec<u8>,
    },
    Resize {
        pane: PaneId,
        size: TermSize,
    },
    Remove(PaneId),
    Emit(NodeEvent),
    /// `%exit`, with tmux's reason.
    Ended(Option<String>),
    /// A command the user gave failed: tmux's message, shown briefly.
    Notice(String),
    /// Read tmux's window list again.
    Refresh,
}

/// The app's view of the node's windows and panes, kept from client events:
/// pure, so the event handling is testable without GPUI.
#[derive(Debug, Default)]
struct Mirror {
    /// The client's windows as of the last event; kept across a disconnect
    /// so tabs stay until the reattach replaces them.
    windows: Vec<xorp_tmux::Window>,
    /// Panes that have an entity.
    panes: HashSet<PaneId>,
    /// Replies we wait for, by the current client's token.
    pending: HashMap<u64, Pending>,
    /// New windows/panes from replies, announced once they exist.
    announce: Vec<NodeEvent>,
    /// The current attach saw `%exit`.
    exited: bool,
    /// The current attach saw `Attached`: the client's window list is
    /// complete from then on.
    attached: bool,
}

impl Mirror {
    fn expect(&mut self, token: u64, what: Pending) {
        self.pending.insert(token, what);
    }

    /// The client is gone: its tokens mean nothing to the next one.
    fn detach(&mut self) {
        self.pending.clear();
        self.announce.clear();
    }

    /// A fresh attach starts.
    fn begin(&mut self) {
        self.detach();
        self.exited = false;
        self.attached = false;
    }

    /// The control channel closed: `Disconnected`, unless `%exit` came first
    /// (then the node is already `Ended` and the close means nothing more).
    fn closed(&self, reason: String) -> Option<NodeState> {
        (!self.exited).then_some(NodeState::Disconnected { reason })
    }

    /// Applies one `feed`'s events. `client_windows` is the client's state
    /// after that feed; it is copied once per batch, not per event. Nothing
    /// after `%exit` is applied.
    fn apply_all(
        &mut self,
        events: Vec<ClientEvent>,
        client_windows: &[xorp_tmux::Window],
    ) -> Vec<Action> {
        if events.is_empty() {
            return Vec::new();
        }
        // The client's list is complete only once `Attached` came (a reply
        // can come before it); until then the previous attach's windows stay.
        self.attached |= events.contains(&ClientEvent::Attached);
        if self.attached {
            self.windows.clear();
            self.windows.extend_from_slice(client_windows);
        }
        let mut out = Vec::new();
        for event in events {
            if self.exited {
                break;
            }
            self.apply_one(event, &mut out);
        }
        out
    }

    #[cfg(test)]
    fn apply(&mut self, event: ClientEvent, client_windows: &[xorp_tmux::Window]) -> Vec<Action> {
        self.apply_all(vec![event], client_windows)
    }

    fn size_of(&self, pane: PaneId) -> Option<TermSize> {
        self.windows
            .iter()
            .flat_map(|w| w.layout.panes())
            .find(|(p, _)| *p == pane)
            .map(|(_, rect)| grid_size(rect))
    }

    fn layout_panes(&self) -> Vec<PaneId> {
        self.windows
            .iter()
            .flat_map(|w| w.layout.panes())
            .map(|(p, _)| p)
            .collect()
    }

    fn apply_one(&mut self, event: ClientEvent, out: &mut Vec<Action>) {
        match event {
            ClientEvent::Attached => {
                let mut old: Vec<PaneId> = self.panes.iter().copied().collect();
                old.sort();
                let (kept, _, removed) = reconcile(&old, &self.layout_panes());
                for pane in removed {
                    self.remove(pane, out);
                }
                for pane in kept {
                    let size = self.size_of(pane).unwrap_or(INITIAL_SIZE);
                    out.push(Action::Reseed { pane, size });
                }
                out.push(Action::Attached);
                out.push(Action::Emit(NodeEvent::WindowsChanged));
            }
            ClientEvent::WindowAdded(_) | ClientEvent::WindowRenamed(_) => {
                out.push(Action::Emit(NodeEvent::WindowsChanged));
            }
            ClientEvent::WindowClosed(_) => {
                // The client reports the window's panes first; this only
                // catches any it did not.
                let present = self.layout_panes();
                let mut gone: Vec<PaneId> = self
                    .panes
                    .iter()
                    .filter(|p| !present.contains(p))
                    .copied()
                    .collect();
                gone.sort();
                for pane in gone {
                    self.remove(pane, out);
                }
                out.push(Action::Emit(NodeEvent::WindowsChanged));
            }
            ClientEvent::LayoutChanged(window) => {
                let panes = self
                    .windows
                    .iter()
                    .find(|w| w.id == window)
                    .map(|w| w.layout.panes())
                    .unwrap_or_default();
                for (pane, rect) in panes {
                    if self.panes.contains(&pane) {
                        out.push(Action::Resize {
                            pane,
                            size: grid_size(rect),
                        });
                    }
                }
                out.push(Action::Emit(NodeEvent::WindowLayout(window)));
            }
            ClientEvent::PaneOutput { pane, data } => {
                if self.panes.insert(pane) {
                    let size = self.size_of(pane).unwrap_or(INITIAL_SIZE);
                    out.push(Action::Create { pane, size });
                }
                out.push(Action::Feed { pane, data });
            }
            ClientEvent::PaneClosed(pane) => {
                if self.panes.contains(&pane) {
                    self.remove(pane, out);
                }
            }
            ClientEvent::Reply { token, ok, lines } => {
                let first = lines.first().map(String::as_str).unwrap_or("");
                let pending = self.pending.remove(&token);
                out.extend(reply_notice(pending, ok, &lines).map(Action::Notice));
                // A killed window is dropped from the list even if tmux
                // doesn't announce it.
                if pending == Some(Pending::KillWindow) && ok {
                    out.push(Action::Refresh);
                }
                let announce = match (pending, ok) {
                    (Some(Pending::NewWindow), true) => parse_new_window_reply(first)
                        .map(|(window, pane)| NodeEvent::NewWindow(window, pane)),
                    (Some(Pending::Split), true) => parse_pane_id(first).map(NodeEvent::NewPane),
                    _ => None,
                };
                self.announce.extend(announce);
            }
            ClientEvent::Exit(reason) => {
                self.exited = true;
                self.announce.clear();
                out.push(Action::Ended(reason));
            }
        }
        self.flush_announcements(out);
    }

    fn remove(&mut self, pane: PaneId, out: &mut Vec<Action>) {
        self.panes.remove(&pane);
        self.announce.retain(
            |e| !matches!(e, NodeEvent::NewWindow(_, p) | NodeEvent::NewPane(p) if *p == pane),
        );
        out.push(Action::Remove(pane));
        out.push(Action::Emit(NodeEvent::PaneClosed(pane)));
    }

    /// Announces new windows and panes whose entity exists by now.
    fn flush_announcements(&mut self, out: &mut Vec<Action>) {
        let (ready, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut self.announce)
            .into_iter()
            .partition(|e| match e {
                NodeEvent::NewWindow(window, pane) => {
                    self.panes.contains(pane) && self.windows.iter().any(|w| w.id == *window)
                }
                NodeEvent::NewPane(pane) => self.panes.contains(pane),
                _ => true,
            });
        self.announce = waiting;
        out.extend(ready.into_iter().map(Action::Emit));
    }
}

/// Bytes for `lines`, after every line the panes have queued so far: a
/// direct command never overtakes keystrokes typed before it.
fn encode(client: &mut ControlClient, queued: &Receiver<String>, lines: &[String]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for line in std::iter::from_fn(|| queued.try_recv().ok()) {
        bytes.extend(client.send(&line));
    }
    for line in lines {
        bytes.extend(client.send(line));
    }
    bytes
}

/// [`encode`] for one command whose reply is wanted: its token and bytes.
fn encode_with_reply(
    client: &mut ControlClient,
    queued: &Receiver<String>,
    line: &str,
) -> (u64, Vec<u8>) {
    let mut bytes = encode(client, queued, &[]);
    let (token, command) = client.send_with_reply(line);
    bytes.extend(command);
    (token, bytes)
}

/// The live control channel of one attach.
struct Link {
    client: ControlClient,
    channel: PtyChannel,
    sink: TmuxSink,
    /// The sink's queue, also drained by `_commands`; every write drains it
    /// first so commands reach tmux in the order the user gave them.
    queued: Receiver<String>,
    _pump: Task<()>,
    _commands: Task<()>,
}

impl Link {
    /// Writes queued pane lines, then `lines`, through the client, so it
    /// expects their replies.
    fn send(&mut self, lines: &[String]) {
        let bytes = encode(&mut self.client, &self.queued, lines);
        if !bytes.is_empty() {
            self.channel.write(bytes);
        }
    }

    /// A line just taken off the queue, then the rest of the queue.
    fn forward(&mut self, first: String) {
        let mut bytes = self.client.send(&first);
        bytes.extend(encode(&mut self.client, &self.queued, &[]));
        self.channel.write(bytes);
    }

    fn send_with_reply(&mut self, line: &str) -> u64 {
        let (token, bytes) = encode_with_reply(&mut self.client, &self.queued, line);
        self.channel.write(bytes);
        token
    }
}

pub struct NodeSession {
    /// What this session is: an SSH host as typed, or a tree node.
    pub origin: NodeOrigin,
    /// The SSH host input: as the user typed it, or a tree node's derived
    /// address (empty while it waits for one).
    pub host: String,
    pub state: NodeState,
    /// `None` until a restored node first resolves its host.
    spec: Option<HostSpec>,
    /// `None` until a restored node first connects.
    connection: Option<SshConnection>,
    /// The last open failed on the host key: only the connect view may
    /// confirm it.
    needs_trust: bool,
    /// A guest's name, its label (see [`NodeSession::set_name`]).
    name: Option<String>,
    /// A guest's address being tried now, as the status names it.
    addr: String,
    /// A guest's addresses still to try should this one be unreachable.
    fallbacks: Vec<GuestHost>,
    /// What the status says while connecting instead of "Connecting to …":
    /// the failover text.
    note: Option<String>,
    /// The last open was refused at login.
    auth_failed: bool,
    mirror: Mirror,
    panes: HashMap<PaneId, Entity<TerminalPane>>,
    plain: Option<Entity<PlainShell>>,
    link: Option<Link>,
    /// The size the workspace wants the tmux client to be.
    client_size: TermSize,
    sizer: ClientSizer,
    _opening: Option<Task<()>>,
    /// Every size the workspace gave, for tests.
    #[cfg(test)]
    pub size_calls: Vec<TermSize>,
}

impl EventEmitter<NodeEvent> for NodeSession {}

impl NodeSession {
    /// Starts probing and attaching on `connection` (already authenticated).
    /// `window` is where the node's panes live.
    pub fn connect(
        host: String,
        spec: HostSpec,
        connection: SshConnection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut node = Self::new(NodeOrigin::Ssh { host }, Some(spec), Some(connection));
        node.open(window, cx);
        node
    }

    /// A node reopened on launch from its saved host input: resolves and
    /// connects on its own, in the background. See the module docs.
    pub fn restore(host: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut node = Self::new(NodeOrigin::Ssh { host }, None, None);
        node.open(window, cx);
        node
    }

    /// A tree node with no address yet: [`NodeState::Waiting`] with
    /// `reason` as its status, until [`NodeSession::set_address`].
    pub fn waiting(origin: NodeOrigin, reason: String) -> Self {
        let mut node = Self::new(origin, None, None);
        node.host = String::new();
        node.state = NodeState::Waiting { reason };
        node
    }

    /// A guest's session with no address to try yet: [`NodeState::Waiting`]
    /// with `reason`, labelled `name`, until
    /// [`NodeSession::set_guest_hosts`].
    pub fn guest_waiting(origin: NodeOrigin, name: String, reason: String) -> Self {
        let mut node = Self::waiting(origin, reason);
        node.name = Some(name);
        node
    }

    /// An SSH node attaching over `channel` (a fake one), for tests.
    #[cfg(test)]
    pub fn attach_for_test(
        host: String,
        channel: PtyChannel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut node = Self::new(NodeOrigin::Ssh { host }, None, None);
        node.attach(channel, window, cx);
        node
    }

    /// The tab label: a guest's name, a tree node's Proxmox name, else the
    /// host as typed.
    pub fn label(&self) -> String {
        match &self.name {
            Some(name) => name.clone(),
            None => self.origin.label().into_owned(),
        }
    }

    /// A guest's name changed (a rename): its new label.
    pub fn set_name(&mut self, name: String, cx: &mut Context<Self>) {
        if self.name.as_ref() != Some(&name) {
            self.name = Some(name);
            cx.notify();
        }
    }

    /// Its server was removed with a shell open: an SSH-only node at its
    /// current address from now on, labelled by it.
    pub fn become_ssh(&mut self, host: String) {
        self.origin = NodeOrigin::Ssh { host };
        self.name = None;
        self.fallbacks.clear();
    }

    /// A guest's session with nothing to connect to now (its addresses
    /// are unknown): [`NodeState::Waiting`] with `reason`. Not while it is
    /// connecting or has a shell.
    pub fn wait_for_address(&mut self, reason: String, cx: &mut Context<Self>) {
        if matches!(self.state, NodeState::Waiting { .. }) {
            self.set_waiting_reason(reason, cx);
        } else if self.state.can_reconnect() {
            self.fallbacks.clear();
            self.note = None;
            self.needs_trust = false;
            self.set_state(NodeState::Waiting { reason }, cx);
        }
    }

    /// The status text while connecting, if not the plain "Connecting to
    /// …": the failover text.
    pub fn note(&self) -> Option<&str> {
        self.note.as_deref()
    }

    /// The last open was refused at login: the status offers "Change
    /// user…".
    pub fn change_user_offered(&self) -> bool {
        self.auth_failed && self.state.can_reconnect()
    }

    /// Opens a guest's session at `hosts[0]`, moving on to the next one
    /// only while each can't be reached (see the module docs). As
    /// [`NodeSession::set_address`] otherwise: never prompts for a host key,
    /// and the same address only reconnects a dead attach. Nothing for an
    /// empty list.
    pub fn set_guest_hosts(
        &mut self,
        mut hosts: Vec<GuestHost>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if hosts.is_empty() {
            return;
        }
        let first = hosts.remove(0);
        self.fallbacks = hosts;
        self.addr = first.addr;
        self.note = None;
        self.auth_failed = false;
        self.set_address(first.host, window, cx);
    }

    /// A waiting guest session that can't get an address (its query was
    /// refused): it stops waiting, [`NodeState::Disconnected`] with
    /// `reason`. Reconnect waits and asks again. Nothing unless waiting.
    pub fn stop_waiting(&mut self, reason: String, cx: &mut Context<Self>) {
        if matches!(self.state, NodeState::Waiting { .. }) {
            self.set_state(NodeState::Disconnected { reason }, cx);
        }
    }

    /// A waiting node's new status text.
    pub fn set_waiting_reason(&mut self, reason: String, cx: &mut Context<Self>) {
        if matches!(&self.state, NodeState::Waiting { reason: r } if *r != reason) {
            self.set_state(NodeState::Waiting { reason }, cx);
        }
    }

    /// Connects to `host` (a tree node's address): a waiting node opens as
    /// a restored one does; one already at another address drops its link
    /// and opens anew there. The same address only reconnects a dead
    /// attach. Never prompts for a host key (see the module docs).
    pub fn set_address(&mut self, host: String, window: &mut Window, cx: &mut Context<Self>) {
        let waiting = matches!(self.state, NodeState::Waiting { .. });
        if !waiting && host_key(&host) == host_key(&self.host) {
            self.reconnect(window, cx);
            return;
        }
        self.host = host;
        self.spec = None;
        self.connection = None;
        self._opening = None;
        if self.link.is_some() {
            self.detach_panes(cx);
        }
        self.plain = None;
        self.open(window, cx);
    }

    fn new(origin: NodeOrigin, spec: Option<HostSpec>, connection: Option<SshConnection>) -> Self {
        let host = match &origin {
            NodeOrigin::Ssh { host } => host.clone(),
            NodeOrigin::Tree { .. } | NodeOrigin::Guest { .. } => String::new(),
        };
        Self {
            origin,
            host,
            state: NodeState::Connecting,
            spec,
            connection,
            needs_trust: false,
            name: None,
            addr: String::new(),
            fallbacks: Vec::new(),
            note: None,
            auth_failed: false,
            mirror: Mirror::default(),
            panes: HashMap::new(),
            plain: None,
            link: None,
            client_size: INITIAL_SIZE,
            sizer: ClientSizer::default(),
            _opening: None,
            #[cfg(test)]
            size_calls: Vec::new(),
        }
    }

    /// Ordered by index. Kept while disconnected; replaced on reattach.
    pub fn windows(&self) -> &[xorp_tmux::Window] {
        &self.mirror.windows
    }

    pub fn pane(&self, id: PaneId) -> Option<Entity<TerminalPane>> {
        self.panes.get(&id).cloned()
    }

    /// The node's SSH connection, for one-off commands (`exec`); `None`
    /// before a restored node first connects.
    pub fn connection(&self) -> Option<SshConnection> {
        self.connection.clone()
    }

    /// The last open stopped at an unknown or changed host key: reconnect
    /// through the connect view, which prompts (or refuses), then
    /// [`NodeSession::adopt`].
    pub fn needs_trust(&self) -> bool {
        self.needs_trust && self.state.can_reconnect()
    }

    /// A connection the connect view made for this host (after its host key
    /// prompt): open on it, as [`NodeSession::reconnect`] would.
    pub fn adopt(
        &mut self,
        spec: HostSpec,
        connection: SshConnection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.state.can_reconnect() {
            self.spec = Some(spec);
            self.connection = Some(connection);
            self.open(window, cx);
        }
    }

    pub fn plain_shell(&self) -> Option<Entity<PlainShell>> {
        self.plain.clone()
    }

    /// The size of the area the node's windows are shown in, in cells.
    /// Sends `refresh-client -C` only when it changed.
    pub fn set_client_size(&mut self, size: TermSize) {
        #[cfg(test)]
        self.size_calls.push(size);
        self.client_size = size;
        if let Some(link) = &mut self.link
            && let Some(line) = self.sizer.update(size)
        {
            link.send(&[line]);
        }
    }

    /// The size to attach at, sending nothing: for a node added while the
    /// workspace sizes no tmux client.
    pub fn seed_client_size(&mut self, size: TermSize) {
        self.client_size = size;
    }

    /// The size the next attach starts at, for tests.
    #[cfg(test)]
    pub fn client_size(&self) -> TermSize {
        self.client_size
    }

    /// A new window running `command` (the login shell if `None`).
    /// [`NodeEvent::NewWindow`] follows once it exists.
    pub fn new_window(&mut self, name: Option<&str>, command: Option<&str>) {
        let name = name.map(one_line);
        let command = command.map(one_line);
        self.send_with_reply(
            &new_window(name.as_deref(), command.as_deref()),
            Pending::NewWindow,
        );
    }

    /// Splits `pane` side by side (`horizontal`) or stacked.
    /// [`NodeEvent::NewPane`] follows once the new pane exists.
    pub fn split(&mut self, pane: PaneId, horizontal: bool) {
        self.send_with_reply(&split_window(pane, horizontal), Pending::Split);
    }

    pub fn kill_pane(&mut self, pane: PaneId) {
        if let Some(link) = &mut self.link {
            link.send(&[kill_pane(pane)]);
        }
    }

    /// Closes tmux window `window` and every pane in it.
    pub fn kill_window(&mut self, window: WindowId) {
        self.send_with_reply(&kill_window(window), Pending::KillWindow);
    }

    /// Makes `pane` tmux's active pane, following the app's focus.
    pub fn select_pane(&mut self, pane: PaneId) {
        if let Some(link) = &mut self.link {
            link.send(&[select_pane(pane)]);
        }
    }

    /// `vertical` as in `Divider::vertical`: a vertical divider sets the
    /// pane's width, a horizontal one its height, to `cells`.
    pub fn resize_pane(&mut self, pane: PaneId, vertical: bool, cells: u16) {
        let axis = if vertical { Axis::Width } else { Axis::Height };
        if let Some(link) = &mut self.link {
            link.send(&[resize_pane(pane, axis, cells)]);
        }
    }

    /// From `Disconnected` or `Ended`: connects if there is no live SSH
    /// connection, then probes and attaches again with a fresh client. A plain
    /// shell reconnects itself (⌘R on its banner).
    pub fn reconnect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.can_reconnect() {
            self.open(window, cx);
        }
    }

    fn send_with_reply(&mut self, line: &str, what: Pending) {
        if let Some(link) = &mut self.link {
            let token = link.send_with_reply(line);
            self.mirror.expect(token, what);
        }
    }

    fn set_state(&mut self, state: NodeState, cx: &mut Context<Self>) {
        self.state = state;
        cx.emit(NodeEvent::StateChanged);
        cx.notify();
    }

    /// Probe and open on the tokio runtime, then attach or fall back.
    fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.needs_trust = false;
        // Without a live connection the next open connects anew, so the
        // host is resolved again: a fixed ~/.ssh/config takes effect on
        // Reconnect. If it no longer resolves, the last good spec is used.
        let live = self.connection.as_ref().is_some_and(|c| !c.is_closed());
        let env = SshEnv::global(cx);
        let spec = match spec_for_open(live, self.spec.as_ref(), || env.resolve(&self.host)) {
            Ok(spec) => {
                self.spec = Some(spec.clone());
                spec
            }
            Err(e) => {
                let reason = error_message(&e, &self.host);
                self.set_state(NodeState::Disconnected { reason }, cx);
                return;
            }
        };
        self.set_state(NodeState::Connecting, cx);
        let opening =
            session::spawn_open_node(env, self.connection.clone(), spec.clone(), INITIAL_SIZE);
        self._opening = Some(cx.spawn_in(window, async move |this, cx| {
            let result = opening.await;
            let _ = this.update_in(cx, |node, window, cx| {
                node._opening = None;
                if let Err(e) = &result
                    && falls_through(e)
                    && !node.fallbacks.is_empty()
                {
                    node.fall_through(window, cx);
                    return;
                }
                node.note = None;
                node.fallbacks.clear();
                node.auth_failed = matches!(&result, Err(xorp_ssh::SshError::AuthFailed { .. }));
                match result {
                    Ok((connection, open)) => {
                        node.connection = Some(connection);
                        match open {
                            NodeOpen::Tmux(channel) => node.attach(channel, window, cx),
                            NodeOpen::Plain { channel, support } => {
                                node.open_plain(channel, spec, &support, window, cx)
                            }
                        }
                    }
                    Err(e) => {
                        let (reason, needs_trust) = node_failure(&e, &node.host);
                        node.needs_trust = needs_trust;
                        node.set_state(NodeState::Disconnected { reason }, cx);
                    }
                }
            });
        }));
    }

    /// The address being tried couldn't be reached: the next one, saying
    /// so.
    fn fall_through(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next = self.fallbacks.remove(0);
        self.note = Some(failover_text(&self.addr, &next.addr));
        self.addr = next.addr;
        self.host = next.host;
        self.spec = None;
        self.connection = None;
        self.open(window, cx);
    }

    fn open_plain(
        &mut self,
        channel: PtyChannel,
        spec: HostSpec,
        support: &TmuxSupport,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let hint = plain_hint(support, &self.host).unwrap_or_default();
        let (host, notice) = (self.host.clone(), hint.clone());
        self.plain = Some(cx.new(|cx| {
            let mut shell = PlainShell::new(channel, host, spec, window, cx);
            shell.set_notice(Some(notice));
            shell
        }));
        self.set_state(NodeState::Plain { hint }, cx);
    }

    /// Starts the control client on `channel`: the attach commands and the
    /// client size, the output pump and the pane command queue.
    fn attach(&mut self, channel: PtyChannel, window: &mut Window, cx: &mut Context<Self>) {
        self.mirror.begin();
        let (tx, rx) = async_channel::unbounded::<String>();
        let mut client = ControlClient::new();
        let mut bytes = client.start();
        self.sizer = ClientSizer::default();
        if let Some(line) = self.sizer.update(self.client_size) {
            bytes.extend(client.send(&line));
        }
        channel.write(bytes);

        let events = channel.events.clone();
        let pump = cx.spawn_in(window, async move |this, cx| {
            let (apply_cx, yield_cx) = (cx.clone(), cx.clone());
            run_pump(
                &events,
                move |batch| {
                    let mut cx = apply_cx.clone();
                    this.update_in(&mut cx, |node, window, cx| {
                        node.apply_batch(batch, window, cx)
                    })
                    .is_ok()
                },
                move || yield_to_ui(yield_cx.clone()),
            )
            .await;
        });
        let rx_commands = rx.clone();
        let commands = cx.spawn(async move |this, cx| {
            let rx = rx_commands;
            // `first` leaves the queue and is written in this same UI-thread
            // turn, ahead of the rest, so no direct send can come between.
            while let Ok(first) = rx.recv().await {
                let sent = this.update(cx, |node, _| {
                    if let Some(link) = &mut node.link {
                        link.forward(first);
                    }
                });
                if sent.is_err() {
                    break;
                }
            }
        });
        self.link = Some(Link {
            client,
            channel,
            sink: TmuxSink::new(tx),
            queued: rx,
            _pump: pump,
            _commands: commands,
        });
    }

    fn apply_batch(&mut self, batch: Batch, window: &mut Window, cx: &mut Context<Self>) {
        if self.link.is_none() {
            return;
        }
        if !batch.data.is_empty()
            && let Some(link) = &mut self.link
        {
            let (events, commands) = link.client.feed(&batch.data);
            if !commands.is_empty() {
                link.channel.write(commands);
            }
            let sink = link.sink.clone();
            let actions = self.mirror.apply_all(events, link.client.windows());
            for action in actions {
                // Nothing runs after `%exit`: the sink is dead.
                let ended = matches!(action, Action::Ended(_));
                self.run(action, &sink, window, cx);
                if ended {
                    break;
                }
            }
        }
        if let Some(state) = batch.closed.and_then(|reason| self.mirror.closed(reason)) {
            self.detach_panes(cx);
            self.set_state(state, cx);
        }
    }

    fn run(
        &mut self,
        action: Action,
        sink: &TmuxSink,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tmux = |pane| PaneIo::Tmux {
            pane,
            sink: sink.clone(),
        };
        match action {
            Action::Attached => self.set_state(NodeState::Attached, cx),
            Action::Create { pane, size } => {
                let entity = cx.new(|cx| TerminalPane::new(tmux(pane), size, window, cx));
                self.panes.insert(pane, entity);
                // The workspace shows panes as they appear.
                cx.notify();
            }
            Action::Reseed { pane, size } => {
                if let Some(entity) = self.panes.get(&pane) {
                    entity.update(cx, |p, cx| {
                        p.replace_model(cx);
                        p.set_grid_size(size, cx);
                        p.set_io(tmux(pane));
                        p.set_dimmed(false, cx);
                        cx.notify();
                    });
                }
            }
            Action::Feed { pane, data } => {
                if let Some(entity) = self.panes.get(&pane) {
                    entity.update(cx, |p, cx| p.feed(&data, window, cx));
                }
            }
            Action::Resize { pane, size } => {
                if let Some(entity) = self.panes.get(&pane) {
                    entity.update(cx, |p, cx| p.set_grid_size(size, cx));
                }
            }
            Action::Remove(pane) => {
                self.panes.remove(&pane);
            }
            Action::Emit(event) => cx.emit(event),
            Action::Refresh => {
                if let Some(link) = &mut self.link {
                    let bytes = link.client.refresh();
                    link.channel.write(bytes);
                }
            }
            Action::Notice(message) => {
                eprintln!("xorp: {}: {message}", self.host);
                cx.emit(NodeEvent::Notice(message));
            }
            Action::Ended(reason) => {
                // Dropping the link closes the channel; tmux is gone anyway.
                self.detach_panes(cx);
                self.set_state(NodeState::Ended { reason }, cx);
            }
        }
    }

    /// The channel is gone: panes keep their screens, dimmed, and drop input.
    fn detach_panes(&mut self, cx: &mut Context<Self>) {
        self.link = None;
        self.mirror.detach();
        for pane in self.panes.values() {
            pane.update(cx, |p, cx| {
                p.set_io(PaneIo::Detached);
                p.set_dimmed(true, cx);
                cx.notify();
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xorp_tmux::parse_layout;

    fn size(cols: u16, rows: u16) -> TermSize {
        TermSize { cols, rows }
    }

    fn window(id: u32, index: u32, layout: &str) -> xorp_tmux::Window {
        xorp_tmux::Window {
            id: WindowId(id),
            index,
            name: format!("w{id}"),
            layout: parse_layout(layout).unwrap(),
            active_pane: None,
        }
    }

    /// Window @0: `%0` | `%1` side by side, 40x24 and 39x24.
    const SPLIT: &str = "8205,80x24,0,0{40x24,0,0,0,39x24,41,0,1}";

    #[test]
    fn layout_change_does_not_resize_client() {
        let mut sizer = ClientSizer::default();
        assert_eq!(
            sizer.update(size(80, 24)).as_deref(),
            Some("refresh-client -C 80x24")
        );
        assert_eq!(sizer.update(size(80, 24)), None);
        assert_eq!(
            sizer.update(size(120, 40)).as_deref(),
            Some("refresh-client -C 120x40")
        );
        assert_eq!(sizer.update(size(120, 40)), None);

        // Another client resizing the window: the panes follow the layout,
        // and nothing about the client size comes out.
        let mut m = Mirror::default();
        let before = [window(0, 0, "b25d,80x24,0,0,0")];
        m.apply(ClientEvent::Attached, &before);
        m.apply(
            ClientEvent::PaneOutput {
                pane: PaneId(0),
                data: b"$ ".to_vec(),
            },
            &before,
        );
        let after = [window(0, 0, "b25d,100x30,0,0,0")];
        let actions = m.apply(ClientEvent::LayoutChanged(WindowId(0)), &after);
        assert_eq!(
            actions,
            vec![
                Action::Resize {
                    pane: PaneId(0),
                    size: size(100, 30)
                },
                Action::Emit(NodeEvent::WindowLayout(WindowId(0))),
            ]
        );
    }

    #[test]
    fn reattach_reuses_window_ids() {
        let old = [WindowId(0), WindowId(3), WindowId(5)];
        let new = [WindowId(3), WindowId(0), WindowId(7)];
        assert_eq!(
            reconcile(&old, &new),
            (
                vec![WindowId(0), WindowId(3)],
                vec![WindowId(7)],
                vec![WindowId(5)]
            )
        );
        assert_eq!(reconcile::<WindowId>(&[], &[]), (vec![], vec![], vec![]));

        // Through the mirror: a reattach keeps the surviving windows and
        // panes (reseeded, not recreated), drops the vanished ones and
        // creates new ones on their seed.
        let mut m = Mirror::default();
        let first = [window(0, 0, SPLIT), window(3, 1, "b25d,80x24,0,0,2")];
        m.apply(ClientEvent::Attached, &first);
        for p in 0..3 {
            m.apply(
                ClientEvent::PaneOutput {
                    pane: PaneId(p),
                    data: vec![],
                },
                &first,
            );
        }
        m.detach();
        // %1 and @3 are gone; @4 with %4 is new.
        let second = [
            window(0, 0, "b25d,80x24,0,0,0"),
            window(4, 1, "b25d,80x24,0,0,4"),
        ];
        let actions = m.apply(ClientEvent::Attached, &second);
        assert_eq!(
            actions,
            vec![
                Action::Remove(PaneId(1)),
                Action::Emit(NodeEvent::PaneClosed(PaneId(1))),
                Action::Remove(PaneId(2)),
                Action::Emit(NodeEvent::PaneClosed(PaneId(2))),
                Action::Reseed {
                    pane: PaneId(0),
                    size: size(80, 24)
                },
                Action::Attached,
                Action::Emit(NodeEvent::WindowsChanged),
            ]
        );
        let ids: Vec<WindowId> = m.windows.iter().map(|w| w.id).collect();
        assert_eq!(ids, [WindowId(0), WindowId(4)]);
        // The kept pane's seed feeds the existing entity; the new one is created.
        assert_eq!(
            m.apply(
                ClientEvent::PaneOutput {
                    pane: PaneId(0),
                    data: b"s".to_vec()
                },
                &second
            ),
            vec![Action::Feed {
                pane: PaneId(0),
                data: b"s".to_vec()
            }]
        );
        assert_eq!(
            m.apply(
                ClientEvent::PaneOutput {
                    pane: PaneId(4),
                    data: b"t".to_vec()
                },
                &second
            ),
            vec![
                Action::Create {
                    pane: PaneId(4),
                    size: size(80, 24)
                },
                Action::Feed {
                    pane: PaneId(4),
                    data: b"t".to_vec()
                }
            ]
        );
    }

    #[test]
    fn panes_are_created_at_their_layout_size_before_the_seed() {
        let mut m = Mirror::default();
        let ws = [window(0, 0, SPLIT)];
        assert_eq!(
            m.apply(ClientEvent::Attached, &ws),
            vec![Action::Attached, Action::Emit(NodeEvent::WindowsChanged)]
        );
        let actions = m.apply(
            ClientEvent::PaneOutput {
                pane: PaneId(1),
                data: b"seed".to_vec(),
            },
            &ws,
        );
        assert_eq!(
            actions,
            vec![
                Action::Create {
                    pane: PaneId(1),
                    size: size(39, 24)
                },
                Action::Feed {
                    pane: PaneId(1),
                    data: b"seed".to_vec()
                },
            ]
        );
    }

    /// Lines, each `\n`-terminated.
    fn bytes(lines: &[String]) -> Vec<u8> {
        lines
            .iter()
            .flat_map(|l| format!("{l}\n").into_bytes())
            .collect()
    }

    fn reply(n: u32, body: &[&str]) -> Vec<String> {
        let mut v = vec![format!("%begin 1 {n} 1")];
        v.extend(body.iter().map(|s| s.to_string()));
        v.push(format!("%end 1 {n} 1"));
        v
    }

    /// One pane's seed replies: modes, failed `-a` capture, capture.
    fn seed(n: u32) -> Vec<String> {
        let mut v = reply(n, &["0 0 0 1 0 0 0 1 0 0 0 0 0 23 0 4294967295 4294967295"]);
        v.extend([
            format!("%begin 1 {} 1", n + 1),
            "no alternate screen".into(),
            format!("%error 1 {} 1", n + 1),
        ]);
        v.extend(reply(n + 2, &["$ "]));
        v
    }

    fn run_client(c: &mut ControlClient, m: &mut Mirror, lines: &[String]) -> Vec<Action> {
        let (events, _) = c.feed(&bytes(lines));
        let mut actions = Vec::new();
        for e in events {
            actions.extend(m.apply(e, c.windows()));
        }
        actions
    }

    #[test]
    fn window_add_during_attach_makes_one_window() {
        // tmux 3.5a sends `%window-add @0` while the attach is in progress.
        let mut c = ControlClient::new();
        let mut m = Mirror::default();
        c.start();
        let mut lines: Vec<String> = vec![
            "%begin 1 1 0".into(),
            "%end 1 1 0".into(),
            "%window-add @0".into(),
            "%session-changed $0 xorp".into(),
        ];
        lines.extend(reply(2, &[]));
        lines.extend(reply(3, &["@0 0 b25d,80x24,0,0,0 1 bash"]));
        lines.extend(reply(4, &["%0 @0"]));
        // The window-add's own list_windows / list_panes.
        lines.extend(reply(5, &["@0 0 b25d,80x24,0,0,0 1 bash"]));
        lines.extend(reply(6, &["%0 @0"]));
        lines.extend(seed(7));
        let actions = run_client(&mut c, &mut m, &lines);
        assert_eq!(m.windows.len(), 1);
        let creates = actions
            .iter()
            .filter(|a| matches!(a, Action::Create { .. }))
            .count();
        assert_eq!(creates, 1, "{actions:?}");
        assert_eq!(actions[0], Action::Attached);
        // A late %window-add for a known window changes nothing.
        let mut lines = vec!["%window-add @0".to_string()];
        lines.extend(reply(10, &["@0 0 b25d,80x24,0,0,0 1 bash"]));
        lines.extend(reply(11, &["%0 @0"]));
        let actions = run_client(&mut c, &mut m, &lines);
        assert!(actions.is_empty(), "{actions:?}");
        assert_eq!(m.windows.len(), 1);
    }

    #[test]
    fn new_window_is_announced_once_its_pane_exists() {
        let mut c = ControlClient::new();
        let mut m = Mirror::default();
        c.start();
        let mut lines = reply(1, &[]);
        lines.extend(reply(2, &["@0 0 b25d,80x24,0,0,0 1 bash"]));
        lines.extend(reply(3, &["%0 @0"]));
        lines.extend(seed(4));
        run_client(&mut c, &mut m, &lines);

        let (token, _) = c.send_with_reply(&new_window(None, None));
        m.expect(token, Pending::NewWindow);
        let mut lines = vec!["%window-add @1".to_string()];
        lines.extend(reply(7, &["@1 %1"]));
        let actions = run_client(&mut c, &mut m, &lines);
        assert!(
            !actions.contains(&Action::Emit(NodeEvent::NewWindow(WindowId(1), PaneId(1)))),
            "announced before the window is listed: {actions:?}"
        );
        let mut lines = reply(
            8,
            &[
                "@0 0 b25d,80x24,0,0,0 0 bash",
                "@1 1 b25d,80x24,0,0,1 1 bash",
            ],
        );
        lines.extend(reply(9, &["%0 @0", "%1 @1"]));
        lines.extend(seed(10));
        let actions = run_client(&mut c, &mut m, &lines);
        let at = |a: &Action| actions.iter().position(|x| x == a);
        let created = at(&Action::Create {
            pane: PaneId(1),
            size: size(80, 24),
        })
        .expect("pane created");
        let announced =
            at(&Action::Emit(NodeEvent::NewWindow(WindowId(1), PaneId(1)))).expect("announced");
        assert!(created < announced, "{actions:?}");
        assert!(m.announce.is_empty());
    }

    #[test]
    fn split_reply_announces_new_pane() {
        let mut m = Mirror::default();
        let ws = [window(0, 0, SPLIT)];
        m.apply(ClientEvent::Attached, &ws);
        m.expect(4, Pending::Split);
        let actions = m.apply(
            ClientEvent::Reply {
                token: 4,
                ok: true,
                lines: vec!["%1".into()],
            },
            &ws,
        );
        assert!(actions.is_empty());
        let actions = m.apply(
            ClientEvent::PaneOutput {
                pane: PaneId(1),
                data: vec![],
            },
            &ws,
        );
        assert_eq!(
            actions.last(),
            Some(&Action::Emit(NodeEvent::NewPane(PaneId(1))))
        );
        // A failed split announces nothing (it raises a notice); an unknown
        // token is ignored.
        m.expect(5, Pending::Split);
        for (token, notice) in [(5, true), (99, false)] {
            let actions = m.apply(
                ClientEvent::Reply {
                    token,
                    ok: false,
                    lines: vec!["no space for new pane".into()],
                },
                &ws,
            );
            let want = notice.then(|| Action::Notice("no space for new pane".into()));
            assert_eq!(actions, want.into_iter().collect::<Vec<_>>());
        }
        assert!(m.announce.is_empty() && m.pending.is_empty());
    }

    #[test]
    fn failed_commands_raise_a_notice() {
        let lines = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // A failed ⌘D or ⌘T: tmux's first line.
        for what in [Pending::Split, Pending::NewWindow] {
            assert_eq!(
                reply_notice(
                    Some(what),
                    false,
                    &lines(&["no space for new pane", "more"])
                ),
                Some("no space for new pane".to_string())
            );
        }
        // Blank lines are skipped; no text at all still says something.
        assert_eq!(
            reply_notice(Some(Pending::Split), false, &lines(&["", "  bad  "])),
            Some("bad".to_string())
        );
        assert_eq!(
            reply_notice(Some(Pending::Split), false, &[]),
            Some("tmux command failed".to_string())
        );
        // Success, or a token this attach never sent: nothing.
        assert_eq!(
            reply_notice(Some(Pending::Split), true, &lines(&["%3"])),
            None
        );
        assert_eq!(reply_notice(None, false, &lines(&["x"])), None);

        // Through the mirror.
        let mut m = Mirror::default();
        let ws = [window(0, 0, SPLIT)];
        m.apply(ClientEvent::Attached, &ws);
        m.expect(4, Pending::Split);
        assert_eq!(
            m.apply(
                ClientEvent::Reply {
                    token: 4,
                    ok: false,
                    lines: lines(&["no space for new pane"]),
                },
                &ws,
            ),
            vec![Action::Notice("no space for new pane".into())]
        );
        // A killed window: the list is read again, as tmux may not say.
        m.expect(6, Pending::KillWindow);
        assert_eq!(
            m.apply(
                ClientEvent::Reply {
                    token: 6,
                    ok: true,
                    lines: vec![],
                },
                &ws,
            ),
            vec![Action::Refresh]
        );
        assert!(m.pending.is_empty());
    }

    #[test]
    fn pane_close_and_exit() {
        let mut m = Mirror::default();
        let ws = [window(0, 0, SPLIT)];
        m.apply(ClientEvent::Attached, &ws);
        for p in 0..2 {
            m.apply(
                ClientEvent::PaneOutput {
                    pane: PaneId(p),
                    data: vec![],
                },
                &ws,
            );
        }
        let one = [window(0, 0, "b25d,80x24,0,0,0")];
        assert_eq!(
            m.apply(ClientEvent::PaneClosed(PaneId(1)), &one),
            vec![
                Action::Remove(PaneId(1)),
                Action::Emit(NodeEvent::PaneClosed(PaneId(1)))
            ]
        );
        // Twice (or unknown): nothing.
        assert!(m.apply(ClientEvent::PaneClosed(PaneId(1)), &one).is_empty());
        assert_eq!(
            m.apply(ClientEvent::Exit(None), &one),
            vec![Action::Ended(None)]
        );
    }

    #[test]
    fn window_close_drops_its_panes() {
        let mut m = Mirror::default();
        let ws = [
            window(0, 0, "b25d,80x24,0,0,0"),
            window(1, 1, "b25d,80x24,0,0,1"),
        ];
        m.apply(ClientEvent::Attached, &ws);
        for p in 0..2 {
            m.apply(
                ClientEvent::PaneOutput {
                    pane: PaneId(p),
                    data: vec![],
                },
                &ws,
            );
        }
        let left = [window(0, 0, "b25d,80x24,0,0,0")];
        assert_eq!(
            m.apply(ClientEvent::WindowClosed(WindowId(1)), &left),
            vec![
                Action::Remove(PaneId(1)),
                Action::Emit(NodeEvent::PaneClosed(PaneId(1))),
                Action::Emit(NodeEvent::WindowsChanged),
            ]
        );
        assert_eq!(m.windows.len(), 1);
    }

    #[test]
    fn windows_wait_for_attached() {
        // A reconnect: the last attach's windows are on screen.
        let mut m = Mirror::default();
        let old = [window(0, 0, SPLIT), window(3, 1, "b25d,80x24,0,0,2")];
        m.begin();
        m.apply(ClientEvent::Attached, &old);
        m.detach();
        m.begin();
        // A reply before `Attached`, with the client's list still partial.
        let partial = [window(0, 0, SPLIT)];
        m.apply(
            ClientEvent::Reply {
                token: 1,
                ok: true,
                lines: vec![],
            },
            &partial,
        );
        let ids = |m: &Mirror| m.windows.iter().map(|w| w.id).collect::<Vec<_>>();
        assert_eq!(ids(&m), [WindowId(0), WindowId(3)], "kept until Attached");
        // `Attached` in the same batch as the reply: the list is complete.
        let full = [window(0, 0, SPLIT), window(5, 1, "b25d,80x24,0,0,4")];
        m.apply_all(
            vec![
                ClientEvent::Reply {
                    token: 2,
                    ok: true,
                    lines: vec![],
                },
                ClientEvent::Attached,
            ],
            &full,
        );
        assert_eq!(ids(&m), [WindowId(0), WindowId(5)]);
        // From then on every batch copies it.
        m.apply(ClientEvent::WindowClosed(WindowId(5)), &partial);
        assert_eq!(ids(&m), [WindowId(0)]);
    }

    #[test]
    fn direct_commands_follow_queued_keystrokes() {
        let (tx, queued) = async_channel::unbounded();
        let sink = TmuxSink::new(tx);
        let mut c = ControlClient::new();
        // Typed, then ⌘D before the drain task ran.
        sink.send_keys(PaneId(0), b"ls\r");
        let (token, written) = encode_with_reply(&mut c, &queued, &split_window(PaneId(0), true));
        let text = String::from_utf8(written).unwrap();
        assert_eq!(
            text,
            format!(
                "send-keys -H -t %0 6c 73 0d\n{}\n",
                split_window(PaneId(0), true)
            )
        );
        assert!(queued.is_empty());
        // Replies match in that order: the send-keys block is ignored, the
        // split's comes back with its token.
        let mut lines = reply(1, &[]);
        lines.extend(reply(2, &["%1"]));
        let (events, _) = c.feed(&bytes(&lines));
        assert_eq!(
            events,
            vec![ClientEvent::Reply {
                token,
                ok: true,
                lines: vec!["%1".into()]
            }]
        );
        // Plain sends drain the queue first too.
        sink.send_keys(PaneId(0), b"x");
        let text = String::from_utf8(encode(&mut c, &queued, &[kill_pane(PaneId(0))])).unwrap();
        assert_eq!(text, "send-keys -H -t %0 78\nkill-pane -t %0\n");
    }

    #[test]
    fn nothing_after_exit_is_applied() {
        let mut m = Mirror::default();
        let ws = [window(0, 0, "b25d,80x24,0,0,0")];
        m.apply(ClientEvent::Attached, &ws);
        let actions = m.apply_all(
            vec![
                ClientEvent::Exit(None),
                ClientEvent::PaneOutput {
                    pane: PaneId(0),
                    data: b"late".to_vec(),
                },
                ClientEvent::Attached,
            ],
            &ws,
        );
        assert_eq!(actions, vec![Action::Ended(None)]);
        assert!(m.panes.is_empty());
    }

    #[test]
    fn channel_close_disconnects_unless_exit_came_first() {
        let mut m = Mirror::default();
        let ws = [window(0, 0, "b25d,80x24,0,0,0")];
        m.begin();
        m.apply(ClientEvent::Attached, &ws);
        assert_eq!(
            m.closed("connection lost".into()),
            Some(NodeState::Disconnected {
                reason: "connection lost".into()
            })
        );
        m.apply(ClientEvent::Exit(None), &ws);
        assert_eq!(m.closed("session ended".into()), None);
        // A new attach forgets the old %exit.
        m.begin();
        assert!(m.closed("x".into()).is_some());
    }

    #[test]
    fn exit_reason_reaches_the_status_text() {
        let mut m = Mirror::default();
        let ws = [window(0, 0, "b25d,80x24,0,0,0")];
        m.apply(ClientEvent::Attached, &ws);
        assert_eq!(
            m.apply(ClientEvent::Exit(Some("detached".into())), &ws),
            vec![Action::Ended(Some("detached".into()))]
        );
        let text = |reason: Option<&str>| {
            NodeState::Ended {
                reason: reason.map(str::to_owned),
            }
            .ended_text()
        };
        assert_eq!(text(None), Some("Session ended".to_owned()));
        assert_eq!(
            text(Some("detached")),
            Some("Detached by another client".to_owned())
        );
        assert_eq!(
            text(Some("detached (from session xorp)")),
            Some("Detached by another client".to_owned())
        );
        assert_eq!(
            text(Some("server exited unexpectedly")),
            Some("Session ended: server exited unexpectedly".to_owned())
        );
        assert_eq!(text(Some("  ")), Some("Session ended".to_owned()));
        assert_eq!(NodeState::Attached.ended_text(), None);
    }

    #[test]
    fn reconnect_only_from_disconnected_or_ended() {
        let reason = String::from("r");
        assert!(NodeState::Disconnected { reason }.can_reconnect());
        assert!(NodeState::Ended { reason: None }.can_reconnect());
        assert!(!NodeState::Connecting.can_reconnect());
        assert!(!NodeState::Attached.can_reconnect());
        let hint = String::from("h");
        assert!(!NodeState::Plain { hint }.can_reconnect());
    }

    fn spec(hostname: &str) -> HostSpec {
        HostSpec {
            alias: "pve1".into(),
            hostname: hostname.into(),
            port: 22,
            user: "root".into(),
            identity_files: vec![],
            identity_agent: Default::default(),
        }
    }

    #[test]
    fn reconnect_resolves_the_host_again() {
        let cached = spec("old");
        // A live connection keeps the spec it was made with.
        let mut called = false;
        let got = spec_for_open(true, Some(&cached), || {
            called = true;
            Ok::<_, ()>(spec("new"))
        });
        assert_eq!(got, Ok(cached.clone()));
        assert!(!called);
        // Without one, every open resolves again: a fixed ~/.ssh/config
        // is picked up.
        assert_eq!(
            spec_for_open(false, Some(&cached), || Ok::<_, ()>(spec("new"))),
            Ok(spec("new"))
        );
        // A resolve failure falls back to the spec that worked before...
        assert_eq!(
            spec_for_open(false, Some(&cached), || Err("bad config")),
            Ok(cached)
        );
        // ...and with none, is the error.
        assert_eq!(
            spec_for_open(false, None, || Err::<HostSpec, _>("bad config")),
            Err("bad config")
        );
    }

    #[test]
    fn replies_parse() {
        assert_eq!(
            parse_new_window_reply("@12 %40"),
            Some((WindowId(12), PaneId(40)))
        );
        assert_eq!(parse_new_window_reply("garbage"), None);
        assert_eq!(parse_pane_id("%7"), Some(PaneId(7)));
        assert_eq!(parse_pane_id("7"), None);
        assert_eq!(one_line("a\nb\rc"), "a b c");
        assert_eq!(one_line("a\tb\0c\x1bd"), "a b c d");
        assert_eq!(one_line("db's é"), "db's é");
    }
}
