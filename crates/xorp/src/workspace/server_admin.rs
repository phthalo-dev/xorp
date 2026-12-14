use super::*;

/// The changed-certificate prompt for server `server`, showing `presented`:
/// the only fingerprint Trust can pin.
pub(super) struct RetrustPrompt {
    pub(super) prompt: Entity<HostKeyPrompt>,
    pub(super) server: String,
    pub(super) presented: Fingerprint,
    pub(super) _events: Subscription,
}

/// The window notice for server `label` refusing its certificate, saying
/// where to go next.
pub(super) fn cert_problem_notice(label: &str, problem: &CertProblem) -> String {
    match problem {
        CertProblem::Mismatch { .. } => format!(
            "{label}: certificate changed. Use Trust new certificate… in the server's menu."
        ),
        CertProblem::Untrusted { .. } => {
            format!("{label}: certificate not trusted. Use Edit… in the server's menu to check it.")
        }
    }
}

impl Workspace {
    pub(super) fn on_servers_event(
        &mut self,
        servers: &Entity<Servers>,
        event: &ServersEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            ServersEvent::ActionFailed {
                server,
                vmid,
                message,
            } => {
                let failed = TaskOutcome::Failed(message.clone());
                start_finished(&mut self.start_waits, server, None, Some(*vmid), &failed);
                self.show_window_notice(message.clone(), cx)
            }
            // Say how it ended; read the tree and task list again at once
            // (its guest, if pending, settles on that resources answer).
            ServersEvent::TaskFinished {
                server,
                upid,
                outcome,
            } => {
                let title = servers.read(cx).task_title(server, upid);
                self.show_window_notice(finish_notice(&title, outcome), cx);
                servers.update(cx, |s, cx| {
                    s.poll_now(server, PollKind::Resources, cx);
                    s.poll_now(server, PollKind::Tasks, cx);
                });
                // "Start and enter": its Start task.
                let vmid = servers
                    .read(cx)
                    .state(server)
                    .and_then(|s| s.tracked.iter().find(|t| t.upid == *upid))
                    .and_then(|t| t.vmid)
                    .or_else(|| upid.id().and_then(|id| id.parse().ok()));
                let start = upid.kind().is_none_or(|kind| kind == "vzstart");
                if start
                    && let Some(wait) =
                        start_finished(&mut self.start_waits, server, Some(upid), vmid, outcome)
                {
                    self.enter_container(&wait.server, &wait.node, wait.container, window, cx);
                }
            }
            ServersEvent::ActionStarted { server, vmid, upid } => {
                start_begun(&mut self.start_waits, server, *vmid, upid)
            }
            // A reset keeps its overviews (their data refetches, unsaved
            // Config edits are rebased); a removal drops them.
            ServersEvent::Reset(server) => {
                forget_waits(&mut self.start_waits, server);
                self.server_removed(server, None, window, cx);
            }
            ServersEvent::Changed(server) => {
                let fine = servers.read(cx).state(server).is_none_or(|s| {
                    s.cert_problem.is_none() && !s.connecting && s.error().is_none()
                });
                if fine {
                    self.cert_notified.remove(server);
                }
                // The title follows a guest's or server's name; a saved
                // selection applies once its row is there.
                self.update_title(window, cx);
                self.apply_pending_selection(window, cx);
                self.resolve_waiting(Some(server), window, cx)
            }
            ServersEvent::CertProblem(server, problem) => {
                if self.cert_notified.get(server) == Some(problem) {
                    return;
                }
                self.cert_notified.insert(server.clone(), problem.clone());
                let label = servers
                    .read(cx)
                    .state(server)
                    .map(|s| s.config.label.clone())
                    .unwrap_or_default();
                self.show_window_notice(cert_problem_notice(&label, problem), cx);
            }
        }
    }

    // ---- server management ----

    pub(super) fn run_server_action(
        &mut self,
        server: &str,
        action: ServerAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            ServerAction::Edit(config) => self.open_edit_server(config, window, cx),
            ServerAction::TrustNew {
                host,
                expected,
                presented,
            } => self.open_retrust(server, &host, expected, presented, window, cx),
            ServerAction::Remove => self.remove_server(server, window, cx),
        }
    }

    /// The add-server form editing `config`, prefilled. Not while a
    /// re-trust check for it is running: its answer would race the edit.
    pub(super) fn open_edit_server(
        &mut self,
        config: ServerConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .retrust_check
            .as_ref()
            .is_some_and(|(id, _)| *id == config.id)
        {
            let label = &config.label;
            self.show_window_notice(
                format!("Still checking the new certificate of {label}. Edit it once that's done."),
                cx,
            );
            return;
        }
        self.picker = None;
        self.drop_theme_picker(cx);
        self.close_menus();
        let servers = self.servers.clone();
        let view = cx.new(|cx| AddServer::new(servers, Some(config), window, cx));
        let events = cx.subscribe_in(&view, window, Self::on_add_server_event);
        self.overlay = Some(Overlay::AddServer {
            view,
            _events: events,
        });
        self.last_target = None;
        cx.notify();
    }

    /// The changed-certificate prompt: `expected` on record, `presented`
    /// now. Trust pins only `presented`, and only after a probe pinned to
    /// it succeeds.
    pub(super) fn open_retrust(
        &mut self,
        server: &str,
        host: &str,
        expected: Fingerprint,
        presented: Fingerprint,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.overlay.is_some() || self.picker.is_some() || self.theme_picker.is_some() {
            return;
        }
        self.close_menus();
        let prompt = cx.new(|cx| {
            HostKeyPrompt::changed_certificate(
                host,
                &expected.to_string(),
                &presented.to_string(),
                cx,
            )
        });
        let events = cx.subscribe_in(&prompt, window, Self::on_retrust_answer);
        window.focus(&prompt.focus_handle(cx), cx);
        self.retrust = Some(RetrustPrompt {
            prompt,
            server: server.to_owned(),
            presented,
            _events: events,
        });
        self.last_target = None;
        cx.notify();
    }

    pub(super) fn on_retrust_answer(
        &mut self,
        _: &Entity<HostKeyPrompt>,
        event: &PromptEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(retrust) = self.retrust.take() else {
            return;
        };
        self.focus_sidebar_or_active(window, cx);
        if *event == PromptEvent::Trust {
            self.check_new_certificate(retrust.server, retrust.presented, cx);
        }
        cx.notify();
    }

    /// Probes server `server` pinned to `presented` (its stored secret read
    /// off the UI thread, the request on tokio); pins `presented` only if
    /// that succeeds.
    pub(super) fn check_new_certificate(
        &mut self,
        server: String,
        presented: Fingerprint,
        cx: &mut Context<Self>,
    ) {
        let (config, secrets) = {
            let servers = self.servers.read(cx);
            let Some(state) = servers.state(&server) else {
                return;
            };
            (state.config.clone(), servers.secrets())
        };
        let label = config.label.clone();
        self.show_window_notice(format!("Checking the new certificate of {label}…"), cx);
        let account = config.id.clone();
        let read = cx.background_spawn(async move { secrets.get(&account) });
        let endpoint = config.endpoint();
        let check_id = server.clone();
        let check = cx.spawn(async move |this, cx| {
            let probed = match read.await {
                Ok(Some(secret)) => {
                    servers::probe(endpoint.clone(), secret, CertTrust::Pinned(presented))
                        .await
                        .map(|(_version, observed)| observed)
                        .map_err(|e| e.message())
                }
                Ok(None) => Err(ServerError::NoSecret { label }.message()),
                Err(error) => Err(ServerError::Secret { label, error }.message()),
            };
            let _ = this.update(cx, |ws, cx| {
                ws.retrust_check = None;
                ws.finish_retrust(&server, &endpoint, presented, probed, cx)
            });
        });
        self.retrust_check = Some((check_id, check));
    }

    pub(super) fn finish_retrust(
        &mut self,
        server: &str,
        endpoint: &proxmox_api::Endpoint,
        presented: Fingerprint,
        probed: Result<proxmox_api::tls::ObservedTrust, String>,
        cx: &mut Context<Self>,
    ) {
        let label = {
            let current = self.servers.read(cx).state(server).map(|s| &s.config);
            if !retrust_applies(current, endpoint) {
                return;
            }
            current.map(|c| c.label.clone()).unwrap_or_default()
        };
        match retrust_pin(presented, probed) {
            Ok(fp) => {
                self.servers
                    .update(cx, |s, cx| s.trust_presented(server, fp, cx));
                self.show_window_notice(format!("Trusted the new certificate of {label}."), cx);
            }
            Err(message) => self.show_window_notice(message, cx),
        }
    }

    /// Removes server `server` (already confirmed): its tree rows go with
    /// it; its tree nodes still waiting close, those with a shell stay open
    /// as SSH-only nodes at their current address; its start waits are
    /// dropped. Its Keychain secret and settings entry are deleted.
    pub(super) fn remove_server(
        &mut self,
        server: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let plan = removal_plan(
            self.nodes.iter().map(|e| {
                let n = e.node.read(cx);
                (&n.origin, &n.state, n.host.as_str())
            }),
            server,
        );
        for (entry, step) in self.nodes.iter().zip(&plan) {
            if let Removal::Ssh(host) = step {
                let host = host.clone();
                entry.node.update(cx, |n, cx| {
                    n.become_ssh(host);
                    cx.notify();
                });
            }
        }
        // Its start waits go on `ServersEvent::Reset`.
        let closed: Vec<usize> = (0..plan.len())
            .filter(|&i| plan[i] == Removal::Close)
            .collect();
        for index in closed.into_iter().rev() {
            self.remove_node(index, window, cx);
        }
        self.sync_guest_sessions(cx);
        // The next server takes the selection, else the one before it.
        let next = {
            let ids: Vec<String> = self
                .servers
                .read(cx)
                .iter()
                .map(|s| s.config.id.clone())
                .collect();
            let at = ids.iter().position(|id| id == server);
            at.and_then(|i| {
                ids.get(i + 1)
                    .or_else(|| i.checked_sub(1).and_then(|j| ids.get(j)))
            })
            .cloned()
        };
        self.servers.update(cx, |s, cx| s.remove(server, cx));
        // Its overviews go, none left polling.
        self.server_removed(server, next, window, cx);
        if self.has_tabs() {
            // Converted nodes are labelled by their host now.
            self.rebuild(Some, window, cx);
        }
        self.save_open_nodes(cx);
        cx.notify();
    }
}
