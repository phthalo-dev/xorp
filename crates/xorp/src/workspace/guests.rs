use super::*;

/// A guest's one-shot status, addresses and config fetch.
pub(super) struct GuestFetch {
    pub(super) sent: Instant,
    pub(super) task: Option<Task<()>>,
}

/// What a one-shot fetch found: the guest's kind, status, live addresses
/// and config entries.
pub(super) type Fetched = (
    proxmox_api::GuestKind,
    Option<proxmox_api::GuestStatus>,
    Option<Result<Vec<proxmox_api::GuestInterface>, AddrFailure>>,
    Option<proxmox_api::GuestConfig>,
);

/// What a fetch found, as the Summary's address line would show it; `None`
/// for a guest not known to run (its config's addresses can't answer).
pub(super) fn fetched_state(fetched: &Fetched) -> Option<AddrState> {
    let (kind, status, live, config) = fetched;
    if status.as_ref().is_none_or(|s| s.status != "running") {
        return None;
    }
    let config = config
        .as_ref()
        .map(|c| config_addrs(*kind, &c.entries))
        .unwrap_or_default();
    let agent = status.as_ref().is_some_and(|s| s.agent);
    Some(addr_state(*kind, true, agent, live.as_ref(), &config))
}

/// The addresses SSH may try, ranked, from what a fetch found: none for a
/// guest that isn't running.
pub(super) fn fetched_ranked(fetched: &Fetched) -> Vec<GuestAddr> {
    match fetched_state(fetched) {
        Some(AddrState::Addrs(addrs)) => addrs,
        _ => Vec::new(),
    }
}

impl Workspace {
    /// The SSH session to guest `vmid` of server `server`.
    pub(super) fn guest_index(&self, server: &str, vmid: u32, cx: &App) -> Option<usize> {
        self.nodes
            .iter()
            .position(|e| e.node.read(cx).origin.is_guest(server, vmid))
    }

    /// Whether guest `vmid` of server `server` runs: by its detail tab if
    /// one is open (the newer of its status and the resources list), else
    /// by the resources list.
    pub(super) fn guest_running(&self, server: &str, vmid: u32, cx: &App) -> bool {
        match self.details.iter().find(|d| d.is(server, vmid)) {
            Some(d) => d.data.read(cx).running(),
            None => self.servers.read(cx).state(server).is_some_and(|s| {
                GuestInfo::find(&s.resources, vmid).is_some_and(|g| g.status == "running")
            }),
        }
    }

    /// SSH to the guest (its menu item, its Summary): focuses its session,
    /// opening it first if it isn't open. The address: its override, else
    /// `clicked` (for this connect only: never saved), else its ranked
    /// addresses, falling through to the next on a network failure. The
    /// user: its "Log in as…", else root. A guest that isn't running is
    /// refused.
    pub fn ssh_to_guest(
        &mut self,
        server: &str,
        vmid: u32,
        clicked: Option<IpAddr>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (running, name) = {
            let servers = self.servers.read(cx);
            let Some(state) = servers.state(server) else {
                self.show_window_notice("That server was removed.".to_owned(), cx);
                return;
            };
            let info = GuestInfo::find(&state.resources, vmid);
            let running = self.guest_running(server, vmid, cx);
            (running, guest_name(info.and_then(|g| g.name), vmid))
        };
        if !running {
            self.show_window_notice(START_GUEST_FIRST.to_owned(), cx);
            return;
        }
        if let Some(index) = self.guest_index(server, vmid, cx) {
            let session = self.nodes[index].node.read(cx);
            let idle =
                session.state.can_reconnect() || matches!(session.state, NodeState::Waiting { .. });
            if session.needs_trust() {
                self.reconnect_node(index, window, cx);
            } else if idle {
                self.nodes[index].prompt_trust = true;
                self.connect_guest(index, clicked, true, window, cx);
            }
            self.show_node(index, window, cx);
            return;
        }
        let origin = NodeOrigin::Guest {
            server: server.to_owned(),
            vmid,
        };
        let reason = guest_waiting_text(&name);
        let session = cx.new(|_| NodeSession::guest_waiting(origin, name, reason));
        self.push_node(session, true, window, cx);
        let index = self.nodes.len() - 1;
        self.rebuild(Some, window, cx);
        self.show_node(index, window, cx);
        self.save_open_nodes(cx);
        self.connect_guest(index, clicked, true, window, cx);
    }

    /// The hosts to try for guest `vmid` now, from its override or its
    /// detail tab's addresses, as its user; empty when neither gives one.
    pub(super) fn guest_hosts_now(
        &self,
        server: &str,
        vmid: u32,
        clicked: Option<IpAddr>,
        ranked: Option<&[GuestAddr]>,
        cx: &App,
    ) -> Vec<GuestHost> {
        let Some(state) = self.servers.read(cx).state(server) else {
            return Vec::new();
        };
        let address = state
            .config
            .guests
            .get(&vmid)
            .and_then(|g| g.address.as_deref());
        let tab = || {
            self.details
                .iter()
                .find(|d| d.is(server, vmid))
                .map(|d| match d.data.read(cx).addrs() {
                    AddrState::Addrs(addrs) => addrs,
                    _ => Vec::new(),
                })
                .unwrap_or_default()
        };
        let ranked = ranked.map_or_else(tab, <[GuestAddr]>::to_vec);
        // A clicked address with nothing else known is still somewhere to
        // go.
        let candidates = ssh_candidates(address, clicked, &ranked);
        guest_hosts(state.config.guest_user(vmid), &candidates)
    }

    /// Opens guest session `index` at its addresses known now; with none,
    /// it waits and the server is asked for them (at once if `now`, else
    /// at most every [`GUEST_FETCH_EVERY`]).
    pub(super) fn connect_guest(
        &mut self,
        index: usize,
        clicked: Option<IpAddr>,
        now: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let session = self.nodes[index].node.clone();
        let NodeOrigin::Guest { server, vmid } = session.read(cx).origin.clone() else {
            return;
        };
        let hosts = self.guest_hosts_now(&server, vmid, clicked, None, cx);
        if hosts.is_empty() {
            let name = session.read(cx).label();
            session.update(cx, |n, cx| {
                n.wait_for_address(guest_waiting_text(&name), cx)
            });
            self.fetch_guest(&server, vmid, clicked, now, window, cx);
        } else {
            session.update(cx, |n, cx| n.set_guest_hosts(hosts, window, cx));
        }
    }

    /// One status, addresses and config request for guest `vmid`, on
    /// tokio, for its waiting session; none while one is in flight, or
    /// (unless `now`) one was sent in the last [`GUEST_FETCH_EVERY`]. Needs
    /// the server's client and the guest's node.
    pub(super) fn fetch_guest(
        &mut self,
        server: &str,
        vmid: u32,
        clicked: Option<IpAddr>,
        now: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = (server.to_owned(), vmid);
        let at = cx.background_executor().now();
        if let Some(fetch) = self.guest_fetches.get(&key)
            && (fetch.task.is_some() || (!now && at < fetch.sent + GUEST_FETCH_EVERY))
        {
            return;
        }
        let target = {
            let servers = self.servers.read(cx);
            let guest = servers
                .state(server)
                .and_then(|s| GuestInfo::find(&s.resources, vmid))
                .map(|g| (g.kind, g.node.to_owned()));
            servers.client_for(server).zip(guest)
        };
        let Some(((client, _), (kind, node))) = target else {
            return;
        };
        let work = servers::on_tokio(async move {
            let status = client.guest_status(&node, kind, vmid).await.ok();
            let running = status.as_ref().is_some_and(|s| s.status == "running");
            let agent = status.as_ref().is_some_and(|s| s.agent);
            let live = if running && (kind == proxmox_api::GuestKind::Lxc || agent) {
                Some(
                    client
                        .guest_interfaces(&node, kind, vmid)
                        .await
                        .map_err(|e| AddrFailure::of(&e)),
                )
            } else {
                None
            };
            let config = client.guest_config(&node, kind, vmid).await.ok();
            (kind, status, live, config)
        });
        let server_id = server.to_owned();
        let task = cx.spawn_in(window, async move |ws, cx| {
            let fetched = work.await;
            let _ = ws.update_in(cx, |ws, window, cx| {
                ws.guest_fetched(&server_id, vmid, clicked, fetched, window, cx)
            });
        });
        self.guest_fetches.insert(
            key,
            GuestFetch {
                sent: at,
                task: Some(task),
            },
        );
    }

    /// A one-shot fetch answered: guest `vmid`'s session, if it still
    /// waits, opens at what it found.
    pub(super) fn guest_fetched(
        &mut self,
        server: &str,
        vmid: u32,
        clicked: Option<IpAddr>,
        fetched: Option<Fetched>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(fetch) = self.guest_fetches.get_mut(&(server.to_owned(), vmid)) {
            fetch.task = None;
        }
        let Some(index) = self.guest_index(server, vmid, cx) else {
            return;
        };
        let session = self.nodes[index].node.clone();
        if !matches!(session.read(cx).state, NodeState::Waiting { .. }) {
            return;
        }
        let ranked = fetched.as_ref().map(fetched_ranked).unwrap_or_default();
        let hosts = self.guest_hosts_now(server, vmid, clicked, Some(&ranked), cx);
        if !hosts.is_empty() {
            session.update(cx, |n, cx| n.set_guest_hosts(hosts, window, cx));
        } else if let Some(AddrState::Forbidden(text)) = fetched.as_ref().and_then(fetched_state) {
            // Asking again won't help until the token's permissions change.
            session.update(cx, |n, cx| n.stop_waiting(text, cx));
        }
    }

    /// Opens the waiting guest sessions (of server `server`, or all) whose
    /// addresses are known now, asking the server for them otherwise; each
    /// is labelled with its guest's current name. One whose server was
    /// removed is closed.
    pub(super) fn resolve_waiting_guests(
        &mut self,
        server: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut removed = Vec::new();
        for index in 0..self.nodes.len() {
            let session = self.nodes[index].node.clone();
            let (origin, waiting) = {
                let n = session.read(cx);
                (
                    n.origin.clone(),
                    matches!(n.state, NodeState::Waiting { .. }),
                )
            };
            let NodeOrigin::Guest { server: id, vmid } = &origin else {
                continue;
            };
            if server.is_some_and(|s| s != id) {
                continue;
            }
            let Some(name) = self.servers.read(cx).state(id).map(|s| {
                let guest = GuestInfo::find(&s.resources, *vmid);
                guest_name(guest.and_then(|g| g.name), *vmid)
            }) else {
                if waiting {
                    removed.push(index);
                }
                continue;
            };
            session.update(cx, |n, cx| n.set_name(name.clone(), cx));
            if !waiting {
                continue;
            }
            session.update(cx, |n, cx| {
                n.set_waiting_reason(guest_waiting_text(&name), cx)
            });
            // A stopped guest is waited for until it runs.
            if self.guest_running(id, *vmid, cx) {
                self.connect_guest(index, None, false, window, cx);
            }
        }
        for index in removed.into_iter().rev() {
            self.remove_node(index, window, cx);
        }
    }

    /// The tree's session glyphs: the guests with an SSH session open.
    pub(super) fn sync_guest_sessions(&self, cx: &mut Context<Self>) {
        let mut sessions: HashMap<String, HashSet<u32>> = HashMap::new();
        for entry in &self.nodes {
            if let NodeOrigin::Guest { server, vmid } = &entry.node.read(cx).origin {
                sessions.entry(server.clone()).or_default().insert(*vmid);
            }
        }
        self.sidebar
            .update(cx, |s, cx| s.set_sessions(sessions, cx));
    }

    /// Why the Summary's SSH opens nothing: no session for the guest yet,
    /// no address clicked, overridden or known, and the tab's address line
    /// says none will come (no agent, none found, stopped, refused). Its
    /// why-line. `None` (go ahead) otherwise, and while addresses load.
    pub(super) fn detail_ssh_refusal(
        &self,
        server: &str,
        vmid: u32,
        clicked: Option<IpAddr>,
        cx: &App,
    ) -> Option<String> {
        if clicked.is_some()
            || self.guest_index(server, vmid, cx).is_some()
            || !self
                .guest_hosts_now(server, vmid, None, None, cx)
                .is_empty()
        {
            return None;
        }
        let state = self
            .details
            .iter()
            .find(|d| d.is(server, vmid))?
            .data
            .read(cx)
            .addrs();
        match state {
            AddrState::NoAgent
            | AddrState::NoneFound
            | AddrState::Stopped
            | AddrState::Forbidden(_) => why_line(&state).map(str::to_owned),
            AddrState::Addrs(_) | AddrState::Loading => None,
        }
    }

    /// "Change user…" on guest session `index`: its "Log in as…" form.
    pub(super) fn change_user(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let origin = match self.nodes.get(index) {
            Some(entry) => entry.node.read(cx).origin.clone(),
            None => return,
        };
        if let NodeOrigin::Guest { server, vmid } = origin {
            self.open_guest_form(&server, vmid, true, window, cx);
        }
    }

    /// Guest `vmid`'s "Log in as…" (`user`) or "Set SSH address…" form.
    pub(super) fn open_guest_form(
        &mut self,
        server: &str,
        vmid: u32,
        user: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.modal_open() {
            return;
        }
        let (name, current) = {
            let servers = self.servers.read(cx);
            let Some(state) = servers.state(server) else {
                return;
            };
            let guest = state.config.guests.get(&vmid);
            let current = match user {
                true => guest.and_then(|g| g.user.clone()),
                false => guest.and_then(|g| g.address.clone()),
            };
            let name = GuestInfo::find(&state.resources, vmid).and_then(|g| g.name);
            (guest_name(name, vmid), current)
        };
        let view = cx.new(|cx| match user {
            true => SshAddressForm::guest_user(&name, current.as_deref(), window, cx),
            false => SshAddressForm::guest_address(&name, current.as_deref(), window, cx),
        });
        let events = cx.subscribe_in(&view, window, Self::on_guest_form_event);
        self.picker = None;
        self.close_menus();
        self.overlay = Some(Overlay::GuestSsh {
            view,
            server: server.to_owned(),
            vmid,
            user,
            _events: events,
        });
        self.last_target = None;
        cx.notify();
    }

    /// Saves the guest's user or address; its session, if open and not
    /// live, connects again with it.
    pub(super) fn on_guest_form_event(
        &mut self,
        _: &Entity<SshAddressForm>,
        event: &SshAddressEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Overlay::GuestSsh {
            server, vmid, user, ..
        }) = &self.overlay
        else {
            return;
        };
        let (server, vmid, user) = (server.clone(), *vmid, *user);
        self.close_overlay(window, cx);
        let SshAddressEvent::Save(value) = event else {
            return;
        };
        let Some(mut settings) = self
            .servers
            .read(cx)
            .state(&server)
            .map(|s| s.config.guests.get(&vmid).cloned().unwrap_or_default())
        else {
            return;
        };
        match user {
            true => settings.user = value.clone(),
            false => settings.address = value.clone(),
        }
        self.servers.update(cx, |s, cx| {
            s.set_guest_settings(&server, vmid, settings, cx)
        });
        if let Some(index) = self.guest_index(&server, vmid, cx) {
            let state = self.nodes[index].node.read(cx).state.clone();
            if state.can_reconnect() || matches!(state, NodeState::Waiting { .. }) {
                self.nodes[index].prompt_trust = true;
                self.connect_guest(index, None, true, window, cx);
            }
        }
    }
}
