use super::docks::dragged_size;
use super::status_bar::{panel_icon, panel_name, status_sides};
use super::*;

fn win(id: u32, active: Option<u32>) -> xorp_tmux::Window {
    xorp_tmux::Window {
        id: WindowId(id),
        index: id,
        name: String::new(),
        layout: xorp_tmux::parse_layout("8205,80x24,0,0{40x24,0,0,1,39x24,41,0,2}").unwrap(),
        active_pane: active.map(PaneId),
    }
}

#[test]
fn focus_starts_on_tmux_active_pane() {
    let mut focused = HashMap::new();
    // Attach: every window starts on tmux's active pane.
    seed_focus(&mut focused, &[win(0, Some(2)), win(1, None)], true);
    assert_eq!(focused, HashMap::from([(WindowId(0), PaneId(2))]));
    // Live: the user's choice stands; a new window gets tmux's.
    focused.insert(WindowId(0), PaneId(1));
    seed_focus(&mut focused, &[win(0, Some(2)), win(3, Some(1))], false);
    assert_eq!(
        focused,
        HashMap::from([(WindowId(0), PaneId(1)), (WindowId(3), PaneId(1))])
    );
    // Reattach: tmux's active pane again.
    seed_focus(&mut focused, &[win(0, Some(2))], true);
    assert_eq!(focused[&WindowId(0)], PaneId(2));
}

#[test]
fn closing_node_removes_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Xorp").join("settings.json");
    let mut s = settings::Settings::default();
    s.push_recent("pve3");
    s.save(&path).unwrap();

    let ssh = |h: &str| settings::OpenNode::Ssh(h.to_string());
    let mut open = vec![ssh("pve1"), ssh("pve2"), ssh("pve3")];
    save_open_nodes(&path, &open);
    assert_eq!(settings::Settings::load(&path).unwrap().open_nodes, open);

    // ⌘W on pve2's tab: the list follows the nodes left, in tab order.
    open.remove(1);
    save_open_nodes(&path, &open);
    let loaded = settings::Settings::load(&path).unwrap();
    assert_eq!(loaded.open_nodes, vec![ssh("pve1"), ssh("pve3")]);
    assert_eq!(
        loaded.recent_hosts,
        vec!["pve3".to_string()],
        "the rest is kept"
    );

    // The last one closed: nothing to restore.
    save_open_nodes(&path, &[]);
    assert!(
        settings::Settings::load(&path)
            .unwrap()
            .open_nodes
            .is_empty()
    );
}

/// A dock follows the pointer away from the centre: right for the left
/// dock, left for the right one, up for the bottom one. Clamping is the
/// layout's.
#[test]
fn dragged_size_follows_the_pointer() {
    let d = |x: f32, y: f32| point(x, y);
    assert_eq!(dragged_size(DockSide::Left, 260., d(40.4, 9.)), 300.);
    assert_eq!(dragged_size(DockSide::Left, 260., d(-30., 0.)), 230.);
    assert_eq!(dragged_size(DockSide::Right, 300., d(-50., 0.)), 350.);
    assert_eq!(dragged_size(DockSide::Bottom, 400., d(70., -100.)), 500.);
    assert_eq!(dragged_size(DockSide::Left, 260., d(f32::NAN, 0.)), 260.);
    // No travel along the axis: a fractional size stays as it is.
    assert_eq!(dragged_size(DockSide::Bottom, 407.2, d(30., 0.)), 407.2);
}

/// Icons sit on their panel's dock's side: left-dock panels on the left;
/// right-dock, then bottom-dock, panels on the right. Unavailable panels
/// have none.
#[test]
fn status_sides_follow_docks() {
    let all = |_: PanelId| true;
    let mut layout = crate::dock::DockLayout::default();
    assert_eq!(
        status_sides(&layout, all),
        (
            vec![PanelId::Resources],
            vec![PanelId::Terminal, PanelId::Tasks]
        )
    );
    layout.move_panel(PanelId::Tasks, DockSide::Right);
    assert_eq!(
        status_sides(&layout, all).1,
        vec![PanelId::Tasks, PanelId::Terminal]
    );
    let (left, right) = status_sides(&layout, |p| p != PanelId::Resources);
    assert!(left.is_empty());
    assert_eq!(right, vec![PanelId::Tasks, PanelId::Terminal]);
}

#[test]
fn panel_icons_and_names() {
    use crate::icons::Icon;
    assert_eq!(panel_icon(PanelId::Resources), Icon::PanelLeft);
    assert_eq!(panel_icon(PanelId::Terminal), Icon::Terminal);
    assert_eq!(panel_icon(PanelId::Tasks), Icon::ListChecks);
    assert_eq!(panel_name(PanelId::Resources), "Resources");
    assert_eq!(panel_name(PanelId::Terminal), "Terminal");
    assert_eq!(panel_name(PanelId::Tasks), "Tasks");
}

#[test]
fn corrupt_file_is_not_overwritten_by_open_nodes_save() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    std::fs::write(&path, b"{ not json").unwrap();
    save_open_nodes(&path, &[settings::OpenNode::Ssh("pve1".into())]);
    assert_eq!(std::fs::read(&path).unwrap(), b"{ not json");
}

/// The workspace's wiring, over a temporary settings file and memory
/// secrets: never the user's settings or Keychain. Servers have no secret,
/// so they never connect; tree nodes get addresses that don't parse, so
/// opening one fails at once without touching the network.
mod workspace_tests {
    use std::collections::BTreeMap;

    use gpui::{TestAppContext, VisualTestContext, WindowHandle};
    use proxmox_api::{ClusterNode, MemorySecrets, SecretStore, Upid};

    use super::*;
    use crate::dock::{DockSide, PanelId};
    use crate::keymap::{DockBottom, DockLeft, DockRight};
    use crate::session::Connector;
    use crate::settings::{LayoutSettings, OpenNode, Settings, ThemeMode, ThemeSetting};
    use crate::theme::global::{self as theme_global, ThemeState};
    use crate::theme::registry::{Catalog, ThemeDirs, scan};
    use crate::theme::resolve::{Appearance, Theme};
    use proxmox_api::Timeframe;

    /// No address can be resolved from it: an open fails before any I/O.
    const NO_SUCH_ADDRESS: &str = "pve2:not-a-port";

    fn lab() -> ServerConfig {
        ServerConfig {
            id: "s1".into(),
            label: "Lab".into(),
            host: "pve.invalid".into(),
            port: 8006,
            token_id: "root@pam!xorp".into(),
            cert_sha256: None,
            cert_system_trusted: false,
            node_overrides: BTreeMap::new(),
            guests: Default::default(),
        }
    }

    struct Env {
        _dir: tempfile::TempDir,
        path: PathBuf,
        window: WindowHandle<Workspace>,
        ws: Entity<Workspace>,
    }

    /// A workspace over `settings`, saved to a temporary file first. SSH
    /// goes to a temporary known_hosts, and every connect fails at once.
    fn open(settings: Settings, cx: &mut TestAppContext) -> Env {
        let dir = tempfile::tempdir().unwrap();
        let connector: Connector = Arc::new(|_, _| {
            Box::pin(async { Err(xorp_ssh::SshError::Protocol("no network in tests".into())) })
        });
        let ssh = SshEnv::new(dir.path().join("known_hosts"), None, connector);
        open_with(settings, dir, ssh, cx)
    }

    /// [`open`] with `ssh` as the SSH environment; files go in `dir`.
    fn open_with(
        settings: Settings,
        dir: tempfile::TempDir,
        ssh: SshEnv,
        cx: &mut TestAppContext,
    ) -> Env {
        cx.update(crate::keymap::bind_keys);
        let path = dir.path().join("settings.json");
        settings.save(&path).unwrap();
        let store: Arc<dyn SecretStore> = Arc::new(MemorySecrets::new());
        let env_path = Some(path.clone());
        let window =
            cx.add_window(|window, cx| Workspace::with_env(env_path, store, ssh, window, cx));
        let ws = window.root(cx).unwrap();
        // Active, as the app's window is: focus events fire only then.
        window
            .update(cx, |_, window, _| window.activate_window())
            .unwrap();
        cx.run_until_parked();
        Env {
            _dir: dir,
            path,
            window,
            ws,
        }
    }

    fn with_lab(open_nodes: &[OpenNode]) -> Settings {
        let mut settings = Settings::default();
        settings.upsert_server(lab());
        settings.set_open_nodes(open_nodes);
        settings
    }

    fn tree(node: &str) -> OpenNode {
        OpenNode::Tree {
            server: "s1".into(),
            node: node.into(),
        }
    }

    fn cluster_node(name: &str, ip: &str) -> ClusterNode {
        ClusterNode {
            name: name.into(),
            ip: Some(ip.into()),
            local: false,
            online: true,
        }
    }

    fn servers(env: &Env, cx: &mut TestAppContext) -> Entity<Servers> {
        env.ws.read_with(cx, |ws, _| ws.servers.clone())
    }

    /// Each node's origin, state and host, in order.
    fn nodes(env: &Env, cx: &mut TestAppContext) -> Vec<(NodeOrigin, NodeState, String)> {
        env.ws.read_with(cx, |ws, cx| {
            ws.nodes
                .iter()
                .map(|e| {
                    let n = e.node.read(cx);
                    (n.origin.clone(), n.state.clone(), n.host.clone())
                })
                .collect()
        })
    }

    fn tree_origin(node: &str) -> NodeOrigin {
        NodeOrigin::Tree {
            server: "s1".into(),
            node: node.into(),
        }
    }

    #[test]
    fn a_restored_tree_node_waits_then_opens() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[tree("pve2")]), &mut cx);
        let restored = nodes(&env, &mut cx);
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].0, tree_origin("pve2"));
        assert!(
            matches!(&restored[0].1, NodeState::Waiting { reason } if reason.contains("Lab")),
            "{restored:?}"
        );

        servers(&env, &mut cx).update(&mut cx, |s, cx| {
            s.set_nodes_for_test("s1", vec![cluster_node("pve2", NO_SUCH_ADDRESS)], cx)
        });
        cx.run_until_parked();
        let opened = nodes(&env, &mut cx);
        assert_eq!(opened[0].0, tree_origin("pve2"));
        assert_eq!(opened[0].2, NO_SUCH_ADDRESS, "opened at its address");
        assert!(!matches!(opened[0].1, NodeState::Waiting { .. }));
        // Still saved as the tree node.
        let saved = Settings::load(&env.path).unwrap();
        assert_eq!(saved.open_nodes, vec![tree("pve2")]);
    }

    /// A node restored on launch meets a changed host key: it stays
    /// disconnected, says to reconnect, and nothing prompts or writes.
    #[test]
    fn restored_node_never_prompts_on_changed_key() {
        const OLD: &str =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAICU6C8ZV+/jYFUTdXVoG7KBf4RB5jzH0apaw52DN3wC6";
        const NEW: &str =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl";
        let mut cx = TestAppContext::single();
        let dir = tempfile::tempdir().unwrap();
        let known_hosts = dir.path().join("known_hosts");
        let contents = format!("pve1 {OLD}\n");
        std::fs::write(&known_hosts, &contents).unwrap();
        let connector: Connector = Arc::new(|_, _| {
            let new = xorp_ssh::PublicKey::from_openssh(NEW).unwrap();
            let old = xorp_ssh::PublicKey::from_openssh(OLD).unwrap();
            Box::pin(async move {
                Err(xorp_ssh::SshError::HostKeyChanged {
                    known_fingerprint: xorp_ssh::fingerprint(&old),
                    presented_fingerprint: xorp_ssh::fingerprint(&new),
                    line: 1,
                    key: Box::new(new),
                    key_type: "ssh-ed25519".into(),
                })
            })
        });
        let ssh = SshEnv::new(known_hosts.clone(), None, connector);
        let mut settings = Settings::default();
        settings.set_open_nodes(&[OpenNode::Ssh("pve1".into())]);
        let env = open_with(settings, dir, ssh, &mut cx);

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let reason = loop {
            cx.run_until_parked();
            if let NodeState::Disconnected { reason } = &nodes(&env, &mut cx)[0].1 {
                break reason.clone();
            }
            assert!(std::time::Instant::now() < deadline, "never disconnected");
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert_eq!(
            reason,
            "The host key for pve1 has changed. Reconnect to review the new key."
        );
        let (needs_trust, overlay) = env.ws.read_with(&cx, |ws, cx| {
            (
                ws.nodes[0].node.read(cx).needs_trust(),
                ws.overlay.is_some(),
            )
        });
        assert!(needs_trust, "Reconnect goes through the connect view");
        assert!(!overlay, "no prompt for a restored node");
        assert_eq!(std::fs::read_to_string(&known_hosts).unwrap(), contents);
    }

    #[test]
    fn reset_drops_start_waits() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        env.ws.update(&mut cx, |ws, _| {
            ws.start_waits.push(StartWait {
                server: "s1".into(),
                node: "pve2".into(),
                container: Container {
                    vmid: 102,
                    status: "stopped".into(),
                    name: "db".into(),
                },
                upid: None,
            })
        });
        servers(&env, &mut cx).update(&mut cx, |s, cx| {
            s.emit_for_test(ServersEvent::Reset("other".into()), cx)
        });
        assert_eq!(env.ws.read_with(&cx, |ws, _| ws.start_waits.len()), 1);
        servers(&env, &mut cx).update(&mut cx, |s, cx| {
            s.emit_for_test(ServersEvent::Reset("s1".into()), cx)
        });
        assert!(env.ws.read_with(&cx, |ws, _| ws.start_waits.is_empty()));
    }

    /// Remove keeps a tree tab with a shell as an SSH node at its address
    /// and closes one still waiting.
    #[test]
    fn remove_converts_a_live_tree_tab_and_closes_a_waiting_one() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[tree("pve1"), tree("pve2")]), &mut cx);
        // pve2 opens at its address; pve1, not listed, has none and waits.
        servers(&env, &mut cx).update(&mut cx, |s, cx| {
            s.set_nodes_for_test("s1", vec![cluster_node("pve2", NO_SUCH_ADDRESS)], cx)
        });
        cx.run_until_parked();
        let before = nodes(&env, &mut cx);
        assert!(matches!(before[0].1, NodeState::Waiting { .. }));
        assert!(!matches!(before[1].1, NodeState::Waiting { .. }));

        env.window
            .update(&mut cx, |ws, window, cx| ws.remove_server("s1", window, cx))
            .unwrap();
        cx.run_until_parked();
        let after = nodes(&env, &mut cx);
        assert_eq!(after.len(), 1, "{after:?}");
        assert_eq!(
            after[0].0,
            NodeOrigin::Ssh {
                host: NO_SUCH_ADDRESS.into()
            }
        );
        let saved = Settings::load(&env.path).unwrap();
        assert!(saved.servers.is_empty());
        assert_eq!(
            saved.open_nodes,
            vec![OpenNode::Ssh(NO_SUCH_ADDRESS.into())]
        );
    }

    /// ⌘0 shows and focuses the sidebar, Esc there focuses the centre, ⌘B
    /// hides it (saved) and ⌘0 brings it back (saved).
    #[test]
    fn sidebar_focus_keys() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let sidebar_focused = |vcx: &mut VisualTestContext| {
            env.window
                .update(vcx, |ws, window, cx| {
                    ws.sidebar.focus_handle(cx).contains_focused(window, cx)
                })
                .unwrap()
        };
        // Launch with no session: Resources has focus.
        assert!(sidebar_focused(&mut vcx));

        vcx.simulate_keystrokes("cmd-0");
        assert!(sidebar_focused(&mut vcx));
        vcx.simulate_keystrokes("escape");
        assert!(!sidebar_focused(&mut vcx));
        let centre_focused = env
            .window
            .update(&mut vcx, |ws, window, cx| {
                ws.centre_target(cx).is_focused(window)
            })
            .unwrap();
        assert!(centre_focused, "Esc in Resources: the centre");

        vcx.simulate_keystrokes("cmd-0 cmd-b");
        assert!(!sidebar_focused(&mut vcx));
        assert!(!env.ws.read_with(&vcx, |ws, _| ws.sidebar_shown()));
        assert!(!saved_layout(&env).left.visible);

        vcx.simulate_keystrokes("cmd-0");
        assert!(sidebar_focused(&mut vcx));
        assert!(saved_layout(&env).left.visible);
    }

    fn saved_layout(env: &Env) -> LayoutSettings {
        Settings::load(&env.path).unwrap().layout
    }

    fn dock_visible(env: &Env, side: DockSide, vcx: &mut VisualTestContext) -> bool {
        env.ws.read_with(vcx, |ws, _| ws.layout.dock(side).visible)
    }

    /// ⌘B hides the dock holding Resources and shows it again, saving
    /// each time.
    #[test]
    fn cmd_b_toggles_resources_dock_and_saves() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        assert!(dock_visible(&env, DockSide::Left, &mut vcx));

        vcx.simulate_keystrokes("cmd-b");
        assert!(!dock_visible(&env, DockSide::Left, &mut vcx));
        assert!(!saved_layout(&env).left.visible);

        vcx.simulate_keystrokes("cmd-b");
        assert!(dock_visible(&env, DockSide::Left, &mut vcx));
        assert!(saved_layout(&env).left.visible);
    }

    /// Moved to the right dock, Resources takes ⌘B with it; the emptied
    /// left dock stays hidden.
    #[test]
    fn cmd_b_follows_resources_when_moved() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        env.window
            .update(&mut vcx, |ws, _, cx| {
                ws.move_panel(PanelId::Resources, DockSide::Right, cx)
            })
            .unwrap();
        assert!(dock_visible(&env, DockSide::Right, &mut vcx));
        assert!(!dock_visible(&env, DockSide::Left, &mut vcx));
        assert_eq!(saved_layout(&env).right.panels, vec![PanelId::Resources]);

        vcx.simulate_keystrokes("cmd-b");
        assert!(!dock_visible(&env, DockSide::Right, &mut vcx));
        assert!(!dock_visible(&env, DockSide::Left, &mut vcx));
        assert!(!saved_layout(&env).right.visible);

        vcx.simulate_keystrokes("cmd-b");
        assert!(dock_visible(&env, DockSide::Right, &mut vcx));
        assert!(!dock_visible(&env, DockSide::Left, &mut vcx));
        assert!(env.ws.read_with(&vcx, |ws, _| ws.sidebar_shown()));
    }

    /// The panel menu's Dock right moves Tasks to the right dock, shows
    /// it and saves; the current dock's item does nothing.
    #[test]
    fn panel_menu_moves_tasks_right() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        env.window
            .update(&mut vcx, |ws, window, cx| {
                ws.open_panel_menu(PanelId::Tasks, px(400.), window, cx)
            })
            .unwrap();
        vcx.run_until_parked();
        let items = env.ws.read_with(&vcx, |ws, cx| {
            ws.panel_menu.as_ref().map(|m| m.view.read(cx).items())
        });
        assert_eq!(
            items,
            Some(vec![
                (DockSide::Left, true),
                (DockSide::Right, true),
                (DockSide::Bottom, false)
            ])
        );

        vcx.dispatch_action(DockBottom);
        assert!(env.ws.read_with(&vcx, |ws, _| ws.panel_menu.is_some()));
        assert_eq!(
            env.ws
                .read_with(&vcx, |ws, _| ws.layout.dock_of(PanelId::Tasks)),
            DockSide::Bottom
        );

        vcx.dispatch_action(DockRight);
        env.ws.read_with(&vcx, |ws, _| {
            assert!(ws.panel_menu.is_none());
            assert_eq!(ws.layout.dock_of(PanelId::Tasks), DockSide::Right);
            assert!(ws.layout.dock(DockSide::Right).visible);
        });
        let saved = saved_layout(&env);
        assert_eq!(saved.right.panels, vec![PanelId::Tasks]);
        assert!(saved.right.visible);
        assert_eq!(saved.bottom.panels, vec![PanelId::Terminal]);
    }

    /// ⌘⇧N with the panel menu open opens the add-server form and closes
    /// the menu: one overlay at a time.
    #[test]
    fn another_overlay_closes_the_panel_menu() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        env.window
            .update(&mut vcx, |ws, window, cx| {
                ws.open_panel_menu(PanelId::Tasks, px(400.), window, cx)
            })
            .unwrap();
        vcx.run_until_parked();
        assert!(env.ws.read_with(&vcx, |ws, _| ws.panel_menu.is_some()));

        vcx.simulate_keystrokes("cmd-shift-n");
        env.ws.read_with(&vcx, |ws, _| {
            assert!(matches!(ws.overlay, Some(Overlay::AddServer { .. })));
            assert!(ws.panel_menu.is_none(), "only one open");
        });
    }

    /// Activating another panel in the same dock shows it and gives it
    /// focus.
    #[test]
    fn activate_panel_focuses_the_shown_panel() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        env.window
            .update(&mut vcx, |ws, window, cx| {
                ws.move_panel(PanelId::Tasks, DockSide::Left, cx);
                ws.sidebar.focus_handle(cx).focus(window, cx);
                ws.activate_panel(PanelId::Tasks, window, cx);
            })
            .unwrap();
        let (shown, focused) = env
            .window
            .update(&mut vcx, |ws, window, cx| {
                (
                    ws.panel_shown(PanelId::Tasks),
                    ws.tasks_panel.focus_handle(cx).contains_focused(window, cx),
                )
            })
            .unwrap();
        assert!(shown);
        assert!(focused);
    }

    /// A press and release on a resize handle without moving saves
    /// nothing.
    #[test]
    fn handle_click_without_resize_does_not_save() {
        use gpui::Modifiers;

        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let bytes = std::fs::read(&env.path).unwrap();
        std::fs::remove_file(&env.path).unwrap();
        let at = point(px(260.), px(100.));
        vcx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
        assert!(env.ws.read_with(&vcx, |ws, _| ws.dock_drag.is_some()));
        vcx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
        assert!(env.ws.read_with(&vcx, |ws, _| ws.dock_drag.is_none()));
        // The bottom dock, at its default size.
        let (height, size) = env
            .window
            .update(&mut vcx, |ws, window, _| {
                let h = ws.frame_height(window);
                (h, ws.layout.size(DockSide::Bottom, h))
            })
            .unwrap();
        let at = point(px(600.), px(TITLE_BAR_HEIGHT + height - size));
        vcx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
        assert!(env.ws.read_with(&vcx, |ws, _| ws.dock_drag.is_some()));
        vcx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
        assert!(env.ws.read_with(&vcx, |ws, _| ws.dock_drag.is_none()));
        assert_eq!(
            env.ws
                .read_with(&vcx, |ws, _| ws.layout.dock(DockSide::Bottom).size),
            None,
            "still the default"
        );
        assert!(!env.path.exists(), "nothing was written");
        std::fs::write(&env.path, bytes).unwrap();
    }

    /// The Tasks badge counts the tasks Xorp started that still run, not
    /// the cluster's others.
    #[test]
    fn tasks_badge_counts_only_xorp_tasks() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let count = |cx: &mut TestAppContext| {
            env.ws
                .read_with(cx, |ws, cx| ws.tasks_panel.read(cx).running_count())
        };
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        vcx.run_until_parked();
        assert_eq!(count(&mut cx), 0);
        assert!(vcx.debug_bounds("status-tasks-badge").is_none());

        let upid = |n: u32| {
            Upid(format!(
                "UPID:pve1:0000{n}:00000000:6000000{n}:qmstart:10{n}:root@pam!xorp:"
            ))
        };
        let other = proxmox_api::TaskSummary {
            upid: Upid("UPID:pve1:00000009:00000000:60000009:vzdump::root@pam:".into()),
            node: "pve1".into(),
            kind: "vzdump".into(),
            id: None,
            user: "root@pam".into(),
            starttime: 0x6000_0009,
            endtime: None,
            status: None,
        };
        servers(&env, &mut cx).update(&mut cx, |s, cx| {
            s.set_tasks_for_test("s1", vec![other], cx);
            s.edit_state_for_test(
                "s1",
                |st| {
                    for n in 1..=2 {
                        st.track(
                            "pve1",
                            upid(n),
                            Some(100 + n),
                            std::time::SystemTime::now(),
                            Instant::now(),
                        );
                    }
                },
                cx,
            );
        });
        cx.run_until_parked();
        assert_eq!(count(&mut cx), 2, "the vzdump is not Xorp's");
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("status-tasks-badge").is_some());
        // The badge's text is the count.
        assert!(vcx.debug_bounds("status-tasks-count-2").is_some());
    }

    /// ⌘J hides and shows the bottom dock (Terminal, its active panel),
    /// saving each time; hiding it with focus inside gives focus back.
    #[test]
    fn cmd_j_toggles_bottom_dock() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        assert!(dock_visible(&env, DockSide::Bottom, &mut vcx));
        env.ws.read_with(&vcx, |ws, _| {
            assert!(ws.panel_shown(PanelId::Terminal));
            assert!(!ws.panel_shown(PanelId::Tasks));
        });
        let terminal_focused = |vcx: &mut VisualTestContext| {
            env.window
                .update(vcx, |ws, window, cx| {
                    ws.terminal_focus.contains_focused(window, cx)
                })
                .unwrap()
        };
        // Launch with no session focuses Resources; ⌃` the empty panel.
        assert!(!terminal_focused(&mut vcx));
        vcx.simulate_keystrokes("ctrl-`");
        assert!(terminal_focused(&mut vcx), "the empty panel has focus");

        vcx.simulate_keystrokes("cmd-j");
        assert!(!dock_visible(&env, DockSide::Bottom, &mut vcx));
        assert!(
            !env.ws
                .read_with(&vcx, |ws, _| ws.panel_shown(PanelId::Terminal))
        );
        assert!(!saved_layout(&env).bottom.visible);
        assert!(!terminal_focused(&mut vcx), "focus left the hidden dock");

        vcx.simulate_keystrokes("cmd-j");
        assert!(dock_visible(&env, DockSide::Bottom, &mut vcx));
        assert!(saved_layout(&env).bottom.visible);
    }

    /// ⌘⌥B does nothing while the right dock is empty, then hides and
    /// shows it once it holds a panel, saving.
    #[test]
    fn cmd_alt_b_toggles_right_dock() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        vcx.simulate_keystrokes("cmd-alt-b");
        assert!(!dock_visible(&env, DockSide::Right, &mut vcx));

        env.window
            .update(&mut vcx, |ws, _, cx| {
                ws.move_panel(PanelId::Tasks, DockSide::Right, cx)
            })
            .unwrap();
        assert!(dock_visible(&env, DockSide::Right, &mut vcx));
        vcx.simulate_keystrokes("cmd-alt-b");
        assert!(!dock_visible(&env, DockSide::Right, &mut vcx));
        assert!(!saved_layout(&env).right.visible);
    }

    fn viewport_height(env: &Env, vcx: &mut VisualTestContext) -> f32 {
        env.window
            .update(vcx, |_, window, _| f32::from(window.viewport_size().height))
            .unwrap()
    }

    /// The docks' frame: the window between the title and status bars.
    fn frame_height(env: &Env, vcx: &mut VisualTestContext) -> f32 {
        env.window
            .update(vcx, |ws, window, _| ws.frame_height(window))
            .unwrap()
    }

    /// ⌘⇧Esc: the bottom dock fills the window and the centre and side docks
    /// are not drawn; ⌘⇧Esc again restores the saved size. The flag is saved.
    #[test]
    fn maximize_bottom_fills_window_and_restores() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let mut tmux = fake_node(&env, &mut vcx);
        tmux.settle(&mut vcx);
        let h = frame_height(&env, &mut vcx);
        let normal = vcx.debug_bounds("dock-bottom").expect("bottom drawn");
        assert!(f32::from(normal.size.height) < h);
        assert!(vcx.debug_bounds("centre").is_some());
        assert!(vcx.debug_bounds("dock-left").is_some());
        let saved_size = env
            .ws
            .read_with(&vcx, |ws, _| ws.layout.dock(DockSide::Bottom).size);

        vcx.simulate_keystrokes("cmd-shift-escape");
        tmux.settle(&mut vcx);
        let full = vcx.debug_bounds("dock-bottom").expect("bottom drawn");
        assert_eq!(f32::from(full.size.height), h);
        assert_eq!(
            f32::from(full.size.width),
            f32::from(vcx.update(|w, _| w.viewport_size().width))
        );
        assert!(vcx.debug_bounds("centre").is_none(), "centre not drawn");
        assert!(vcx.debug_bounds("dock-left").is_none(), "left not drawn");
        assert!(saved_layout(&env).bottom_maximized);

        vcx.simulate_keystrokes("cmd-shift-escape");
        tmux.settle(&mut vcx);
        let back = vcx.debug_bounds("dock-bottom").expect("bottom drawn");
        assert_eq!(back.size.height, normal.size.height);
        assert!(vcx.debug_bounds("centre").is_some());
        assert!(vcx.debug_bounds("dock-left").is_some());
        assert!(!saved_layout(&env).bottom_maximized);
        assert_eq!(
            env.ws
                .read_with(&vcx, |ws, _| ws.layout.dock(DockSide::Bottom).size),
            saved_size,
            "the saved size is untouched"
        );
    }

    /// tmux hears exactly one resize going in and one coming out.
    #[test]
    fn maximize_resizes_tmux_once_each_way() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let mut tmux = fake_node(&env, &mut vcx);
        tmux.settle(&mut vcx);
        size_calls(&env, &mut vcx);

        vcx.simulate_keystrokes("cmd-shift-escape");
        let written = tmux.settle(&mut vcx);
        let big = env.ws.read_with(&vcx, |ws, _| ws.content_size).unwrap();
        assert_eq!(size_calls(&env, &mut vcx), vec![big], "{written:?}");
        assert_eq!(resizes(&written).len(), 1, "{written:?}");

        vcx.simulate_keystrokes("cmd-shift-escape");
        let written = tmux.settle(&mut vcx);
        let small = env.ws.read_with(&vcx, |ws, _| ws.content_size).unwrap();
        assert_ne!(big, small);
        assert_eq!(size_calls(&env, &mut vcx), vec![small], "{written:?}");
        assert_eq!(resizes(&written).len(), 1, "{written:?}");
        assert_eq!(state_of_entity(&env, &mut vcx), NodeState::Attached);
    }

    /// Maximizing shows a hidden bottom dock; hiding it again clears the
    /// flag. Focus in the centre or a side dock moves to the bottom dock's
    /// panel. An empty bottom dock ignores the key.
    #[test]
    fn maximize_shows_hidden_dock_moves_focus_and_clears_on_hide() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        vcx.simulate_keystrokes("cmd-j");
        assert!(!dock_visible(&env, DockSide::Bottom, &mut vcx));
        vcx.simulate_keystrokes("cmd-0");
        assert!(sidebar_has_focus(&env, &mut vcx));

        vcx.simulate_keystrokes("cmd-shift-escape");
        assert!(dock_visible(&env, DockSide::Bottom, &mut vcx));
        assert!(env.ws.read_with(&vcx, |ws, _| ws.layout.bottom_maximized()));
        assert!(!sidebar_has_focus(&env, &mut vcx), "not on a hidden panel");
        let in_terminal = env
            .window
            .update(&mut vcx, |ws, window, cx| {
                ws.terminal_focus.contains_focused(window, cx)
            })
            .unwrap();
        assert!(in_terminal, "the bottom dock's panel has focus");

        vcx.simulate_keystrokes("cmd-j");
        assert!(!dock_visible(&env, DockSide::Bottom, &mut vcx));
        assert!(!env.ws.read_with(&vcx, |ws, _| ws.layout.bottom_maximized()));
        assert!(!saved_layout(&env).bottom_maximized);

        env.window
            .update(&mut vcx, |ws, _, cx| {
                ws.move_panel(PanelId::Terminal, DockSide::Left, cx);
                ws.move_panel(PanelId::Tasks, DockSide::Left, cx);
            })
            .unwrap();
        vcx.simulate_keystrokes("cmd-shift-escape");
        assert!(!env.ws.read_with(&vcx, |ws, _| ws.layout.bottom_maximized()));
        assert!(!dock_visible(&env, DockSide::Bottom, &mut vcx));
    }

    /// While maximized, the panel menu's moves still work; moving the only
    /// panel out of the bottom dock ends the maximize.
    #[test]
    fn maximized_panel_menu_moves_work() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        vcx.simulate_keystrokes("cmd-shift-escape");
        assert!(env.ws.read_with(&vcx, |ws, _| ws.layout.bottom_maximized()));

        env.window
            .update(&mut vcx, |ws, window, cx| {
                ws.open_panel_menu(PanelId::Tasks, px(400.), window, cx)
            })
            .unwrap();
        vcx.run_until_parked();
        vcx.dispatch_action(DockRight);
        vcx.run_until_parked();
        assert_eq!(
            env.ws
                .read_with(&vcx, |ws, _| ws.layout.dock_of(PanelId::Tasks)),
            DockSide::Right
        );
        assert!(
            !env.ws.read_with(&vcx, |ws, _| ws.layout.bottom_maximized()),
            "Tasks is drawn on the right"
        );
        assert!(
            env.ws
                .read_with(&vcx, |ws, _| ws.panel_shown(PanelId::Tasks))
        );
        vcx.simulate_keystrokes("cmd-shift-escape");
        assert!(env.ws.read_with(&vcx, |ws, _| ws.layout.bottom_maximized()));

        env.window
            .update(&mut vcx, |ws, window, cx| {
                ws.open_panel_menu(PanelId::Terminal, px(400.), window, cx)
            })
            .unwrap();
        vcx.run_until_parked();
        vcx.dispatch_action(DockLeft);
        vcx.run_until_parked();
        env.ws.read_with(&vcx, |ws, _| {
            assert_eq!(ws.layout.dock_of(PanelId::Terminal), DockSide::Left);
            assert!(!ws.layout.bottom_maximized());
            assert!(!saved_layout(&env).bottom_maximized);
        });
    }

    /// ⌘⌥B with an empty right dock changes nothing: no save, no resize.
    #[test]
    fn right_dock_toggle_noop_when_empty() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let mut tmux = fake_node(&env, &mut vcx);
        tmux.settle(&mut vcx);
        size_calls(&env, &mut vcx);
        let saves = |vcx: &VisualTestContext| env.ws.read_with(vcx, |ws, _| ws.layout_saves.get());
        let before = (
            saves(&vcx),
            env.ws.read_with(&vcx, |ws, _| ws.layout.clone()),
        );

        vcx.simulate_keystrokes("cmd-alt-b");
        let written = tmux.settle(&mut vcx);
        assert_eq!(saves(&vcx), before.0, "nothing saved");
        assert_eq!(env.ws.read_with(&vcx, |ws, _| ws.layout.clone()), before.1);
        assert_eq!(size_calls(&env, &mut vcx), vec![]);
        assert_eq!(resizes(&written), Vec::<String>::new());
    }

    /// A saved layout (Tasks on the right, Bottom at 300, Left hidden) is
    /// applied on launch.
    #[test]
    fn layout_restores_on_launch() {
        let mut settings = with_lab(&[]);
        settings.layout.left.visible = false;
        settings.layout.right = crate::settings::DockSettings {
            panels: vec![PanelId::Tasks],
            active: Some(PanelId::Tasks),
            size: Some(280),
            visible: true,
        };
        settings.layout.bottom = crate::settings::DockSettings {
            panels: vec![PanelId::Terminal],
            active: Some(PanelId::Terminal),
            size: Some(300),
            visible: true,
        };
        let mut cx = TestAppContext::single();
        let env = open(settings, &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        env.ws.read_with(&vcx, |ws, _| {
            assert_eq!(ws.shown_panel(DockSide::Right), Some(PanelId::Tasks));
            assert_eq!(ws.shown_panel(DockSide::Bottom), Some(PanelId::Terminal));
            assert_eq!(ws.shown_panel(DockSide::Left), None);
            assert!(!ws.sidebar_shown());
        });
        let h = frame_height(&env, &mut vcx);
        assert_eq!(
            env.ws
                .read_with(&vcx, |ws, _| ws.layout.size(DockSide::Bottom, h)),
            300.
        );
        let bottom = vcx.debug_bounds("dock-bottom").expect("bottom drawn");
        assert_eq!(f32::from(bottom.size.height), 300.);
        assert!(vcx.debug_bounds("dock-right").is_some());
        assert!(vcx.debug_bounds("dock-left").is_none());
    }

    /// A saved maximize is applied on launch too.
    #[test]
    fn maximized_restores_on_launch() {
        let mut settings = with_lab(&[]);
        settings.layout.bottom_maximized = true;
        let mut cx = TestAppContext::single();
        let env = open(settings, &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let h = frame_height(&env, &mut vcx);
        let bottom = vcx.debug_bounds("dock-bottom").expect("bottom drawn");
        assert_eq!(f32::from(bottom.size.height), h);
        assert!(vcx.debug_bounds("centre").is_none());
    }

    /// With no server there is nothing in the docks to draw.
    #[test]
    fn no_docks_without_a_server() {
        let mut cx = TestAppContext::single();
        let env = open(Settings::default(), &mut cx);
        let drawn = env
            .window
            .update(&mut cx, |ws, window, cx| {
                DockSide::ALL.map(|side| ws.render_dock(side, window, cx).is_some())
            })
            .unwrap();
        assert_eq!(drawn, [false; 3]);
        let env = open(with_lab(&[]), &mut cx);
        let drawn = env
            .window
            .update(&mut cx, |ws, window, cx| {
                DockSide::ALL.map(|side| ws.render_dock(side, window, cx).is_some())
            })
            .unwrap();
        assert_eq!(drawn, [true, false, true]);
    }

    fn start_wait(env: &Env, upid: &Upid, cx: &mut TestAppContext) {
        env.ws.update(cx, |ws, _| {
            ws.start_waits.push(StartWait {
                server: "s1".into(),
                node: "pve1".into(),
                container: Container {
                    vmid: 102,
                    status: "stopped".into(),
                    name: "db".into(),
                },
                upid: Some(upid.clone()),
            })
        });
    }

    fn finished(env: &Env, upid: &Upid, outcome: TaskOutcome, cx: &mut TestAppContext) {
        servers(env, cx).update(cx, |s, cx| {
            s.emit_for_test(
                ServersEvent::TaskFinished {
                    server: "s1".into(),
                    upid: upid.clone(),
                    outcome,
                },
                cx,
            )
        });
        cx.run_until_parked();
    }

    /// "Start and enter": the Start task ending OK opens the node's
    /// session with the container queued; one that failed opens nothing.
    #[test]
    fn start_and_enter_enters_on_its_task_finishing_ok() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let upid = Upid("UPID:pve1:00001234:00000000:00000000:vzstart:102:root@pam!xorp:".into());

        start_wait(&env, &upid, &mut cx);
        finished(&env, &upid, TaskOutcome::Failed("boom".into()), &mut cx);
        assert!(nodes(&env, &mut cx).is_empty());
        assert!(env.ws.read_with(&cx, |ws, _| ws.start_waits.is_empty()));

        start_wait(&env, &upid, &mut cx);
        finished(&env, &upid, TaskOutcome::Ok, &mut cx);
        let opened = nodes(&env, &mut cx);
        assert_eq!(opened.len(), 1);
        assert_eq!(opened[0].0, tree_origin("pve1"));
        // The server's nodes aren't known yet: it waits, the container
        // queued until it attaches.
        assert!(matches!(opened[0].1, NodeState::Waiting { .. }));
        let queued = env.ws.read_with(&cx, |ws, _| ws.nodes[0].queued.clone());
        assert_eq!(queued.iter().map(|c| c.vmid).collect::<Vec<_>>(), vec![102]);
        assert!(env.ws.read_with(&cx, |ws, _| ws.start_waits.is_empty()));
    }

    /// The action menu's Run, sent twice (a double press), runs once: the
    /// first closes the menu, and the second finds none.
    #[test]
    fn a_second_run_from_the_menu_is_dropped() {
        use crate::action_menu::ActionMenuEvent;

        // Answers nothing: the Start call stays in flight.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut config = lab();
        config.host = "127.0.0.1".into();
        config.port = listener.local_addr().unwrap().port();
        let mut settings = Settings::default();
        settings.upsert_server(config);
        let mut cx = TestAppContext::single();
        let env = open(settings, &mut cx);
        let servers = servers(&env, &mut cx);
        servers.update(&mut cx, |s, cx| {
            s.set_client_for_test("s1", cx);
            s.set_resources_for_test(
                "s1",
                vec![proxmox_api::Resource::Guest {
                    kind: proxmox_api::GuestKind::Lxc,
                    vmid: 102,
                    node: "pve1".into(),
                    name: Some("db".into()),
                    status: "stopped".into(),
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
                }],
                cx,
            );
        });
        let key = RowKey::Guest {
            server: "s1".into(),
            vmid: 102,
        };
        env.window
            .update(&mut cx, |ws, window, cx| {
                ws.open_menu(key, point(px(10.), px(10.)), window, cx)
            })
            .unwrap();
        let menu = env
            .ws
            .read_with(&cx, |ws, _| ws.menu.as_ref().map(|m| m.view.clone()))
            .expect("the menu is open");
        for _ in 0..2 {
            menu.update(&mut cx, |_, cx| {
                cx.emit(ActionMenuEvent::Run(MenuItem::StartAndEnter))
            });
        }
        env.ws.read_with(&cx, |ws, cx| {
            assert!(ws.menu.is_none());
            assert_eq!(ws.start_waits.len(), 1, "one Start");
            // A second Start would have been refused with a notice.
            assert_eq!(ws.notice, None);
            assert!(servers.read(cx).state("s1").unwrap().pending.contains(&102));
        });
        drop(listener);
    }

    /// Dragging a dock's inner edge resizes it as the pointer moves,
    /// within the limits, and saves the size only on release: the left
    /// dock's right edge, then the bottom dock's top edge.
    #[test]
    fn dock_drag_resizes_and_saves_on_release() {
        use gpui::Modifiers;

        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let size = |side: DockSide, vcx: &mut VisualTestContext| {
            env.window
                .update(vcx, |ws, window, _| {
                    let h = ws.frame_height(window);
                    ws.layout.size(side, h)
                })
                .unwrap()
        };
        let width = |vcx: &mut VisualTestContext| {
            let w = size(DockSide::Left, vcx);
            (
                w,
                env.ws.read_with(vcx, |ws, cx| ws.sidebar.read(cx).width()),
            )
        };
        let dragging =
            |vcx: &mut VisualTestContext| env.ws.read_with(vcx, |ws, _| ws.dock_drag.is_some());
        assert_eq!(width(&mut vcx), (260., px(260.)));
        let at = |x: f32| point(px(x), px(100.));
        let left = Some(MouseButton::Left);

        vcx.simulate_mouse_down(at(260.), MouseButton::Left, Modifiers::none());
        assert!(dragging(&mut vcx));
        vcx.simulate_mouse_move(at(330.), left, Modifiers::none());
        assert_eq!(width(&mut vcx), (330., px(330.)));
        assert_eq!(
            saved_layout(&env).left.size,
            Some(260),
            "not saved mid-drag"
        );
        vcx.simulate_mouse_move(at(5.), left, Modifiers::none());
        assert_eq!(width(&mut vcx).0, 160.);
        vcx.simulate_mouse_move(at(2000.), left, Modifiers::none());
        assert_eq!(width(&mut vcx).0, 600.);
        vcx.simulate_mouse_up(at(300.), MouseButton::Left, Modifiers::none());
        assert_eq!(width(&mut vcx), (300., px(300.)));
        assert!(!dragging(&mut vcx));
        assert_eq!(saved_layout(&env).left.size, Some(300));

        // A move after release changes nothing.
        vcx.simulate_mouse_move(at(400.), None, Modifiers::none());
        assert_eq!(width(&mut vcx).0, 300.);

        // The bottom dock's top edge, at 40% of the window's height.
        let height = env
            .window
            .update(&mut vcx, |ws, window, _| ws.frame_height(window))
            .unwrap();
        let start = size(DockSide::Bottom, &mut vcx);
        assert_eq!(start, (height * 0.4).clamp(120., height - 120.));
        let top = TITLE_BAR_HEIGHT + height - start;
        let at = |y: f32| point(px(600.), px(y));
        vcx.simulate_mouse_down(at(top), MouseButton::Left, Modifiers::none());
        assert!(dragging(&mut vcx));
        vcx.simulate_mouse_move(at(top - 50.), left, Modifiers::none());
        assert_eq!(size(DockSide::Bottom, &mut vcx), (start + 50.).round());
        assert_eq!(saved_layout(&env).bottom.size, None, "not saved mid-drag");
        vcx.simulate_mouse_move(at(TITLE_BAR_HEIGHT + height - 5.), left, Modifiers::none());
        assert_eq!(size(DockSide::Bottom, &mut vcx), 120.);
        vcx.simulate_mouse_up(at(top - 20.), MouseButton::Left, Modifiers::none());
        assert!(!dragging(&mut vcx));
        assert_eq!(size(DockSide::Bottom, &mut vcx), (start + 20.).round());
        assert_eq!(
            saved_layout(&env).bottom.size,
            Some((start + 20.).round() as u32)
        );
    }

    fn fingerprint(byte: u8) -> Fingerprint {
        vec![format!("{byte:02X}"); 32].join(":").parse().unwrap()
    }

    /// A refused certificate says so in a window notice, pointing where to
    /// go; the same problem again (a retry) isn't told twice until the
    /// server polls fine.
    #[test]
    fn a_certificate_problem_is_told_once() {
        let closed = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port()
        };
        let mut config = lab();
        config.host = "127.0.0.1".into();
        config.port = closed;
        let mut settings = Settings::default();
        settings.upsert_server(config);
        let mut cx = TestAppContext::single();
        let env = open(settings, &mut cx);
        let servers = servers(&env, &mut cx);
        let notice = |cx: &mut TestAppContext| env.ws.read_with(cx, |ws, _| ws.notice.clone());
        let clear = |cx: &mut TestAppContext| env.ws.update(cx, |ws, _| ws.notice = None);
        let mismatch = CertProblem::Mismatch {
            expected: fingerprint(0x11),
            presented: fingerprint(0x22),
        };
        let emit = |problem: &CertProblem, cx: &mut TestAppContext| {
            servers.update(cx, |s, cx| {
                s.emit_for_test(ServersEvent::CertProblem("s1".into(), problem.clone()), cx)
            })
        };

        emit(&mismatch, &mut cx);
        assert_eq!(
            notice(&mut cx).as_deref(),
            Some("Lab: certificate changed. Use Trust new certificate… in the server's menu.")
        );
        clear(&mut cx);
        emit(&mismatch, &mut cx);
        assert_eq!(notice(&mut cx), None, "the same problem isn't told again");

        let untrusted = CertProblem::Untrusted {
            presented: fingerprint(0x33),
        };
        emit(&untrusted, &mut cx);
        assert_eq!(
            notice(&mut cx).as_deref(),
            Some("Lab: certificate not trusted. Use Edit… in the server's menu to check it.")
        );
        clear(&mut cx);

        // Polling fine again: the next refusal is told.
        servers.update(&mut cx, |s, cx| {
            s.set_client_for_test("s1", cx);
            s.emit_for_test(ServersEvent::Changed("s1".into()), cx);
        });
        emit(&untrusted, &mut cx);
        assert!(notice(&mut cx).is_some());
    }

    /// A relabelled server's waiting tree nodes say its new name.
    #[test]
    fn waiting_text_follows_a_relabel() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[tree("pve2")]), &mut cx);
        let reason = |cx: &mut TestAppContext| match &nodes(&env, cx)[0].1 {
            NodeState::Waiting { reason } => reason.clone(),
            other => panic!("{other:?}"),
        };
        assert_eq!(reason(&mut cx), waiting_text("Lab"));
        let mut relabelled = lab();
        relabelled.label = "Lab 2".into();
        servers(&env, &mut cx).update(&mut cx, |s, cx| s.update(relabelled, None, cx));
        cx.run_until_parked();
        assert_eq!(reason(&mut cx), waiting_text("Lab 2"));
    }

    // ---- the overview ----

    fn guest_row(
        kind: proxmox_api::GuestKind,
        vmid: u32,
        name: &str,
        status: &str,
    ) -> proxmox_api::Resource {
        proxmox_api::Resource::Guest {
            kind,
            vmid,
            node: "pve1".into(),
            name: Some(name.into()),
            status: status.into(),
            template: vmid >= 9000,
            cpu: None,
            maxcpu: None,
            mem: None,
            maxmem: None,
            memhost: None,
            disk: None,
            maxdisk: None,
            netin: None,
            netout: None,
        }
    }

    /// Server `id`'s resources: a running container 101 "web", a stopped
    /// VM 102 "win" and a VM template 9000 "tmpl". Told as a change.
    fn set_guests(env: &Env, id: &str, cx: &mut TestAppContext) {
        use proxmox_api::GuestKind::{Lxc, Qemu};
        let resources = vec![
            guest_row(Lxc, 101, "web", "running"),
            guest_row(Qemu, 102, "win", "stopped"),
            guest_row(Qemu, 9000, "tmpl", "stopped"),
        ];
        servers(env, cx).update(cx, |s, cx| {
            s.set_resources_for_test(id, resources, cx);
            s.emit_for_test(ServersEvent::Changed(id.into()), cx);
        });
        cx.run_until_parked();
    }

    fn guest_key(vmid: u32) -> RowKey {
        RowKey::Guest {
            server: "s1".into(),
            vmid,
        }
    }

    // ---- the title bar ----

    /// The breadcrumb names the chosen row's path from its server down:
    /// the server's label, the node, the guest's row label.
    #[test]
    fn breadcrumb_names_the_selection_path() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_guests(&env, "s1", &mut cx);
        let crumb = |key: Option<&RowKey>, cx: &mut TestAppContext| {
            servers(&env, cx).read_with(cx, |s, _| title_bar::breadcrumb(s, key))
        };
        assert_eq!(
            crumb(Some(&guest_key(101)), &mut cx),
            vec!["Lab", "pve1", "101 web"]
        );
        let node = RowKey::Node {
            server: "s1".into(),
            node: "pve1".into(),
        };
        assert_eq!(crumb(Some(&node), &mut cx), vec!["Lab", "pve1"]);
        assert_eq!(
            crumb(Some(&RowKey::Server("s1".into())), &mut cx),
            vec!["Lab"]
        );
        assert!(crumb(None, &mut cx).is_empty());
    }

    /// A row whose server isn't configured has no breadcrumb.
    #[test]
    fn breadcrumb_of_vanished_row_is_empty() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_guests(&env, "s1", &mut cx);
        let gone = RowKey::Guest {
            server: "s9".into(),
            vmid: 101,
        };
        let crumb =
            servers(&env, &mut cx).read_with(&cx, |s, _| title_bar::breadcrumb(s, Some(&gone)));
        assert!(crumb.is_empty());
    }

    /// A poll that renames a guest redraws the title bar's breadcrumb: the
    /// workspace is notified even though no server came or went.
    #[test]
    fn servers_change_notifies_the_workspace() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_guests(&env, "s1", &mut cx);
        let notified = std::rc::Rc::new(std::cell::Cell::new(0));
        let seen = notified.clone();
        cx.update(|cx| {
            cx.observe(&env.ws, move |_, _| seen.set(seen.get() + 1))
                .detach()
        });
        servers(&env, &mut cx).update(&mut cx, |s, cx| {
            s.set_resources_for_test(
                "s1",
                vec![guest_row(
                    proxmox_api::GuestKind::Lxc,
                    101,
                    "renamed",
                    "running",
                )],
                cx,
            );
        });
        cx.run_until_parked();
        assert!(notified.get() > 0, "the title bar redraws");
    }

    /// The menu opened from the title bar gives focus back to where it was,
    /// not the sidebar; one opened from the sidebar still focuses the sidebar.
    #[test]
    fn title_menu_returns_focus_where_it_was() {
        use gpui::Modifiers;

        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        vcx.run_until_parked();
        // Focus somewhere other than the sidebar: the tasks panel's.
        env.window
            .update(&mut vcx, |ws, window, cx| {
                ws.tasks_panel.focus_handle(cx).focus(window, cx);
            })
            .unwrap();
        let seg = vcx.debug_bounds("title-server").expect("server segment");
        vcx.simulate_click(seg.center(), Modifiers::none());
        assert!(env.ws.read_with(&vcx, |ws, _| ws.menu.is_some()));
        env.window
            .update(&mut vcx, |ws, window, cx| ws.close_menu(window, cx))
            .unwrap();
        let (tasks, sidebar) = env
            .window
            .update(&mut vcx, |ws, window, cx| {
                (
                    ws.tasks_panel.focus_handle(cx).is_focused(window),
                    ws.sidebar.focus_handle(cx).contains_focused(window, cx),
                )
            })
            .unwrap();
        assert!(tasks, "focus went back");
        assert!(!sidebar);
        // From the sidebar's own open: the sidebar.
        env.window
            .update(&mut vcx, |ws, window, cx| {
                ws.tasks_panel.focus_handle(cx).focus(window, cx);
                ws.open_menu(server_key("s1"), point(px(10.), px(10.)), window, cx);
                ws.close_menu(window, cx);
            })
            .unwrap();
        let sidebar = env
            .window
            .update(&mut vcx, |ws, window, cx| {
                ws.sidebar.focus_handle(cx).contains_focused(window, cx)
            })
            .unwrap();
        assert!(sidebar);
    }

    /// The full-window form draws the title bar, reading "Xorp", and no
    /// status bar.
    #[test]
    fn full_window_form_has_title_bar_and_no_status_bar() {
        let mut cx = TestAppContext::single();
        let env = open(Settings::default(), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        vcx.run_until_parked();
        env.ws.read_with(&vcx, |ws, _| assert!(ws.full_window()));
        assert!(vcx.debug_bounds("title-bar").is_some());
        assert!(vcx.debug_bounds("title-server").is_none(), "reads Xorp");
        assert!(vcx.debug_bounds("status-bar").is_none());
    }

    /// The window is a column: the title bar at the top, then the frame,
    /// whose bottom dock ends at the status bar's top.
    #[test]
    fn title_bar_sits_above_the_frame() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        vcx.run_until_parked();
        let bar = vcx.debug_bounds("title-bar").expect("title bar drawn");
        assert_eq!(f32::from(bar.origin.y), 0.);
        assert_eq!(f32::from(bar.size.height), TITLE_BAR_HEIGHT);
        let h = viewport_height(&env, &mut vcx);
        let bottom = vcx.debug_bounds("dock-bottom").expect("bottom drawn");
        assert_eq!(f32::from(bottom.bottom()), h - STATUS_BAR_HEIGHT);
        let left = vcx.debug_bounds("dock-left").expect("left drawn");
        assert_eq!(f32::from(left.origin.y), TITLE_BAR_HEIGHT, "frame below");
        let frame = env
            .window
            .update(&mut vcx, |ws, window, _| ws.frame_height(window))
            .unwrap();
        assert_eq!(frame, h - TITLE_BAR_HEIGHT - STATUS_BAR_HEIGHT);
    }

    /// A modal's backdrop starts below the title bar: with each open, a
    /// press on the bar's empty area still reaches it (arming the window
    /// move), and a release or press elsewhere disarms it.
    #[test]
    fn title_bar_takes_presses_under_a_modal() {
        use gpui::Modifiers;

        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        vcx.run_until_parked();
        let width = f32::from(vcx.update(|w, _| w.viewport_size().width));
        let on_bar = point(px(width - 20.), px(TITLE_BAR_HEIGHT / 2.));
        let armed = |vcx: &mut VisualTestContext| env.ws.read_with(vcx, |ws, _| ws.title_drag);
        let press_bar = |vcx: &mut VisualTestContext| {
            vcx.simulate_mouse_down(on_bar, MouseButton::Left, Modifiers::none());
            let armed = armed(vcx);
            vcx.simulate_mouse_up(on_bar, MouseButton::Left, Modifiers::none());
            armed
        };

        vcx.simulate_keystrokes("cmd-shift-n");
        assert!(env.ws.read_with(&vcx, |ws, _| ws.overlay.is_some()));
        assert!(press_bar(&mut vcx), "the form's backdrop leaves the bar");
        assert!(env.ws.read_with(&vcx, |ws, _| ws.overlay.is_some()));
        vcx.simulate_keystrokes("escape");
        assert!(env.ws.read_with(&vcx, |ws, _| ws.overlay.is_none()));

        let seg = vcx.debug_bounds("title-server").expect("server segment");
        vcx.simulate_click(seg.center(), Modifiers::none());
        assert!(env.ws.read_with(&vcx, |ws, _| ws.menu.is_some()));
        assert!(press_bar(&mut vcx), "the menu's backdrop leaves the bar");

        // Armed, then released elsewhere: a later press elsewhere disarms.
        vcx.simulate_mouse_down(on_bar, MouseButton::Left, Modifiers::none());
        assert!(armed(&mut vcx));
        let below = point(px(width / 2.), px(300.));
        vcx.simulate_mouse_up(below, MouseButton::Left, Modifiers::none());
        assert!(!armed(&mut vcx), "released off the bar");
        // Left armed (a release GPUI never saw): the next press elsewhere
        // disarms it.
        env.ws.update(&mut vcx, |ws, _| ws.title_drag = true);
        vcx.simulate_mouse_down(below, MouseButton::Left, Modifiers::none());
        assert!(!armed(&mut vcx), "pressed off the bar");
        vcx.simulate_mouse_up(below, MouseButton::Left, Modifiers::none());
    }

    /// The server segment opens that server's row menu, anchored at the
    /// segment, without moving the window.
    #[test]
    fn server_segment_opens_the_server_menu() {
        use gpui::Modifiers;

        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        vcx.run_until_parked();
        let seg = vcx.debug_bounds("title-server").expect("server segment");
        vcx.simulate_click(seg.center(), Modifiers::none());
        let menu = env.ws.read_with(&vcx, |ws, _| {
            ws.menu.as_ref().map(|m| (m.key.clone(), m.anchor))
        });
        let (key, anchor) = menu.expect("menu open");
        assert_eq!(key, RowKey::Server("s1".into()));
        assert_eq!(anchor, seg.bottom_left());
    }

    fn server_key(id: &str) -> RowKey {
        RowKey::Server(id.into())
    }

    /// The row whose overview the centre shows.
    fn shown(env: &Env, cx: &mut TestAppContext) -> Option<RowKey> {
        env.ws.read_with(cx, |ws, _| ws.overviews.shown().cloned())
    }

    /// The sidebar's selected row.
    fn sidebar_selected(env: &Env, cx: &mut TestAppContext) -> Option<RowKey> {
        let sidebar = env.ws.read_with(cx, |ws, _| ws.sidebar.clone());
        sidebar.read_with(cx, |s, _| s.selected().cloned())
    }

    /// Selects `key` as the sidebar's `Selected` does (focus stays put).
    fn select(env: &Env, key: RowKey, cx: &mut TestAppContext) {
        env.window
            .update(cx, |ws, window, cx| ws.select(Some(key), window, cx))
            .unwrap();
        cx.run_until_parked();
    }

    /// Shows guest `vmid` of server s1's overview.
    fn show_guest(env: &Env, vmid: u32, cx: &mut TestAppContext) {
        select(env, guest_key(vmid), cx);
    }

    /// Shows `key`'s overview and focuses it, as ⌘I does.
    fn focus_overview(env: &Env, key: RowKey, cx: &mut TestAppContext) {
        env.window
            .update(cx, |ws, window, cx| ws.show_overview(&key, window, cx))
            .unwrap();
        cx.run_until_parked();
    }

    /// Guest `vmid` of server s1's cached overview's data.
    fn data(env: &Env, vmid: u32, cx: &mut TestAppContext) -> Entity<DetailData> {
        env.ws.read_with(cx, |ws, _| {
            ws.overviews
                .guest("s1", vmid)
                .map(|d| d.data.clone())
                .expect("the overview is cached")
        })
    }

    fn view(env: &Env, vmid: u32, cx: &mut TestAppContext) -> Entity<GuestDetail> {
        env.ws.read_with(cx, |ws, _| {
            ws.overviews
                .guest("s1", vmid)
                .map(|d| d.view.clone())
                .expect("the overview is cached")
        })
    }

    fn saved_details(env: &Env) -> Vec<OpenNode> {
        Settings::load(&env.path).unwrap().open_nodes
    }

    /// Server s1's resources: node pve1 with the guests of
    /// [`set_guests`]. Told as a change.
    fn set_lab(env: &Env, cx: &mut TestAppContext) {
        use proxmox_api::GuestKind::{Lxc, Qemu};
        let resources = vec![
            proxmox_api::Resource::Node {
                node: "pve1".into(),
                status: "online".into(),
                cpu: None,
                maxcpu: None,
                mem: None,
                maxmem: None,
                uptime: None,
            },
            guest_row(Lxc, 101, "web", "running"),
            guest_row(Qemu, 102, "win", "stopped"),
        ];
        servers(env, cx).update(cx, |s, cx| {
            s.set_resources_for_test("s1", resources, cx);
            s.emit_for_test(ServersEvent::Changed("s1".into()), cx);
        });
        cx.run_until_parked();
    }

    fn node_view(env: &Env, node: &str, cx: &mut TestAppContext) -> Entity<NodeDetail> {
        env.ws.read_with(cx, |ws, _| {
            ws.overviews
                .node("s1", node)
                .map(|d| d.view.clone())
                .expect("the node overview is cached")
        })
    }

    fn node_data(env: &Env, node: &str, cx: &mut TestAppContext) -> Entity<NodeData> {
        env.ws.read_with(cx, |ws, _| {
            ws.overviews
                .node("s1", node)
                .map(|d| d.data.clone())
                .expect("the node overview is cached")
        })
    }

    /// Focuses the sidebar and walks it to the row `key`.
    fn select_row(env: &Env, key: &RowKey, vcx: &mut VisualTestContext) {
        vcx.simulate_keystrokes("cmd-0");
        let sidebar = env.ws.read_with(vcx, |ws, _| ws.sidebar.clone());
        for step in ["up", "down"] {
            for _ in 0..20 {
                if sidebar.read_with(vcx, |s, _| s.selected() == Some(key)) {
                    return;
                }
                vcx.simulate_keystrokes(step);
            }
        }
        panic!("no row {key:?}");
    }

    /// Clicks the sidebar's row `key`.
    fn click_row(env: &Env, key: &RowKey, vcx: &mut VisualTestContext) {
        vcx.run_until_parked();
        let sidebar = env.ws.read_with(vcx, |ws, _| ws.sidebar.clone());
        let i = sidebar
            .read_with(vcx, |s, _| s.rows().iter().position(|r| r.key == *key))
            .expect("the row is drawn");
        let bounds = vcx
            .debug_bounds(Box::leak(format!("sidebar-row-{i}").into_boxed_str()))
            .expect("the row is drawn");
        vcx.simulate_click(bounds.center(), gpui::Modifiers::none());
        vcx.run_until_parked();
    }

    /// The drawn bounds of sidebar element `name`, if any.
    fn sidebar_bounds(name: String, vcx: &mut VisualTestContext) -> Option<gpui::Bounds<Pixels>> {
        vcx.debug_bounds(Box::leak(name.into_boxed_str()))
    }

    fn row_index(env: &Env, key: &RowKey, vcx: &mut VisualTestContext) -> usize {
        vcx.run_until_parked();
        let sidebar = env.ws.read_with(vcx, |ws, _| ws.sidebar.clone());
        sidebar
            .read_with(vcx, |s, _| s.rows().iter().position(|r| r.key == *key))
            .expect("the row exists")
    }

    /// Each row shows its kind's icon; a guest's status dot sits on the
    /// icon's bottom-right corner; a row with no status has no dot.
    #[test]
    fn sidebar_rows_show_icons_with_status_dots() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_lab_with(&env, vec![storage_at("local", 25)], &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let guest = row_index(&env, &guest_key(101), &mut vcx);
        let icon = sidebar_bounds(format!("sidebar-icon-{guest}"), &mut vcx).expect("icon drawn");
        let dot = sidebar_bounds(format!("sidebar-status-{guest}"), &mut vcx).expect("dot drawn");
        let centre = dot.center();
        assert!(
            centre.x > icon.center().x && centre.y > icon.center().y,
            "{dot:?} on {icon:?}"
        );
        assert!(centre.x <= icon.right() + px(2.) && centre.y <= icon.bottom() + px(2.));
        let group = row_index(
            &env,
            &RowKey::StorageGroup {
                server: "s1".into(),
                node: "pve1".into(),
            },
            &mut vcx,
        );
        assert!(sidebar_bounds(format!("sidebar-icon-{group}"), &mut vcx).is_some());
        assert!(sidebar_bounds(format!("sidebar-status-{group}"), &mut vcx).is_none());
    }

    /// Nesting lines: one per level above the row, under that level's
    /// chevron; none on a top-level row.
    #[test]
    fn sidebar_rows_draw_nesting_lines() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_lab(&env, &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let guest = row_index(&env, &guest_key(101), &mut vcx);
        let row = sidebar_bounds(format!("sidebar-row-{guest}"), &mut vcx).unwrap();
        for level in 0..2 {
            let line = sidebar_bounds(format!("sidebar-guide-{guest}-{level}"), &mut vcx)
                .expect("a line per level");
            let want = row.left() + px(6. + 14. * level as f32 + 6.);
            assert!(
                (line.center().x - want).abs() <= px(1.),
                "{line:?} vs {want:?}"
            );
        }
        assert!(sidebar_bounds(format!("sidebar-guide-{guest}-2"), &mut vcx).is_none());
        let server = row_index(&env, &RowKey::Server("s1".into()), &mut vcx);
        assert!(sidebar_bounds(format!("sidebar-guide-{server}-0"), &mut vcx).is_none());
    }

    /// A press on a row's chevron opens or closes it and selects it.
    #[test]
    fn sidebar_chevron_toggles_its_row() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_lab(&env, &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let sidebar = env.ws.read_with(&vcx, |ws, _| ws.sidebar.clone());
        let count = |vcx: &mut VisualTestContext| sidebar.read_with(vcx, |s, _| s.rows().len());
        let before = count(&mut vcx);
        let node = row_index(&env, &node_row(), &mut vcx);
        let chevron = sidebar_bounds(format!("sidebar-chevron-{node}"), &mut vcx).unwrap();
        vcx.simulate_mouse_down(chevron.center(), MouseButton::Left, gpui::Modifiers::none());
        vcx.simulate_mouse_up(chevron.center(), MouseButton::Left, gpui::Modifiers::none());
        vcx.run_until_parked();
        assert!(count(&mut vcx) < before, "the node closed");
        assert_eq!(
            sidebar.read_with(&vcx, |s, _| s.selected().cloned()),
            Some(node_row())
        );
    }

    fn node_row() -> RowKey {
        RowKey::Node {
            server: "s1".into(),
            node: "pve1".into(),
        }
    }

    fn overview_focused(
        env: &Env,
        handle: impl Fn(&App) -> FocusHandle,
        vcx: &mut VisualTestContext,
    ) -> bool {
        env.window
            .update(vcx, |_, window, cx| handle(cx).contains_focused(window, cx))
            .unwrap()
    }

    /// A click on a guest row shows its overview at once, polling while
    /// the others don't; focus stays in Resources.
    #[test]
    fn click_guest_row_shows_its_overview() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_lab(&env, &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        click_row(&env, &node_row(), &mut vcx);
        assert_eq!(shown(&env, &mut vcx), Some(node_row()));
        click_row(&env, &guest_key(101), &mut vcx);
        assert_eq!(shown(&env, &mut vcx), Some(guest_key(101)));
        assert!(data(&env, 101, &mut vcx).read_with(&vcx, |d, _| d.visible));
        assert!(
            !node_data(&env, "pve1", &mut vcx).read_with(&vcx, |d, _| d.visible),
            "the node's isn't shown"
        );
        assert!(
            sidebar_has_focus(&env, &mut vcx),
            "focus stays in Resources"
        );
        assert_eq!(saved_details(&env), vec![], "overviews aren't sessions");
        vcx.executor().advance_clock(SELECTION_SAVE_DELAY);
        vcx.run_until_parked();
        assert_eq!(
            saved_layout(&env).selection,
            Some(guest_key(101)),
            "the selection is saved"
        );
    }

    /// Arrowing to a node row shows the node's page (its charts).
    #[test]
    fn click_node_row_shows_node_overview() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_lab(&env, &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        select_row(&env, &node_row(), &mut vcx);
        assert_eq!(shown(&env, &mut vcx), Some(node_row()));
        assert!(node_data(&env, "pve1", &mut vcx).read_with(&vcx, |d, _| d.visible));
        assert!(sidebar_has_focus(&env, &mut vcx));
        // Drawn.
        vcx.update(|window, cx| window.draw(cx).clear(cx));
    }

    /// Storage group `node`'s page of server s1.
    fn group_key() -> RowKey {
        RowKey::StorageGroup {
            server: "s1".into(),
            node: "pve1".into(),
        }
    }

    /// A storage group row lists the node's pools (not a guest's page, not
    /// the node's charts), and clicking one selects it and shows its pool
    /// page.
    #[test]
    fn storage_group_row_lists_pools_and_opens_one() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_lab_with(&env, vec![storage_at("local", 40)], &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let found = env
            .window
            .update(&mut vcx, |ws, window, cx| {
                ws.select_row(&group_key(), window, cx)
            })
            .unwrap();
        assert!(found, "the tree has the row");
        vcx.run_until_parked();
        assert_eq!(shown(&env, &mut vcx), Some(group_key()));
        assert!(env.ws.read_with(&vcx, |ws, _| matches!(
            ws.overviews.cache.get(&group_key()),
            Some(Overview::StorageGroup(_))
        )));
        vcx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(vcx.debug_bounds("storage-group-header").is_some());
        assert!(vcx.debug_bounds("node-chart:CPU").is_none());
        let bounds = vcx
            .debug_bounds("pool-row:local")
            .expect("the pool is listed");
        vcx.simulate_click(bounds.center(), gpui::Modifiers::none());
        vcx.run_until_parked();
        assert_eq!(sidebar_selected(&env, &mut vcx), Some(storage_key("local")));
        assert_eq!(shown(&env, &mut vcx), Some(storage_key("local")));
        assert!(env.ws.read_with(&vcx, |ws, _| matches!(
            ws.overviews.cache.get(&storage_key("local")),
            Some(Overview::Storage(_))
        )));
    }

    /// A pool row that doesn't exist (any more) does nothing when clicked.
    #[test]
    fn storage_group_click_on_missing_pool_does_nothing() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_lab(&env, &mut cx);
        select(&env, group_key(), &mut cx);
        let view = env.ws.read_with(&cx, |ws, _| {
            ws.overviews
                .groups()
                .next()
                .map(|d| d.view.clone())
                .expect("the group page is cached")
        });
        view.update(&mut cx, |_, cx| {
            cx.emit(StorageGroupEvent::Open(storage_key("gone")))
        });
        cx.run_until_parked();
        assert_eq!(shown(&env, &mut cx), Some(group_key()));
    }

    /// Server s1's health page: its data and its view.
    fn health(
        env: &Env,
        cx: &mut TestAppContext,
    ) -> (
        Entity<crate::health::data::HealthData>,
        Entity<ServerHealth>,
    ) {
        env.ws.read_with(cx, |ws, _| {
            ws.overviews
                .server("s1")
                .map(|d| (d.data.clone(), d.view.clone()))
                .expect("the server overview is cached")
        })
    }

    /// Server s1's resources as [`set_lab`]'s, with `extra` added. Told as
    /// a change.
    fn set_lab_with(env: &Env, extra: Vec<proxmox_api::Resource>, cx: &mut TestAppContext) {
        set_lab(env, cx);
        servers(env, cx).update(cx, |s, cx| {
            let mut resources = s.state("s1").unwrap().resources.clone();
            resources.extend(extra);
            s.set_resources_for_test("s1", resources, cx);
            s.emit_for_test(ServersEvent::Changed("s1".into()), cx);
        });
        cx.run_until_parked();
    }

    fn storage_at(storage: &str, pct: u64) -> proxmox_api::Resource {
        proxmox_api::Resource::Storage {
            node: "pve1".into(),
            storage: storage.into(),
            plugintype: Some("dir".into()),
            disk: Some(pct),
            maxdisk: Some(100),
            status: Some("available".into()),
        }
    }

    fn storage_key(storage: &str) -> RowKey {
        RowKey::Storage {
            server: "s1".into(),
            node: "pve1".into(),
            storage: storage.into(),
        }
    }

    /// Storage pool `storage` on pve1 of server s1's cached page: its data
    /// and its view.
    fn pool(
        env: &Env,
        storage: &str,
        cx: &mut TestAppContext,
    ) -> (Entity<NodeData>, Entity<NodeDetail>) {
        env.ws.read_with(cx, |ws, _| {
            ws.overviews
                .storage("s1", "pve1", storage)
                .map(|d| (d.data.clone(), d.view.clone()))
                .expect("the storage overview is cached")
        })
    }

    /// A storage pool row shows its pool page: that pool's chart, no node
    /// charts.
    #[test]
    fn storage_row_shows_pool_page() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_lab_with(&env, vec![storage_at("local", 40)], &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let found = env
            .window
            .update(&mut vcx, |ws, window, cx| {
                ws.select_row(&storage_key("local"), window, cx)
            })
            .unwrap();
        assert!(found, "the tree has the row");
        vcx.run_until_parked();
        assert_eq!(shown(&env, &mut vcx), Some(storage_key("local")));
        assert!(env.ws.read_with(&vcx, |ws, _| matches!(
            ws.overviews.cache.get(&storage_key("local")),
            Some(Overview::Storage(_))
        )));
        let (data, _) = pool(&env, "local", &mut vcx);
        assert!(data.read_with(&vcx, |d, _| d.visible));
        vcx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(vcx.debug_bounds("pool-header").is_some());
        assert!(vcx.debug_bounds("node-chart:local").is_some());
        assert!(vcx.debug_bounds("node-chart:CPU").is_none());
    }

    /// A pool page's range survives selecting another row and coming back,
    /// in the same entity; hidden, it doesn't poll.
    #[test]
    fn pool_page_keeps_range() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_lab_with(&env, vec![storage_at("local", 40)], &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        focus_overview(&env, storage_key("local"), &mut vcx);
        vcx.simulate_keystrokes("3");
        let (data, _) = pool(&env, "local", &mut vcx);
        assert_eq!(data.read_with(&vcx, |d, _| d.range), Timeframe::Week);
        vcx.simulate_keystrokes("cmd-shift-r");
        assert_eq!(data.read_with(&vcx, |d, _| d.refreshes()), 1);
        show_guest(&env, 101, &mut vcx);
        assert!(!data.read_with(&vcx, |d, _| d.visible), "hidden: no polls");
        select(&env, storage_key("local"), &mut vcx);
        let (again, _) = pool(&env, "local", &mut vcx);
        assert_eq!(again, data, "the same entity");
        assert_eq!(again.read_with(&vcx, |d, _| d.range), Timeframe::Week);
        assert!(again.read_with(&vcx, |d, _| d.visible));
    }

    /// A guest clicked in a pool page's who list selects its row and shows
    /// its overview.
    #[test]
    fn pool_page_who_click_opens_guest() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_lab_with(&env, vec![storage_at("local", 40)], &mut cx);
        select(&env, storage_key("local"), &mut cx);
        let (_, view) = pool(&env, "local", &mut cx);
        view.update(&mut cx, |_, cx| {
            cx.emit(NodeDetailEvent::OpenGuest { vmid: 101 })
        });
        cx.run_until_parked();
        assert_eq!(shown(&env, &mut cx), Some(guest_key(101)));
        assert_eq!(sidebar_selected(&env, &mut cx), Some(guest_key(101)));
    }

    /// A server row (and, at launch, the first server, selected for the
    /// user) shows its health page.
    #[test]
    fn server_row_shows_health_page() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_lab(&env, &mut cx);
        assert_eq!(shown(&env, &mut cx), Some(server_key("s1")));
        assert_eq!(sidebar_selected(&env, &mut cx), Some(server_key("s1")));
        assert!(env.ws.read_with(&cx, |ws, _| matches!(
            ws.overviews.cache.get(&server_key("s1")),
            Some(Overview::Server(_))
        )));
        let (data, _) = health(&env, &mut cx);
        assert!(data.read_with(&cx, |d, _| d.visible), "shown: it polls");
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        vcx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(vcx.debug_bounds("health-header").is_some());
        assert!(vcx.debug_bounds("health-node:pve1").is_some());
    }

    /// Clicking a problem selects the row it's about (opening the tree to
    /// it) and shows that row's overview.
    #[test]
    fn problem_click_selects_target() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_lab_with(&env, vec![storage_at("local", 95)], &mut cx);
        assert_eq!(shown(&env, &mut cx), Some(server_key("s1")));
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        vcx.update(|window, cx| window.draw(cx).clear(cx));
        let bounds = vcx
            .debug_bounds("health-problem:0")
            .expect("the problem is drawn");
        vcx.simulate_click(bounds.center(), gpui::Modifiers::none());
        vcx.run_until_parked();
        assert_eq!(sidebar_selected(&env, &mut vcx), Some(storage_key("local")));
        assert_eq!(shown(&env, &mut vcx), Some(storage_key("local")));
    }

    /// A problem about a row that doesn't exist does nothing when clicked:
    /// no selection, no overview, nothing pending.
    #[test]
    fn problem_click_on_missing_row_does_nothing() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_lab(&env, &mut cx);
        let (_, view) = health(&env, &mut cx);
        view.update(&mut cx, |_, cx| {
            cx.emit(ServerHealthEvent::Open(guest_key(999)))
        });
        cx.run_until_parked();
        assert_eq!(shown(&env, &mut cx), Some(server_key("s1")));
        assert_eq!(sidebar_selected(&env, &mut cx), Some(server_key("s1")));
        assert!(
            env.ws
                .read_with(&cx, |ws, _| ws.pending_selection.is_none())
        );
        assert!(
            env.ws
                .read_with(&cx, |ws, _| ws.overviews.guest("s1", 999).is_none())
        );
    }

    /// A standalone host (no cluster entry) has no quorum line; a
    /// two-node cluster has one.
    #[test]
    fn standalone_server_page_has_no_quorum_line() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_lab(&env, &mut cx);
        servers(&env, &mut cx).update(&mut cx, |s, cx| s.set_quorum_for_test("s1", None, cx));
        cx.run_until_parked();
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        vcx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(vcx.debug_bounds("health-header").is_some());
        assert!(vcx.debug_bounds("health-quorum").is_none());

        let quorum = proxmox_api::Quorum {
            nodes: 2,
            quorate: true,
        };
        servers(&env, &mut vcx).update(&mut vcx, |s, cx| {
            s.set_quorum_for_test("s1", Some(quorum), cx)
        });
        vcx.run_until_parked();
        vcx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(vcx.debug_bounds("health-quorum").is_some());
    }

    /// Maximized, the bottom dock is drawn in the centre's place: the
    /// server page stops polling, and starts again on restore.
    #[test]
    fn maximized_server_page_does_not_poll() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_lab(&env, &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let mut tmux = fake_node(&env, &mut vcx);
        select(&env, server_key("s1"), &mut vcx);
        let (data, _) = health(&env, &mut vcx);
        assert!(data.read_with(&vcx, |d, _| d.visible));

        vcx.simulate_keystrokes("cmd-shift-escape");
        tmux.settle(&mut vcx);
        assert!(env.ws.read_with(&vcx, |ws, _| ws.maximized()));
        assert!(!data.read_with(&vcx, |d, _| d.visible), "hidden: no polls");

        vcx.simulate_keystrokes("cmd-shift-escape");
        tmux.settle(&mut vcx);
        assert!(data.read_with(&vcx, |d, _| d.visible));
    }

    /// ⌘⇧R refreshes whichever overview has focus: the server page's
    /// health, the node page's series, a guest's sections.
    #[test]
    fn cmd_shift_r_refreshes_each_overview() {
        use crate::guest_detail::DetailKind;

        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_lab(&env, &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);

        focus_overview(&env, server_key("s1"), &mut vcx);
        let (health, _) = health(&env, &mut vcx);
        assert_eq!(health.read_with(&vcx, |d, _| d.refreshes()), 0);
        vcx.simulate_keystrokes("cmd-shift-r");
        assert_eq!(health.read_with(&vcx, |d, _| d.refreshes()), 1);

        focus_overview(&env, node_row(), &mut vcx);
        let node = node_data(&env, "pve1", &mut vcx);
        assert_eq!(node.read_with(&vcx, |d, _| d.refreshes()), 0);
        vcx.simulate_keystrokes("cmd-shift-r");
        assert_eq!(node.read_with(&vcx, |d, _| d.refreshes()), 1);
        assert_eq!(
            health.read_with(&vcx, |d, _| d.refreshes()),
            1,
            "only the focused page"
        );

        focus_overview(&env, guest_key(102), &mut vcx);
        let guest = data(&env, 102, &mut vcx);
        assert!(!guest.read_with(&vcx, |d, _| d.wanted(DetailKind::Snapshots)));
        vcx.simulate_keystrokes("cmd-shift-r");
        guest.read_with(&vcx, |d, _| {
            for kind in DetailKind::ALL {
                assert!(d.wanted(kind), "{kind:?}");
            }
        });
    }

    /// The overview's state lives while the app runs: a node's range
    /// survives selecting another row and coming back, in the same entity.
    #[test]
    fn overview_state_kept_across_selection() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_lab(&env, &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        select_row(&env, &node_row(), &mut vcx);
        vcx.simulate_keystrokes("cmd-i 3");
        let data = node_data(&env, "pve1", &mut vcx);
        assert_eq!(data.read_with(&vcx, |d, _| d.range), Timeframe::Week);
        show_guest(&env, 101, &mut vcx);
        assert!(!data.read_with(&vcx, |d, _| d.visible), "hidden: no polls");
        select(&env, node_row(), &mut vcx);
        let again = node_data(&env, "pve1", &mut vcx);
        assert_eq!(again, data, "the same entity");
        assert_eq!(again.read_with(&vcx, |d, _| d.range), Timeframe::Week);
        assert!(again.read_with(&vcx, |d, _| d.visible));
    }

    /// GETs of `/config` the canned server has seen.
    fn config_gets(server: &proxmox_api::test_support::HttpServer) -> usize {
        server
            .requests()
            .iter()
            .filter(|r| r.method == "GET" && r.target.ends_with("/config"))
            .count()
    }

    /// Every request the canned server saw that isn't a GET.
    fn writes(server: &proxmox_api::test_support::HttpServer) -> Vec<String> {
        server
            .requests()
            .iter()
            .filter(|r| r.method != "GET")
            .map(|r| format!("{} {}", r.method, r.target))
            .collect()
    }

    type ConfigSection = crate::guest_detail::config::ConfigSection;

    /// Server s1 on a canned server at 127.0.0.1 with VMs 101 "web"
    /// (running) and 102: guest 101's overview shown on Config, its form
    /// loaded and Cores edited to 4, unsaved.
    fn edited_config(
        cx: &mut TestAppContext,
    ) -> (
        Env,
        proxmox_api::test_support::HttpServer,
        Entity<GuestDetail>,
        Entity<ConfigSection>,
    ) {
        use crate::guest_detail::Section;
        use crate::guest_detail::config::Field;
        use proxmox_api::test_support::{ok, reply, self_signed, serve_http};

        let leaf = self_signed(&["pve.test"]);
        let server = crate::runtime::tokio().block_on(serve_http(&leaf, |r| {
            let path = r.target.split('?').next().unwrap_or_default().to_owned();
            if path.ends_with("/config") {
                ok(
                    r#"{"data":{"digest":"d1","name":"web","cores":2,"memory":"4096","ostype":"l26"}}"#,
                )
            } else if path.ends_with("/pending") {
                ok(r#"{"data":[]}"#)
            } else if path.ends_with("/status/current") {
                ok(r#"{"data":{"status":"running","uptime":60,"cpus":2,"agent":0}}"#)
            } else if path.ends_with("/version") {
                ok(r#"{"data":{"version":"9.0.3","release":"9.0","repoid":"x"}}"#)
            } else if path.ends_with("/cluster/resources") {
                ok(
                    r#"{"data":[{"id":"qemu/101","type":"qemu","node":"pve1","vmid":101,"name":"web","status":"running","template":0},{"id":"qemu/102","type":"qemu","node":"pve1","vmid":102,"name":"win","status":"stopped","template":0}]}"#,
                )
            } else if path.ends_with("/cluster/status") || path.ends_with("/cluster/tasks") {
                ok(r#"{"data":[]}"#)
            } else {
                reply("404 Not Found", r#"{"data":null}"#)
            }
        }));
        let mut config = lab();
        config.host = "127.0.0.1".into();
        config.port = server.addr.port();
        config.record_trust(proxmox_api::tls::Fingerprint::of_der(&leaf.cert), false);
        let mut settings = Settings::default();
        settings.upsert_server(config);
        let env = open(settings, cx);
        servers(&env, cx).update(cx, |s, cx| {
            s.set_client_for_test("s1", cx);
            s.set_resources_for_test(
                "s1",
                vec![
                    guest_row(proxmox_api::GuestKind::Qemu, 101, "web", "running"),
                    guest_row(proxmox_api::GuestKind::Qemu, 102, "win", "stopped"),
                ],
                cx,
            );
        });
        show_guest(&env, 101, cx);
        let detail = view(&env, 101, cx);
        detail.update(cx, |v, cx| v.show_section(Section::Config, cx));
        let section = detail
            .read_with(cx, |v, _| v.config().cloned())
            .expect("the Config section");
        wait_until(cx, "the config", |cx| {
            section.read_with(cx, |s, _| s.form().is_some())
        });
        section.update(cx, |s, cx| {
            s.edit_form(|f| f.set_value(Field::Cores, "4"), cx)
        });
        (env, server, detail, section)
    }

    fn cores(section: &Entity<ConfigSection>, cx: &TestAppContext) -> String {
        use crate::guest_detail::config::Field;
        section.read_with(cx, |s, _| s.form().unwrap().value(Field::Cores).to_owned())
    }

    fn stop_canned(
        env: &Env,
        server: proxmox_api::test_support::HttpServer,
        cx: &mut TestAppContext,
    ) {
        servers(env, cx).update(cx, |s, cx| s.remove("s1", cx));
        cx.run_until_parked();
        crate::runtime::tokio().block_on(server.stop());
    }

    /// Review Focus #2: an unsaved Config edit survives selecting another
    /// row and coming back, and nothing is sent to the server.
    #[test]
    fn unsaved_config_survives_selection_change() {
        use crate::guest_detail::Section;

        let mut cx = TestAppContext::single();
        let (env, server, detail, section) = edited_config(&mut cx);
        show_guest(&env, 102, &mut cx);
        show_guest(&env, 101, &mut cx);
        let back = view(&env, 101, &mut cx);
        assert_eq!(back, detail, "the same overview");
        assert_eq!(back.read_with(&cx, |v, _| v.section()), Section::Config);
        assert_eq!(cores(&section, &cx), "4", "the edit is still there");
        // A sentinel: once ⌘⇧R's config GET has arrived, anything sent
        // before it has too.
        let gets = config_gets(&server);
        back.update(&mut cx, |v, cx| v.refresh(cx));
        wait_until(&mut cx, "the sentinel GET", |_| config_gets(&server) > gets);
        assert_eq!(writes(&server), Vec::<String>::new(), "nothing sent");
        assert_eq!(cores(&section, &cx), "4");
        stop_canned(&env, server, &mut cx);
    }

    /// Ruling G: a server reset (Edit… to another endpoint) keeps its
    /// overviews; the guest's data fetches again and the unsaved edit is
    /// rebased, not lost, and nothing is sent.
    #[test]
    fn unsaved_config_survives_reset() {
        let mut cx = TestAppContext::single();
        let (env, server, detail, section) = edited_config(&mut cx);
        let gets = config_gets(&server);
        servers(&env, &mut cx).update(&mut cx, |s, cx| {
            s.emit_for_test(ServersEvent::Reset("s1".into()), cx)
        });
        cx.run_until_parked();
        assert_eq!(view(&env, 101, &mut cx), detail, "kept");
        assert_eq!(shown(&env, &mut cx), Some(guest_key(101)));
        detail.update(&mut cx, |v, cx| v.refresh(cx));
        wait_until(&mut cx, "the config again", |_| config_gets(&server) > gets);
        cx.run_until_parked();
        assert_eq!(cores(&section, &cx), "4", "the edit is still there");
        assert_eq!(writes(&server), Vec::<String>::new(), "nothing sent");
        stop_canned(&env, server, &mut cx);
    }

    /// Several selections within [`SELECTION_SAVE_DELAY`] write the
    /// settings once, with the last one; a dock action still saves at once.
    #[test]
    fn selection_save_is_debounced() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_lab(&env, &mut cx);
        cx.executor().advance_clock(SELECTION_SAVE_DELAY);
        cx.run_until_parked();
        let saves = |cx: &mut TestAppContext| env.ws.read_with(cx, |ws, _| ws.layout_saves.get());
        let before = saves(&mut cx);
        select(&env, node_row(), &mut cx);
        cx.executor().advance_clock(Duration::from_millis(200));
        show_guest(&env, 101, &mut cx);
        cx.executor().advance_clock(Duration::from_millis(200));
        show_guest(&env, 102, &mut cx);
        cx.executor().advance_clock(Duration::from_millis(400));
        cx.run_until_parked();
        assert_eq!(saves(&mut cx), before, "still settling");
        assert_ne!(saved_layout(&env).selection, Some(guest_key(102)));
        cx.executor().advance_clock(Duration::from_millis(200));
        cx.run_until_parked();
        assert_eq!(saves(&mut cx), before + 1, "one write");
        assert_eq!(saved_layout(&env).selection, Some(guest_key(102)));
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        vcx.simulate_keystrokes("cmd-b");
        assert_eq!(saves(&mut vcx), before + 2, "a dock action: at once");
    }

    /// A saved selection whose row isn't in its server's first resources
    /// answer is forgotten; the first server stays shown.
    #[test]
    fn pending_selection_forgotten_without_its_row() {
        let mut settings = with_lab(&[]);
        settings.layout.selection = Some(guest_key(999));
        let mut cx = TestAppContext::single();
        let env = open(settings, &mut cx);
        assert!(
            env.ws
                .read_with(&cx, |ws, _| ws.pending_selection.is_some())
        );
        set_lab(&env, &mut cx);
        assert!(
            env.ws
                .read_with(&cx, |ws, _| ws.pending_selection.is_none())
        );
        assert_eq!(shown(&env, &mut cx), Some(server_key("s1")));
    }

    /// A guest clicked in a who list before the tree has its row shows at
    /// once; the sidebar selects the row when it arrives.
    #[test]
    fn who_guest_not_yet_in_tree_shows_then_selects() {
        use proxmox_api::GuestKind::Lxc;
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_lab(&env, &mut cx);
        focus_overview(&env, node_row(), &mut cx);
        node_view(&env, "pve1", &mut cx).update(&mut cx, |_, cx| {
            cx.emit(NodeDetailEvent::OpenGuest { vmid: 105 })
        });
        cx.run_until_parked();
        assert_eq!(shown(&env, &mut cx), Some(guest_key(105)));
        assert_eq!(sidebar_selected(&env, &mut cx), Some(node_row()));
        servers(&env, &mut cx).update(&mut cx, |s, cx| {
            let mut resources = s.state("s1").unwrap().resources.clone();
            resources.push(guest_row(Lxc, 105, "new", "running"));
            s.set_resources_for_test("s1", resources, cx);
            s.emit_for_test(ServersEvent::Changed("s1".into()), cx);
        });
        cx.run_until_parked();
        assert_eq!(sidebar_selected(&env, &mut cx), Some(guest_key(105)));
        assert_eq!(shown(&env, &mut cx), Some(guest_key(105)));
    }

    /// Removing the server whose overview holds focus moves focus to the
    /// next server's overview, and the title with it.
    #[test]
    fn removal_moves_focus_and_title() {
        let mut settings = with_lab(&[]);
        let mut other = lab();
        other.id = "s2".into();
        other.label = "Other".into();
        settings.upsert_server(other);
        let mut cx = TestAppContext::single();
        let env = open(settings, &mut cx);
        set_lab(&env, &mut cx);
        focus_overview(&env, guest_key(101), &mut cx);
        env.window
            .update(&mut cx, |ws, window, cx| ws.remove_server("s1", window, cx))
            .unwrap();
        cx.run_until_parked();
        assert_eq!(shown(&env, &mut cx), Some(server_key("s2")));
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let centre = env.ws.read_with(&vcx, |ws, _| ws.centre_focus.clone());
        assert!(overview_focused(&env, |_| centre.clone(), &mut vcx));
        assert_eq!(env.ws.read_with(&vcx, |ws, cx| ws.title(cx)), "Other");
    }

    /// ⌘I selects the row and focuses its overview; on a node or a server
    /// too, and no shell opens.
    #[test]
    fn cmd_i_selects_and_focuses_overview() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_lab(&env, &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        select_row(&env, &guest_key(102), &mut vcx);
        vcx.simulate_keystrokes("cmd-i");
        assert_eq!(shown(&env, &mut vcx), Some(guest_key(102)));
        let guest = view(&env, 102, &mut vcx);
        assert!(overview_focused(
            &env,
            |cx| guest.focus_handle(cx),
            &mut vcx
        ));

        select_row(&env, &node_row(), &mut vcx);
        vcx.simulate_keystrokes("cmd-i");
        let node = node_view(&env, "pve1", &mut vcx);
        assert!(overview_focused(&env, |cx| node.focus_handle(cx), &mut vcx));
        assert!(nodes(&env, &mut vcx).is_empty(), "no shell opened");

        select_row(&env, &server_key("s1"), &mut vcx);
        vcx.simulate_keystrokes("cmd-i");
        assert_eq!(shown(&env, &mut vcx), Some(server_key("s1")));
        let centre = env.ws.read_with(&vcx, |ws, _| ws.centre_focus.clone());
        assert!(overview_focused(&env, |_| centre.clone(), &mut vcx));
    }

    /// The guest and node menus' Open details select the row and focus
    /// its overview.
    #[test]
    fn menu_open_details_selects_and_focuses() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_lab(&env, &mut cx);
        env.window
            .update(&mut cx, |ws, window, cx| {
                ws.run_menu_item(&node_row(), MenuItem::OpenDetails, window, cx)
            })
            .unwrap();
        cx.run_until_parked();
        assert_eq!(shown(&env, &mut cx), Some(node_row()));
        assert_eq!(sidebar_selected(&env, &mut cx), Some(node_row()));
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let node = node_view(&env, "pve1", &mut vcx);
        assert!(overview_focused(&env, |cx| node.focus_handle(cx), &mut vcx));

        env.window
            .update(&mut vcx, |ws, window, cx| {
                ws.run_menu_item(&guest_key(101), MenuItem::OpenDetails, window, cx)
            })
            .unwrap();
        vcx.run_until_parked();
        assert_eq!(shown(&env, &mut vcx), Some(guest_key(101)));
        assert_eq!(sidebar_selected(&env, &mut vcx), Some(guest_key(101)));
        let guest = view(&env, 101, &mut vcx);
        assert!(overview_focused(
            &env,
            |cx| guest.focus_handle(cx),
            &mut vcx
        ));
    }

    /// Enter on a guest row is its SSH: the session opens in the Terminal
    /// panel, shown (it was hidden) and focused.
    #[test]
    fn enter_on_guest_opens_ssh_in_terminal() {
        let mut cx = TestAppContext::single();
        let (env, calls) = open_recording(with_lab(&[]), |_| None, &mut cx);
        docker_resources(&env, &mut cx);
        docker_overview(&env, &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        vcx.simulate_keystrokes("cmd-j");
        assert!(!env.ws.read_with(&vcx, |ws, _| ws.terminal_shown()));
        select_row(&env, &guest_key(101), &mut vcx);
        vcx.simulate_keystrokes("enter");
        let origins: Vec<NodeOrigin> = nodes(&env, &mut vcx).into_iter().map(|n| n.0).collect();
        assert_eq!(origins, vec![guest(101)]);
        assert!(env.ws.read_with(&vcx, |ws, _| ws.terminal_shown()));
        let terminal = env.ws.read_with(&vcx, |ws, _| ws.terminal_focus.clone());
        assert!(overview_focused(&env, |_| terminal.clone(), &mut vcx));
        assert_eq!(
            env.ws.read_with(&vcx, |ws, _| ws.active_key()),
            Some(TabKey::Status { node: 0 })
        );
        wait_until(&mut vcx, "the connect", |_| !calls_now(&calls).is_empty());
        assert_eq!(calls_now(&calls)[0], "root@100.101.2.3:22");
        // The overview stays the guest's.
        assert_eq!(shown(&env, &mut vcx), Some(guest_key(101)));
    }

    /// Enter on a node row still opens its shell, in the Terminal panel,
    /// focused.
    #[test]
    fn enter_on_node_still_opens_shell() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        servers(&env, &mut cx).update(&mut cx, |s, cx| {
            s.set_nodes_for_test("s1", vec![cluster_node("pve1", NO_SUCH_ADDRESS)], cx)
        });
        set_lab(&env, &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        vcx.simulate_keystrokes("cmd-j");
        select_row(&env, &node_row(), &mut vcx);
        vcx.simulate_keystrokes("enter");
        let origins: Vec<NodeOrigin> = nodes(&env, &mut vcx).into_iter().map(|n| n.0).collect();
        assert_eq!(origins, vec![tree_origin("pve1")]);
        assert!(env.ws.read_with(&vcx, |ws, _| ws.terminal_shown()));
        let terminal = env.ws.read_with(&vcx, |ws, _| ws.terminal_focus.clone());
        assert!(overview_focused(&env, |_| terminal.clone(), &mut vcx));
        assert_eq!(shown(&env, &mut vcx), Some(node_row()));
    }

    /// A node opened from the tree whose host key changed opens the connect
    /// overlay's prompt (its connect asks "already open?" of the workspace,
    /// which must not be mid-update: that panicked).
    #[test]
    fn enter_on_node_with_changed_key_prompts() {
        const OLD: &str =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAICU6C8ZV+/jYFUTdXVoG7KBf4RB5jzH0apaw52DN3wC6";
        const NEW: &str =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl";
        let mut cx = TestAppContext::single();
        let dir = tempfile::tempdir().unwrap();
        let known_hosts = dir.path().join("known_hosts");
        std::fs::write(&known_hosts, format!("10.9.9.9 {OLD}\n")).unwrap();
        let connector: Connector = Arc::new(|_, _| {
            let new = xorp_ssh::PublicKey::from_openssh(NEW).unwrap();
            let old = xorp_ssh::PublicKey::from_openssh(OLD).unwrap();
            Box::pin(async move {
                Err(xorp_ssh::SshError::HostKeyChanged {
                    known_fingerprint: xorp_ssh::fingerprint(&old),
                    presented_fingerprint: xorp_ssh::fingerprint(&new),
                    line: 1,
                    key: Box::new(new),
                    key_type: "ssh-ed25519".into(),
                })
            })
        });
        let ssh = SshEnv::new(known_hosts, None, connector);
        let env = open_with(with_lab(&[]), dir, ssh, &mut cx);
        servers(&env, &mut cx).update(&mut cx, |s, cx| {
            s.set_nodes_for_test("s1", vec![cluster_node("pve1", "10.9.9.9")], cx)
        });
        set_lab(&env, &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        select_row(&env, &node_row(), &mut vcx);
        vcx.simulate_keystrokes("enter");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            vcx.run_until_parked();
            let prompting = env.ws.read_with(&vcx, |ws, cx| match &ws.overlay {
                Some(Overlay::Connect { view, .. }) => view.read(cx).showing_prompt(),
                _ => false,
            });
            if prompting {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "never prompted");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// Review Focus #4: removing the selected server drops its overviews
    /// (no polling left behind) and selects the next server.
    #[test]
    fn removed_server_drops_its_overviews() {
        let mut settings = with_lab(&[]);
        let mut other = lab();
        other.id = "s2".into();
        other.label = "Other".into();
        settings.upsert_server(other);
        let mut cx = TestAppContext::single();
        let env = open(settings, &mut cx);
        set_lab(&env, &mut cx);
        select(&env, node_row(), &mut cx);
        let node = node_data(&env, "pve1", &mut cx);
        show_guest(&env, 101, &mut cx);
        let guest = data(&env, 101, &mut cx);
        assert!(guest.read_with(&cx, |d, _| d.visible));
        select(&env, server_key("s2"), &mut cx);
        show_guest(&env, 101, &mut cx);

        env.window
            .update(&mut cx, |ws, window, cx| ws.remove_server("s1", window, cx))
            .unwrap();
        cx.run_until_parked();
        let left: Vec<RowKey> = env
            .ws
            .read_with(&cx, |ws, _| ws.overviews.cache.keys().cloned().collect());
        assert_eq!(left, vec![server_key("s2")], "only s2's");
        assert!(!guest.read_with(&cx, |d, _| d.visible), "no polling left");
        assert!(!node.read_with(&cx, |d, _| d.visible));
        assert_eq!(shown(&env, &mut cx), Some(server_key("s2")));
        assert_eq!(sidebar_selected(&env, &mut cx), Some(server_key("s2")));

        // The last one gone: nothing selected, nothing cached.
        env.window
            .update(&mut cx, |ws, window, cx| ws.remove_server("s2", window, cx))
            .unwrap();
        cx.run_until_parked();
        assert_eq!(shown(&env, &mut cx), None);
        assert!(env.ws.read_with(&cx, |ws, _| ws.overviews.cache.is_empty()));
    }

    /// Review Focus #3: an M5 settings file loads; its detail and
    /// node-detail entries don't open (and the next save drops them),
    /// while the shells around them come back.
    #[test]
    fn m5_settings_restore_shells_not_detail_tabs() {
        let detail: OpenNode = serde_json::from_str(r#"{"server":"s1","detail":101}"#).unwrap();
        let node_detail: OpenNode =
            serde_json::from_str(r#"{"server":"s1","node_detail":"pve1"}"#).unwrap();
        let guest_entry = OpenNode::Guest {
            server: "s1".into(),
            guest: 103,
        };
        let settings = with_lab(&[
            detail,
            tree("pve1"),
            node_detail,
            guest_entry.clone(),
            OpenNode::Guest {
                server: "gone".into(),
                guest: 104,
            },
        ]);
        let mut cx = TestAppContext::single();
        let env = open(settings, &mut cx);
        let origins: Vec<NodeOrigin> = nodes(&env, &mut cx).into_iter().map(|n| n.0).collect();
        assert_eq!(origins, vec![tree_origin("pve1"), guest(103)]);
        assert_eq!(saved_details(&env), vec![tree("pve1"), guest_entry]);
        let cached: Vec<RowKey> = env
            .ws
            .read_with(&cx, |ws, _| ws.overviews.cache.keys().cloned().collect());
        assert_eq!(cached, vec![server_key("s1")], "no detail overview opened");
        assert_eq!(shown(&env, &mut cx), Some(server_key("s1")));
    }

    /// The saved selection comes back once its row exists; until then the
    /// first server stands in.
    #[test]
    fn selection_restores_on_launch() {
        let mut settings = with_lab(&[]);
        settings.layout.selection = Some(guest_key(101));
        let mut cx = TestAppContext::single();
        let env = open(settings, &mut cx);
        assert_eq!(shown(&env, &mut cx), Some(server_key("s1")));
        assert_eq!(
            saved_layout(&env).selection,
            Some(guest_key(101)),
            "not forgotten while it waits"
        );
        set_lab(&env, &mut cx);
        assert_eq!(shown(&env, &mut cx), Some(guest_key(101)));
        assert_eq!(sidebar_selected(&env, &mut cx), Some(guest_key(101)));
        // Applied once: a later poll leaves the user's choice be.
        select(&env, node_row(), &mut cx);
        set_lab(&env, &mut cx);
        assert_eq!(shown(&env, &mut cx), Some(node_row()));
        cx.executor().advance_clock(SELECTION_SAVE_DELAY);
        cx.run_until_parked();
        assert_eq!(saved_layout(&env).selection, Some(node_row()));
    }

    /// No server, an SSH session open: the docks show, and the centre
    /// offers Add server…, which opens the add-server overlay.
    #[test]
    fn no_server_with_ssh_session_shows_add_server_page() {
        let mut settings = Settings::default();
        settings.set_open_nodes(&[OpenNode::Ssh("pve1".into())]);
        let mut cx = TestAppContext::single();
        let env = open(settings, &mut cx);
        assert!(env.ws.read_with(&cx, |ws, _| ws.overlay.is_none()));
        assert_eq!(shown(&env, &mut cx), None);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        vcx.run_until_parked();
        let button = vcx
            .debug_bounds("no-server-add")
            .expect("the Add server… button");
        vcx.simulate_click(button.center(), gpui::Modifiers::none());
        vcx.run_until_parked();
        assert!(env.ws.read_with(&vcx, |ws, _| matches!(
            ws.overlay,
            Some(Overlay::AddServer { .. })
        )));
        assert_eq!(
            NO_SERVER_TEXT, "Add a Proxmox server to see overviews",
            "the page's line"
        );
    }

    /// ⌘W in an overview neither closes nor hides it.
    #[test]
    fn cmd_w_leaves_the_overview() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_guests(&env, "s1", &mut cx);
        focus_overview(&env, guest_key(101), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        vcx.simulate_keystrokes("cmd-w");
        assert_eq!(shown(&env, &mut vcx), Some(guest_key(101)));
        let guest = view(&env, 101, &mut vcx);
        assert!(overview_focused(
            &env,
            |cx| guest.focus_handle(cx),
            &mut vcx
        ));
    }

    /// ⌘1…⌘9 and ⌘⇧[ ] select Terminal tabs only: with none, the overview
    /// keeps focus. It ignores ⌘D, ⌘⇧D, ⌘⌥arrows, ⌘T and ⌘R (Terminal
    /// commands, bound in the Terminal panel only).
    #[test]
    fn cmd_digit_leaves_the_overview() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_guests(&env, "s1", &mut cx);
        focus_overview(&env, guest_key(102), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        vcx.simulate_keystrokes("cmd-1 cmd-} cmd-{");
        let guest = view(&env, 102, &mut vcx);
        assert!(
            overview_focused(&env, |cx| guest.focus_handle(cx), &mut vcx),
            "no Terminal tab: focus stays"
        );
        vcx.simulate_keystrokes("cmd-d cmd-shift-d cmd-alt-left cmd-t cmd-r");
        assert_eq!(shown(&env, &mut vcx), Some(guest_key(102)));
        assert!(nodes(&env, &mut vcx).is_empty());
    }

    /// ⌥1 ⌥2 ⌥3 switch sections; Config and Snapshots are wanted when
    /// first shown; ⌘⇧R wants everything.
    #[test]
    fn alt_digits_switch_sections() {
        use crate::guest_detail::{DetailKind, Section};

        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_guests(&env, "s1", &mut cx);
        focus_overview(&env, guest_key(101), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let section =
            |vcx: &mut VisualTestContext| view(&env, 101, vcx).read_with(vcx, |v, _| v.section());
        let wanted = |kind, vcx: &mut VisualTestContext| {
            data(&env, 101, vcx).read_with(vcx, |d, _| d.wanted(kind))
        };
        assert_eq!(section(&mut vcx), Section::Summary);
        // Summary lists the config's static addresses: it wants the config.
        assert!(wanted(DetailKind::Config, &mut vcx));
        assert!(!wanted(DetailKind::Snapshots, &mut vcx));

        vcx.simulate_keystrokes("alt-2");
        assert_eq!(section(&mut vcx), Section::Config);
        assert!(wanted(DetailKind::Config, &mut vcx));
        assert!(!wanted(DetailKind::Snapshots, &mut vcx));
        vcx.simulate_keystrokes("alt-3");
        assert_eq!(section(&mut vcx), Section::Snapshots);
        assert!(wanted(DetailKind::Snapshots, &mut vcx));
        vcx.simulate_keystrokes("alt-1");
        assert_eq!(section(&mut vcx), Section::Summary);

        // ⌘⇧R on a fresh overview, still on Summary: everything is wanted.
        focus_overview(&env, guest_key(102), &mut vcx);
        let fresh = data(&env, 102, &mut vcx);
        assert!(!fresh.read_with(&vcx, |d, _| d.wanted(DetailKind::Snapshots)));
        vcx.simulate_keystrokes("cmd-shift-r");
        fresh.read_with(&vcx, |d, _| {
            for kind in DetailKind::ALL {
                assert!(d.wanted(kind), "{kind:?}");
            }
        });
    }

    /// Only the shown overview is visible (polls), and none while the
    /// window is hidden.
    #[test]
    fn visible_follows_selection() {
        use gpui::WindowVisibility;

        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_lab(&env, &mut cx);
        select(&env, node_row(), &mut cx);
        show_guest(&env, 101, &mut cx);
        show_guest(&env, 102, &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let node = node_data(&env, "pve1", &mut vcx);
        let visible = |vcx: &mut VisualTestContext| {
            (
                node.read_with(vcx, |d, _| d.visible),
                [101, 102].map(|vmid| data(&env, vmid, vcx).read_with(vcx, |d, _| d.visible)),
            )
        };
        assert_eq!(visible(&mut vcx), (false, [false, true]));
        show_guest(&env, 101, &mut vcx);
        assert_eq!(visible(&mut vcx), (false, [true, false]));
        select(&env, node_row(), &mut vcx);
        assert_eq!(visible(&mut vcx), (true, [false, false]));

        vcx.simulate_visibility_change(WindowVisibility::Hidden);
        assert_eq!(visible(&mut vcx), (false, [false, false]));
        vcx.simulate_visibility_change(WindowVisibility::Visible);
        assert_eq!(visible(&mut vcx), (true, [false, false]));
        // The server page shows: no node or guest overview polls.
        select(&env, server_key("s1"), &mut vcx);
        assert_eq!(visible(&mut vcx), (false, [false, false]));
    }

    /// A guest clicked in a node's who list selects its row (opening its
    /// node) and shows its overview, focused.
    #[test]
    fn who_row_selects_guest() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_lab(&env, &mut cx);
        focus_overview(&env, node_row(), &mut cx);
        let sidebar = env.ws.read_with(&cx, |ws, _| ws.sidebar.clone());
        sidebar.update(&mut cx, |s, cx| {
            s.select_key(&node_row(), cx);
        });
        node_view(&env, "pve1", &mut cx).update(&mut cx, |_, cx| {
            cx.emit(NodeDetailEvent::OpenGuest { vmid: 101 })
        });
        cx.run_until_parked();
        assert_eq!(shown(&env, &mut cx), Some(guest_key(101)));
        assert_eq!(sidebar_selected(&env, &mut cx), Some(guest_key(101)));
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let guest = view(&env, 101, &mut vcx);
        assert!(overview_focused(
            &env,
            |cx| guest.focus_handle(cx),
            &mut vcx
        ));
    }

    /// `1`…`5` pick the range while the node overview has focus; ⌘⇧R
    /// works there too, and ⌘W does nothing.
    #[test]
    fn range_keys_switch_range() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_lab(&env, &mut cx);
        focus_overview(&env, node_row(), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let data = node_data(&env, "pve1", &mut vcx);
        let range = |vcx: &mut VisualTestContext| data.read_with(vcx, |d, _| d.range);
        assert_eq!(range(&mut vcx), Timeframe::Day);
        vcx.simulate_keystrokes("3");
        assert_eq!(range(&mut vcx), Timeframe::Week);
        vcx.simulate_keystrokes("5");
        assert_eq!(range(&mut vcx), Timeframe::Year);
        vcx.simulate_keystrokes("4");
        assert_eq!(range(&mut vcx), Timeframe::Month);
        vcx.simulate_keystrokes("1");
        assert_eq!(range(&mut vcx), Timeframe::Hour);
        vcx.simulate_keystrokes("2");
        assert_eq!(range(&mut vcx), Timeframe::Day);
        vcx.simulate_keystrokes("cmd-shift-r cmd-w");
        assert_eq!(shown(&env, &mut vcx), Some(node_row()));
        assert!(data.read_with(&vcx, |d, _| d.visible));
        // Not in the sidebar: typing there filters.
        vcx.simulate_keystrokes("cmd-0 3");
        assert_eq!(range(&mut vcx), Timeframe::Day);
    }

    // ---- guest sessions ----

    /// Each connect's `user@host:port`, in order.
    type Calls = Arc<std::sync::Mutex<Vec<String>>>;

    fn refused() -> xorp_ssh::SshError {
        xorp_ssh::SshError::Io(std::io::Error::from(std::io::ErrorKind::ConnectionRefused))
    }

    fn auth_failed() -> xorp_ssh::SshError {
        xorp_ssh::SshError::AuthFailed {
            user: "root".into(),
            port: 22,
            tried: Vec::new(),
            server_methods: vec!["publickey".into()],
        }
    }

    /// A workspace over `settings` whose connector records each call and
    /// fails it with `answer(hostname)`; `None` never answers.
    fn open_recording(
        settings: Settings,
        answer: fn(&str) -> Option<xorp_ssh::SshError>,
        cx: &mut TestAppContext,
    ) -> (Env, Calls) {
        let dir = tempfile::tempdir().unwrap();
        let calls: Calls = Arc::default();
        let seen = calls.clone();
        let connector: Connector = Arc::new(move |spec, _| {
            seen.lock()
                .unwrap()
                .push(format!("{}@{}:{}", spec.user, spec.hostname, spec.port));
            let error = answer(&spec.hostname);
            Box::pin(async move {
                match error {
                    Some(e) => Err(e),
                    None => std::future::pending().await,
                }
            })
        });
        let ssh = SshEnv::new(dir.path().join("known_hosts"), None, connector);
        (open_with(settings, dir, ssh, cx), calls)
    }

    /// Runs GPUI (and the connects on tokio) until `done`.
    fn wait_until(
        cx: &mut TestAppContext,
        what: &str,
        mut done: impl FnMut(&mut TestAppContext) -> bool,
    ) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            cx.run_until_parked();
            if done(cx) {
                return;
            }
            assert!(std::time::Instant::now() < deadline, "timed out: {what}");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    fn calls_now(calls: &Calls) -> Vec<String> {
        calls.lock().unwrap().clone()
    }

    fn guest(vmid: u32) -> NodeOrigin {
        NodeOrigin::Guest {
            server: "s1".into(),
            vmid,
        }
    }

    /// Review Focus #5's Docker host: VM 101 "docker", running, its agent
    /// answering with loopback, a LAN address, docker0 and Tailscale; and
    /// a stopped VM 102 "off".
    fn docker_resources(env: &Env, cx: &mut TestAppContext) {
        use proxmox_api::GuestKind::Qemu;
        let resources = vec![
            guest_row(Qemu, 101, "docker", "running"),
            guest_row(Qemu, 102, "off", "stopped"),
        ];
        servers(env, cx).update(cx, |s, cx| {
            s.set_resources_for_test("s1", resources, cx);
            s.emit_for_test(ServersEvent::Changed("s1".into()), cx);
        });
        cx.run_until_parked();
    }

    fn docker_ifaces() -> Vec<proxmox_api::GuestInterface> {
        let ifc = |name: &str, addrs: &[&str]| proxmox_api::GuestInterface {
            name: name.into(),
            addrs: addrs.iter().map(|a| a.parse().unwrap()).collect(),
        };
        vec![
            ifc("lo", &["127.0.0.1"]),
            ifc("eth0", &["192.168.1.40", "fe80::1", "2001:db8::40"]),
            ifc("docker0", &["172.17.0.1"]),
            ifc("tailscale0", &["100.101.2.3"]),
        ]
    }

    /// Shows guest 101's overview with the Docker host's status and
    /// addresses in it (as a poll would have left them).
    fn docker_overview(env: &Env, cx: &mut TestAppContext) {
        show_guest(env, 101, cx);
        let status = proxmox_api::GuestStatus {
            status: "running".into(),
            uptime: Some(3600),
            cpu: Some(0.1),
            cpus: Some(2),
            mem: Some(1 << 30),
            maxmem: Some(4 << 30),
            agent: true,
        };
        data(env, 101, cx).update(cx, |d, cx| {
            d.set_for_test(Some(status), Some(Ok(docker_ifaces())), cx)
        });
        cx.run_until_parked();
    }

    fn ssh_to(env: &Env, vmid: u32, clicked: Option<&str>, cx: &mut TestAppContext) {
        let clicked = clicked.map(|ip| ip.parse().unwrap());
        env.window
            .update(cx, |ws, window, cx| {
                ws.ssh_to_guest("s1", vmid, clicked, window, cx)
            })
            .unwrap();
        cx.run_until_parked();
    }

    fn node_entity(env: &Env, i: usize, cx: &mut TestAppContext) -> Entity<NodeSession> {
        env.ws.read_with(cx, |ws, _| ws.nodes[i].node.clone())
    }

    fn state_of(env: &Env, i: usize, cx: &mut TestAppContext) -> NodeState {
        node_entity(env, i, cx).read_with(cx, |n, _| n.state.clone())
    }

    #[test]
    fn ssh_opens_guest_session_labelled_by_name() {
        let mut cx = TestAppContext::single();
        let (env, calls) = open_recording(with_lab(&[]), |_| Some(refused()), &mut cx);
        docker_resources(&env, &mut cx);
        docker_overview(&env, &mut cx);
        ssh_to(&env, 101, None, &mut cx);

        let opened = nodes(&env, &mut cx);
        assert_eq!(opened.len(), 1);
        assert_eq!(opened[0].0, guest(101));
        let (label, active_label) = env.ws.read_with(&cx, |ws, cx| {
            let key = ws.active_key().unwrap();
            (ws.nodes[0].node.read(cx).label(), ws.label(&key, cx))
        });
        assert_eq!(label, "docker");
        assert_eq!(active_label, "docker", "its tab is shown");
        // The Tailscale address first, as root.
        wait_until(&mut cx, "the first connect", |_| {
            !calls_now(&calls).is_empty()
        });
        assert_eq!(calls_now(&calls)[0], "root@100.101.2.3:22");
        // Saved as a guest session.
        assert_eq!(
            saved_details(&env),
            vec![OpenNode::Guest {
                server: "s1".into(),
                guest: 101
            }]
        );
        // Its tree row shows the session glyph.
        let sidebar = env.ws.read_with(&cx, |ws, _| ws.sidebar.clone());
        let marked: Vec<RowKey> = sidebar.read_with(&cx, |s, _| {
            s.rows()
                .iter()
                .filter(|r| r.session)
                .map(|r| r.key.clone())
                .collect()
        });
        assert_eq!(
            marked,
            vec![RowKey::Guest {
                server: "s1".into(),
                vmid: 101
            }]
        );
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let i = row_index(&env, &marked[0], &mut vcx);
        assert!(sidebar_bounds(format!("sidebar-session-{i}"), &mut vcx).is_some());
    }

    /// The Summary draws: the Docker host's addresses, SSH and figures;
    /// a stopped guest's why-line and disabled SSH.
    #[test]
    fn summary_draws() {
        let mut cx = TestAppContext::single();
        let (env, _calls) = open_recording(with_lab(&[]), |_| None, &mut cx);
        docker_resources(&env, &mut cx);
        docker_overview(&env, &mut cx);
        let draw = |cx: &mut TestAppContext| {
            cx.update_window(env.window.into(), |_, window, cx| {
                window.draw(cx).clear(cx);
            })
            .unwrap()
        };
        draw(&mut cx);
        view(&env, 101, &mut cx).update(&mut cx, |v, cx| v.toggle_show_all(cx));
        draw(&mut cx);
        show_guest(&env, 102, &mut cx);
        draw(&mut cx);
    }

    /// The Docker host's Summary: LAN and Tailscale rows; Show all opens
    /// every address.
    #[test]
    fn summary_shows_lan_and_tailscale_rows() {
        let mut cx = TestAppContext::single();
        let (env, _calls) = open_recording(with_lab(&[]), |_| None, &mut cx);
        docker_resources(&env, &mut cx);
        docker_overview(&env, &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("summary-lan-0").is_some());
        assert!(vcx.debug_bounds("summary-tailscale-0").is_some());
        assert!(vcx.debug_bounds("summary-addr-0").is_none());
        view(&env, 101, &mut cx).update(&mut cx, |v, cx| v.toggle_show_all(cx));
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("summary-addr-0").is_some());
    }

    #[test]
    fn second_ssh_focuses() {
        let mut cx = TestAppContext::single();
        let (env, _calls) = open_recording(with_lab(&[]), |_| None, &mut cx);
        docker_resources(&env, &mut cx);
        docker_overview(&env, &mut cx);
        ssh_to(&env, 101, None, &mut cx);
        // Back to the overview, then SSH again: the session is focused,
        // not opened twice.
        focus_overview(&env, guest_key(101), &mut cx);
        env.ws.read_with(&cx, |ws, _| {
            assert_eq!(ws.overviews.shown(), Some(&guest_key(101)));
            assert_eq!(ws.zone, Zone::Centre);
        });
        ssh_to(&env, 101, None, &mut cx);
        assert_eq!(nodes(&env, &mut cx).len(), 1);
        let (active, zone) = env.ws.read_with(&cx, |ws, _| {
            (ws.active_key().and_then(|k| k.node()), ws.zone)
        });
        assert_eq!(active, Some(0));
        assert_eq!(zone, Zone::Terminal, "the session is focused");
    }

    #[test]
    fn guest_and_node_sessions_distinct() {
        let mut cx = TestAppContext::single();
        let (env, _calls) = open_recording(with_lab(&[]), |_| Some(refused()), &mut cx);
        servers(&env, &mut cx).update(&mut cx, |s, cx| {
            s.set_nodes_for_test("s1", vec![cluster_node("pve1", NO_SUCH_ADDRESS)], cx)
        });
        docker_resources(&env, &mut cx);
        docker_overview(&env, &mut cx);
        env.window
            .update(&mut cx, |ws, window, cx| {
                ws.open_tree_node("s1", "pve1", window, cx);
            })
            .unwrap();
        ssh_to(&env, 101, None, &mut cx);
        let origins: Vec<NodeOrigin> = nodes(&env, &mut cx).into_iter().map(|n| n.0).collect();
        assert_eq!(origins, vec![tree_origin("pve1"), guest(101)]);
        // Each opens its own again.
        env.window
            .update(&mut cx, |ws, window, cx| {
                ws.open_tree_node("s1", "pve1", window, cx);
            })
            .unwrap();
        ssh_to(&env, 101, None, &mut cx);
        assert_eq!(nodes(&env, &mut cx).len(), 2);
    }

    /// Review Focus #5: refused at the Tailscale address, it tries the LAN
    /// address next and says so; refused at login there, it stops and
    /// offers another user. Every address refusing ends on the last error.
    #[test]
    fn failover_tries_next_on_refused_not_on_auth() {
        // Refused, then the LAN address is being tried.
        let mut cx = TestAppContext::single();
        let (env, calls) = open_recording(
            with_lab(&[]),
            |host| (host == "100.101.2.3").then(refused),
            &mut cx,
        );
        docker_resources(&env, &mut cx);
        docker_overview(&env, &mut cx);
        ssh_to(&env, 101, None, &mut cx);
        wait_until(&mut cx, "the second address", |_| {
            calls_now(&calls).len() == 2
        });
        assert_eq!(
            calls_now(&calls),
            ["root@100.101.2.3:22", "root@192.168.1.40:22"]
        );
        let session = node_entity(&env, 0, &mut cx);
        session.read_with(&cx, |n, _| {
            assert_eq!(n.state, NodeState::Connecting);
            assert_eq!(
                n.note(),
                Some("Couldn't reach 100.101.2.3, trying 192.168.1.40…")
            );
        });

        // Refused at login: one call, no fall-through, "Change user…".
        let mut cx = TestAppContext::single();
        let (env, calls) = open_recording(with_lab(&[]), |_| Some(auth_failed()), &mut cx);
        docker_resources(&env, &mut cx);
        docker_overview(&env, &mut cx);
        ssh_to(&env, 101, None, &mut cx);
        wait_until(&mut cx, "the login refused", |cx| {
            matches!(state_of(&env, 0, cx), NodeState::Disconnected { .. })
        });
        cx.run_until_parked();
        assert_eq!(calls_now(&calls), ["root@100.101.2.3:22"]);
        let session = node_entity(&env, 0, &mut cx);
        assert!(session.read_with(&cx, |n, _| n.change_user_offered()));
        assert_eq!(CHANGE_USER, "Change user…");
        // It opens the user form.
        env.window
            .update(&mut cx, |ws, window, cx| ws.change_user(0, window, cx))
            .unwrap();
        let form = env.ws.read_with(&cx, |ws, _| match &ws.overlay {
            Some(Overlay::GuestSsh { user, vmid, .. }) => Some((*user, *vmid)),
            _ => None,
        });
        assert_eq!(form, Some((true, 101)));

        // Everything refused: each once, then the last error.
        let mut cx = TestAppContext::single();
        let (env, calls) = open_recording(with_lab(&[]), |_| Some(refused()), &mut cx);
        docker_resources(&env, &mut cx);
        docker_overview(&env, &mut cx);
        ssh_to(&env, 101, None, &mut cx);
        wait_until(&mut cx, "every address refused", |cx| {
            matches!(state_of(&env, 0, cx), NodeState::Disconnected { .. })
        });
        assert_eq!(
            calls_now(&calls),
            [
                "root@100.101.2.3:22",
                "root@192.168.1.40:22",
                "root@2001:db8::40:22"
            ]
        );
        let NodeState::Disconnected { reason } = state_of(&env, 0, &mut cx) else {
            unreachable!()
        };
        assert!(reason.contains("2001:db8::40"), "{reason}");
        let session = node_entity(&env, 0, &mut cx);
        assert!(!session.read_with(&cx, |n, _| n.change_user_offered()));
        assert_eq!(
            session.read_with(&cx, |n, _| n.note().map(str::to_owned)),
            None
        );
    }

    #[test]
    fn override_has_no_failover() {
        let mut cx = TestAppContext::single();
        let (env, calls) = open_recording(with_lab(&[]), |_| Some(refused()), &mut cx);
        docker_resources(&env, &mut cx);
        docker_overview(&env, &mut cx);
        let settings = crate::settings::GuestSettings {
            user: Some("ubuntu".into()),
            address: Some("10.9.9.9:2222".into()),
        };
        servers(&env, &mut cx).update(&mut cx, |s, cx| {
            s.set_guest_settings("s1", 101, settings, cx)
        });
        // Even with an address clicked, the override is the only one.
        ssh_to(&env, 101, Some("192.168.1.40"), &mut cx);
        wait_until(&mut cx, "the override refused", |cx| {
            matches!(state_of(&env, 0, cx), NodeState::Disconnected { .. })
        });
        assert_eq!(calls_now(&calls), ["ubuntu@10.9.9.9:2222"]);
    }

    #[test]
    fn clicked_address_not_saved() {
        let mut cx = TestAppContext::single();
        let (env, calls) = open_recording(with_lab(&[]), |_| None, &mut cx);
        docker_resources(&env, &mut cx);
        docker_overview(&env, &mut cx);
        let before = Settings::load(&env.path).unwrap();
        ssh_to(&env, 101, Some("192.168.1.40"), &mut cx);
        wait_until(&mut cx, "the connect", |_| !calls_now(&calls).is_empty());
        assert_eq!(calls_now(&calls), ["root@192.168.1.40:22"], "clicked first");
        let after = Settings::load(&env.path).unwrap();
        assert_eq!(
            after.servers, before.servers,
            "nothing about the guest saved"
        );
        assert!(after.servers[0].guests.is_empty());
    }

    /// A guest session saved open comes back waiting for an address, under
    /// the guest's name once known, then connects once its addresses are,
    /// without prompting.
    #[test]
    fn restored_guest_session_waits_then_resolves() {
        let mut cx = TestAppContext::single();
        let saved = with_lab(&[OpenNode::Guest {
            server: "s1".into(),
            guest: 101,
        }]);
        let (env, calls) = open_recording(saved, |_| Some(refused()), &mut cx);
        let restored = nodes(&env, &mut cx);
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].0, guest(101));
        assert_eq!(
            restored[0].1,
            NodeState::Waiting {
                reason: "Waiting for an address for 101…".into()
            }
        );
        // The launch rewrote nothing.
        assert_eq!(
            saved_details(&env),
            vec![OpenNode::Guest {
                server: "s1".into(),
                guest: 101
            }]
        );
        docker_resources(&env, &mut cx);
        assert_eq!(
            state_of(&env, 0, &mut cx),
            NodeState::Waiting {
                reason: "Waiting for an address for docker…".into()
            }
        );
        assert!(calls_now(&calls).is_empty());
        docker_overview(&env, &mut cx);
        wait_until(&mut cx, "every address refused", |cx| {
            matches!(state_of(&env, 0, cx), NodeState::Disconnected { .. })
        });
        assert_eq!(calls_now(&calls)[0], "root@100.101.2.3:22");
        assert!(
            env.ws.read_with(&cx, |ws, _| ws.overlay.is_none()),
            "a restored session never prompts"
        );
    }

    #[test]
    fn stopped_guest_ssh_disabled() {
        let mut cx = TestAppContext::single();
        let (env, calls) = open_recording(with_lab(&[]), |_| Some(refused()), &mut cx);
        docker_resources(&env, &mut cx);
        show_guest(&env, 102, &mut cx);
        let running = data(&env, 102, &mut cx).read_with(&cx, |d, _| d.running());
        assert_eq!(
            crate::guest_detail::summary::ssh_disabled_reason(running),
            Some("Start the guest first.")
        );
        ssh_to(&env, 102, None, &mut cx);
        assert!(nodes(&env, &mut cx).is_empty(), "no session");
        assert_eq!(
            env.ws.read_with(&cx, |ws, _| ws.notice.clone()).as_deref(),
            Some("Start the guest first.")
        );
        assert!(calls_now(&calls).is_empty());
    }

    /// I1: the Summary's "Shell (pct enter)" does what the menu item does:
    /// the node's session opens with the container queued. A stopped
    /// container is refused.
    #[test]
    fn detail_pct_enter_opens_the_node_shell() {
        use proxmox_api::GuestKind::Lxc;
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        servers(&env, &mut cx).update(&mut cx, |s, cx| {
            s.set_resources_for_test(
                "s1",
                vec![
                    guest_row(Lxc, 101, "web", "running"),
                    guest_row(Lxc, 103, "db", "stopped"),
                ],
                cx,
            );
            s.emit_for_test(ServersEvent::Changed("s1".into()), cx);
        });
        cx.run_until_parked();

        show_guest(&env, 103, &mut cx);
        view(&env, 103, &mut cx).update(&mut cx, |_, cx| cx.emit(GuestDetailEvent::PctEnter));
        cx.run_until_parked();
        assert!(nodes(&env, &mut cx).is_empty(), "stopped: nothing opens");
        assert_eq!(
            env.ws.read_with(&cx, |ws, _| ws.notice.clone()).as_deref(),
            Some("Start the guest first.")
        );

        show_guest(&env, 101, &mut cx);
        // The Summary draws with the button.
        cx.update_window(env.window.into(), |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
        view(&env, 101, &mut cx).update(&mut cx, |_, cx| cx.emit(GuestDetailEvent::PctEnter));
        cx.run_until_parked();
        let opened = nodes(&env, &mut cx);
        assert_eq!(opened.len(), 1);
        assert_eq!(opened[0].0, tree_origin("pve1"));
        let queued = env.ws.read_with(&cx, |ws, _| ws.nodes[0].queued.clone());
        assert_eq!(queued.iter().map(|c| c.vmid).collect::<Vec<_>>(), vec![101]);
    }

    /// M1: a hidden detail tab's last status says stopped, but the guest
    /// has since started (a later resources list says so): SSH isn't
    /// refused, and the tab itself counts it running.
    #[test]
    fn hidden_tab_stale_stopped_does_not_refuse_ssh() {
        use proxmox_api::GuestKind::Qemu;
        let mut cx = TestAppContext::single();
        let (env, _calls) = open_recording(with_lab(&[]), |_| Some(refused()), &mut cx);
        docker_resources(&env, &mut cx);
        show_guest(&env, 102, &mut cx);
        let stopped = proxmox_api::GuestStatus {
            status: "stopped".into(),
            uptime: None,
            cpu: None,
            cpus: Some(2),
            mem: None,
            maxmem: None,
            agent: true,
        };
        data(&env, 102, &mut cx).update(&mut cx, |d, cx| {
            d.set_visible(false, cx);
            d.set_for_test(Some(stopped), None, cx)
        });
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(30));
        // Started from the tree: the next resources list has it running.
        servers(&env, &mut cx).update(&mut cx, |s, cx| {
            s.set_resources_for_test(
                "s1",
                vec![
                    guest_row(Qemu, 101, "docker", "running"),
                    guest_row(Qemu, 102, "off", "running"),
                ],
                cx,
            );
            s.emit_for_test(ServersEvent::Changed("s1".into()), cx);
        });
        cx.run_until_parked();
        assert!(data(&env, 102, &mut cx).read_with(&cx, |d, _| d.running()));
        ssh_to(&env, 102, None, &mut cx);
        assert_ne!(
            env.ws.read_with(&cx, |ws, _| ws.notice.clone()).as_deref(),
            Some("Start the guest first.")
        );
        let opened = nodes(&env, &mut cx);
        assert_eq!(opened.len(), 1);
        assert_eq!(opened[0].0, guest(102));

        // A status newer than the list wins again: stopped once more.
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(30));
        let stopped = proxmox_api::GuestStatus {
            status: "stopped".into(),
            uptime: None,
            cpu: None,
            cpus: Some(2),
            mem: None,
            maxmem: None,
            agent: true,
        };
        data(&env, 102, &mut cx).update(&mut cx, |d, cx| d.set_for_test(Some(stopped), None, cx));
        assert!(!data(&env, 102, &mut cx).read_with(&cx, |d, _| d.running()));
    }

    /// I2: the one-shot fetch's address query is refused (403): the
    /// waiting session stops waiting and says which permission, instead of
    /// waiting for an address forever.
    #[test]
    fn forbidden_addrs_stop_a_waiting_session() {
        use proxmox_api::test_support::{ok, reply, self_signed, serve_http};

        let leaf = self_signed(&["pve.test"]);
        let server = crate::runtime::tokio().block_on(serve_http(&leaf, |r| {
            let path = r.target.split('?').next().unwrap_or_default().to_owned();
            if path.ends_with("/status/current") {
                ok(r#"{"data":{"status":"running","uptime":60,"cpus":2,"agent":1}}"#)
            } else if path.ends_with("/agent/network-get-interfaces") {
                reply(
                    "403 Permission check failed (/vms/101, VM.GuestAgent.Audit)",
                    r#"{"data":null}"#,
                )
            } else if path.ends_with("/config") {
                ok(r#"{"data":{"digest":"abc","name":"web"}}"#)
            } else {
                reply("404 Not Found", r#"{"data":null}"#)
            }
        }));
        let mut config = lab();
        config.host = "127.0.0.1".into();
        config.port = server.addr.port();
        config.record_trust(proxmox_api::tls::Fingerprint::of_der(&leaf.cert), false);
        let mut settings = Settings::default();
        settings.upsert_server(config);
        let mut cx = TestAppContext::single();
        let (env, calls) = open_recording(settings, |_| Some(refused()), &mut cx);
        servers(&env, &mut cx).update(&mut cx, |s, cx| {
            s.set_client_for_test("s1", cx);
            s.set_resources_for_test(
                "s1",
                vec![guest_row(
                    proxmox_api::GuestKind::Qemu,
                    101,
                    "web",
                    "running",
                )],
                cx,
            );
        });
        ssh_to(&env, 101, None, &mut cx);
        wait_until(&mut cx, "the session to stop waiting", |cx| {
            !matches!(state_of(&env, 0, cx), NodeState::Waiting { .. })
        });
        let NodeState::Disconnected { reason } = state_of(&env, 0, &mut cx) else {
            panic!("{:?}", state_of(&env, 0, &mut cx));
        };
        assert!(
            reason.contains("Permission check failed (/vms/101, VM.GuestAgent.Audit)"),
            "{reason}"
        );
        assert!(calls_now(&calls).is_empty(), "nothing to connect to");
        servers(&env, &mut cx).update(&mut cx, |s, cx| s.remove("s1", cx));
        cx.run_until_parked();
        crate::runtime::tokio().block_on(server.stop());
    }

    /// M2: "SSH to this guest" in the Summary with no address known and
    /// none to come (no agent, a refusal) shows the why-line as a notice
    /// and opens no session. With an override, or an address clicked, it
    /// opens.
    #[test]
    fn detail_ssh_without_address_shows_why() {
        use crate::guest_addr::AddrFailure;
        use crate::guest_detail::summary::NO_AGENT_TEXT;

        let mut cx = TestAppContext::single();
        let (env, _calls) = open_recording(with_lab(&[]), |_| Some(refused()), &mut cx);
        docker_resources(&env, &mut cx);
        show_guest(&env, 101, &mut cx);
        let status = |agent: bool| proxmox_api::GuestStatus {
            status: "running".into(),
            uptime: Some(60),
            cpu: None,
            cpus: Some(2),
            mem: None,
            maxmem: None,
            agent,
        };
        let click = |cx: &mut TestAppContext| {
            view(&env, 101, cx).update(cx, |_, cx| cx.emit(GuestDetailEvent::Ssh(None)));
            cx.run_until_parked();
        };
        let notice = |cx: &mut TestAppContext| env.ws.read_with(cx, |ws, _| ws.notice.clone());

        // No agent.
        data(&env, 101, &mut cx).update(&mut cx, |d, cx| {
            d.set_for_test(Some(status(false)), None, cx)
        });
        click(&mut cx);
        assert!(nodes(&env, &mut cx).is_empty(), "no session");
        assert_eq!(notice(&mut cx).as_deref(), Some(NO_AGENT_TEXT));

        // Refused: Proxmox's text.
        let text = "The API token can't do that on pve.test: Permission check failed \
                    (/vms/101, VM.GuestAgent.Audit)";
        env.ws.update(&mut cx, |ws, _| ws.notice = None);
        data(&env, 101, &mut cx).update(&mut cx, |d, cx| {
            d.set_for_test(
                Some(status(true)),
                Some(Err(AddrFailure::Forbidden(text.into()))),
                cx,
            )
        });
        click(&mut cx);
        assert!(nodes(&env, &mut cx).is_empty(), "no session");
        assert_eq!(notice(&mut cx).as_deref(), Some(text));

        // An address clicked is somewhere to go.
        view(&env, 101, &mut cx).update(&mut cx, |_, cx| {
            cx.emit(GuestDetailEvent::Ssh(Some("192.168.1.40".parse().unwrap())))
        });
        cx.run_until_parked();
        assert_eq!(nodes(&env, &mut cx).len(), 1);
    }

    /// M2: with an override set, the Summary's SSH opens even with no
    /// address known.
    #[test]
    fn detail_ssh_with_override_opens() {
        let mut cx = TestAppContext::single();
        let (env, calls) = open_recording(with_lab(&[]), |_| Some(refused()), &mut cx);
        docker_resources(&env, &mut cx);
        show_guest(&env, 101, &mut cx);
        let status = proxmox_api::GuestStatus {
            status: "running".into(),
            uptime: Some(60),
            cpu: None,
            cpus: Some(2),
            mem: None,
            maxmem: None,
            agent: false,
        };
        data(&env, 101, &mut cx).update(&mut cx, |d, cx| d.set_for_test(Some(status), None, cx));
        let settings = crate::settings::GuestSettings {
            user: None,
            address: Some("10.9.9.9".into()),
        };
        servers(&env, &mut cx).update(&mut cx, |s, cx| {
            s.set_guest_settings("s1", 101, settings, cx)
        });
        view(&env, 101, &mut cx).update(&mut cx, |_, cx| cx.emit(GuestDetailEvent::Ssh(None)));
        cx.run_until_parked();
        assert_eq!(nodes(&env, &mut cx).len(), 1);
        wait_until(&mut cx, "the override", |_| !calls_now(&calls).is_empty());
        assert_eq!(calls_now(&calls), ["root@10.9.9.9:22"]);
    }

    /// SSH to a guest without its detail tab (the menu): one status,
    /// addresses and config fetch finds the addresses; no tab opens.
    #[test]
    fn ssh_without_tab_fetches_once() {
        use proxmox_api::test_support::{ok, reply, self_signed, serve_http};

        let leaf = self_signed(&["pve.test"]);
        let server = crate::runtime::tokio().block_on(serve_http(&leaf, |r| {
            let path = r.target.split('?').next().unwrap_or_default().to_owned();
            if path.ends_with("/status/current") {
                ok(r#"{"data":{"status":"running","uptime":60,"cpus":2}}"#)
            } else if path.ends_with("/interfaces") {
                ok(r#"{"data":[{"name":"eth0","inet":"192.168.1.40/24"}]}"#)
            } else if path.ends_with("/config") {
                ok(r#"{"data":{"digest":"abc","net0":"name=eth0,ip=10.0.0.5/24"}}"#)
            } else {
                reply("404 Not Found", r#"{"data":null}"#)
            }
        }));
        let mut config = lab();
        config.host = "127.0.0.1".into();
        config.port = server.addr.port();
        config.record_trust(proxmox_api::tls::Fingerprint::of_der(&leaf.cert), false);
        let mut settings = Settings::default();
        settings.upsert_server(config);
        let mut cx = TestAppContext::single();
        let (env, calls) = open_recording(settings, |_| Some(refused()), &mut cx);
        servers(&env, &mut cx).update(&mut cx, |s, cx| {
            s.set_client_for_test("s1", cx);
            s.set_resources_for_test(
                "s1",
                vec![guest_row(
                    proxmox_api::GuestKind::Lxc,
                    101,
                    "web",
                    "running",
                )],
                cx,
            );
        });
        ssh_to(&env, 101, None, &mut cx);
        wait_until(&mut cx, "both addresses refused", |cx| {
            matches!(state_of(&env, 0, cx), NodeState::Disconnected { .. })
        });
        assert_eq!(
            calls_now(&calls),
            ["root@192.168.1.40:22", "root@10.0.0.5:22"]
        );
        assert!(
            env.ws
                .read_with(&cx, |ws, _| ws.overviews.guest("s1", 101).is_none()),
            "no overview"
        );
        let asked: Vec<String> = server
            .requests()
            .iter()
            .filter(|r| r.target.contains("/lxc/101/"))
            .map(|r| r.target.rsplit('/').next().unwrap().to_owned())
            .collect();
        assert_eq!(asked, ["current", "interfaces", "config"]);
        servers(&env, &mut cx).update(&mut cx, |s, cx| s.remove("s1", cx));
        cx.run_until_parked();
        crate::runtime::tokio().block_on(server.stop());
    }

    // ---- the Terminal panel ----

    /// A tmux on the far end of a fake channel: it answers every command
    /// the node writes (one window @0 holding pane %0) and keeps the lines.
    struct FakeTmux {
        pty: xorp_ssh::FakePty,
        number: u64,
    }

    impl FakeTmux {
        /// Answers what the node wrote since last time; those lines.
        fn answer(&mut self) -> Vec<String> {
            let bytes = self.pty.written();
            let text = String::from_utf8_lossy(&bytes).into_owned();
            let mut reply = String::new();
            let mut lines = Vec::new();
            for line in text.lines() {
                self.number += 1;
                let n = self.number;
                let body = if line.starts_with("list-windows") {
                    "@0 0 b25d,80x24,0,0,0 1 bash\n"
                } else if line.starts_with("list-panes") {
                    "%0 @0 1\n"
                } else {
                    ""
                };
                reply.push_str(&format!("%begin 1 {n} 1\n{body}%end 1 {n} 1\n"));
                lines.push(line.to_owned());
            }
            if !reply.is_empty() {
                self.pty.output(reply.as_bytes());
            }
            lines
        }

        /// Runs the app and answers until nothing more is written; every
        /// line written meanwhile.
        fn settle(&mut self, cx: &mut VisualTestContext) -> Vec<String> {
            let mut all = Vec::new();
            let mut quiet = 0;
            for _ in 0..40 {
                cx.executor().advance_clock(Duration::from_millis(50));
                cx.run_until_parked();
                let lines = self.answer();
                if lines.is_empty() {
                    quiet += 1;
                    if quiet == 2 {
                        break;
                    }
                } else {
                    quiet = 0;
                }
                all.extend(lines);
            }
            all
        }
    }

    fn resizes(lines: &[String]) -> Vec<String> {
        lines
            .iter()
            .filter(|l| l.starts_with("refresh-client -C"))
            .cloned()
            .collect()
    }

    /// Adds an SSH node attached to a [`FakeTmux`] and shows it, focused.
    fn fake_node(env: &Env, vcx: &mut VisualTestContext) -> FakeTmux {
        let (channel, pty) = xorp_ssh::PtyChannel::fake();
        env.window
            .update(vcx, |ws, window, cx| {
                let node =
                    cx.new(|cx| NodeSession::attach_for_test("fake".into(), channel, window, cx));
                ws.push_node(node, false, window, cx);
                ws.rebuild(Some, window, cx);
                ws.show_node(ws.nodes.len() - 1, window, cx);
            })
            .unwrap();
        let mut tmux = FakeTmux { pty, number: 0 };
        tmux.settle(vcx);
        let index = env.ws.read_with(vcx, |ws, _| ws.nodes.len() - 1);
        assert_eq!(
            env.ws
                .read_with(vcx, |ws, cx| ws.nodes[index].node.read(cx).state.clone()),
            NodeState::Attached
        );
        tmux
    }

    /// A lost session: the veil and the Disconnected bar cover the whole
    /// terminal area, its padding included, so no undimmed edge shows.
    #[test]
    fn disconnected_veil_and_bar_span_the_terminal_area() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let mut tmux = fake_node(&env, &mut vcx);
        tmux.pty.lose("connection lost");
        tmux.settle(&mut vcx);
        assert!(matches!(
            env.ws
                .read_with(&vcx, |ws, cx| ws.nodes[0].node.read(cx).state.clone()),
            NodeState::Disconnected { .. }
        ));
        let strip = vcx.debug_bounds("terminal-strip").expect("strip drawn");
        let content = vcx.debug_bounds("terminal-content").unwrap();
        let veil = vcx.debug_bounds("terminal-veil").expect("veil drawn");
        assert_eq!(veil.left(), strip.left());
        assert_eq!(veil.right(), strip.right());
        assert_eq!(veil.top(), strip.bottom());
        assert!(veil.bottom() >= content.bottom());
        let bar = vcx.debug_bounds("terminal-banner").expect("bar drawn");
        assert_eq!(bar.left(), strip.left());
        assert_eq!(bar.right(), strip.right());
        assert_eq!(bar.bottom(), veil.bottom());
    }

    /// A tab's close button on a live tmux tab closes that tmux window,
    /// and the press doesn't select the tab first.
    #[test]
    fn tab_close_button_kills_the_tmux_window() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let mut tmux = fake_node(&env, &mut vcx);
        let id = env.ws.read_with(&vcx, |ws, _| match ws.order.first() {
            Some(TabKey::Window { window, .. }) => *window,
            other => panic!("expected a tmux tab, got {other:?}"),
        });
        let button = vcx
            .debug_bounds("tab-close-0")
            .expect("close button laid out");
        vcx.simulate_click(button.center(), gpui::Modifiers::none());
        let written = tmux.settle(&mut vcx);
        assert!(
            written.iter().any(|l| l == &format!("kill-window -t {id}")),
            "{written:?}"
        );
    }

    /// The close button on an inactive tab closes that tab's tmux window.
    #[test]
    fn inactive_tab_close_button_kills_its_window() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let mut first = fake_node(&env, &mut vcx);
        let mut second = fake_node(&env, &mut vcx);
        assert_eq!(env.ws.read_with(&vcx, |ws, _| ws.active), Some(1));
        let button = vcx
            .debug_bounds("tab-close-0")
            .expect("close button laid out");
        vcx.simulate_mouse_move(button.center(), None, gpui::Modifiers::none());
        vcx.simulate_click(button.center(), gpui::Modifiers::none());
        let written = first.settle(&mut vcx);
        second.settle(&mut vcx);
        assert!(
            written.iter().any(|l| l == "kill-window -t @0"),
            "{written:?}"
        );
        // The press closed the tab without selecting it first.
        assert_eq!(env.ws.read_with(&vcx, |ws, _| ws.active), Some(1));
    }

    /// Closing a node's last window from its tab closes the node once the
    /// session ends: no reconnect tab is left to close a second time.
    #[test]
    fn closing_the_last_window_closes_the_node() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let mut tmux = fake_node(&env, &mut vcx);
        let button = vcx
            .debug_bounds("tab-close-0")
            .expect("close button laid out");
        vcx.simulate_mouse_move(button.center(), None, gpui::Modifiers::none());
        vcx.simulate_click(button.center(), gpui::Modifiers::none());
        tmux.settle(&mut vcx);
        tmux.pty.output(b"%window-close @0\n%exit\n");
        tmux.settle(&mut vcx);
        assert!(env.ws.read_with(&vcx, |ws, _| ws.nodes.is_empty()));
    }

    /// The fake node's pane %0.
    fn fake_pane(env: &Env, vcx: &mut VisualTestContext) -> Entity<crate::terminal::TerminalPane> {
        env.ws.read_with(vcx, |ws, cx| {
            let node = ws.nodes.last().unwrap().node.read(cx);
            node.pane(PaneId(0)).expect("pane %0 exists")
        })
    }

    fn pane_focused(env: &Env, vcx: &mut VisualTestContext) -> bool {
        let pane = fake_pane(env, vcx);
        env.window
            .update(vcx, |_, window, cx| {
                pane.focus_handle(cx).is_focused(window)
            })
            .unwrap()
    }

    fn sidebar_has_focus(env: &Env, vcx: &mut VisualTestContext) -> bool {
        env.window
            .update(vcx, |ws, window, cx| {
                ws.sidebar.focus_handle(cx).contains_focused(window, cx)
            })
            .unwrap()
    }

    /// The sizes the workspace gave the fake node since the last call.
    fn size_calls(env: &Env, vcx: &mut VisualTestContext) -> Vec<TermSize> {
        let node = env
            .ws
            .read_with(vcx, |ws, _| ws.nodes.last().unwrap().node.clone());
        node.update(vcx, |n, _| std::mem::take(&mut n.size_calls))
    }

    /// Review Focus #1: ⌘J hides the bottom dock holding Terminal; the
    /// session stays attached and is given no size, even when the window
    /// is resized meanwhile. ⌘J shows it again: exactly one size, the
    /// panel body's (tmux hears it only if it changed).
    #[test]
    fn hidden_terminal_keeps_sessions_and_resizes_once_on_show() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let mut tmux = fake_node(&env, &mut vcx);
        assert!(env.ws.read_with(&vcx, |ws, _| ws.terminal_shown()));
        tmux.settle(&mut vcx);
        size_calls(&env, &mut vcx);

        // Hidden and shown again at the same size.
        vcx.simulate_keystrokes("cmd-j");
        let written = tmux.settle(&mut vcx);
        assert!(!env.ws.read_with(&vcx, |ws, _| ws.terminal_shown()));
        assert_eq!(state_of_entity(&env, &mut vcx), NodeState::Attached);
        assert_eq!(size_calls(&env, &mut vcx), vec![]);
        assert_eq!(resizes(&written), Vec::<String>::new());
        vcx.simulate_keystrokes("cmd-j");
        let written = tmux.settle(&mut vcx);
        let size = env.ws.read_with(&vcx, |ws, _| ws.content_size).unwrap();
        assert_eq!(size_calls(&env, &mut vcx), vec![size]);
        assert_eq!(resizes(&written), Vec::<String>::new(), "unchanged");

        // Hidden, the window resized, then shown.
        vcx.simulate_keystrokes("cmd-j");
        vcx.simulate_resize(gpui::size(px(1400.), px(1000.)));
        let written = tmux.settle(&mut vcx);
        assert_eq!(size_calls(&env, &mut vcx), vec![], "hidden: no size");
        assert_eq!(resizes(&written), Vec::<String>::new());
        vcx.simulate_keystrokes("cmd-j");
        let written = tmux.settle(&mut vcx);
        assert!(env.ws.read_with(&vcx, |ws, _| ws.terminal_shown()));
        let new = env.ws.read_with(&vcx, |ws, _| ws.content_size).unwrap();
        assert_ne!(new, size);
        assert_eq!(size_calls(&env, &mut vcx), vec![new]);
        assert_eq!(
            resizes(&written),
            vec![format!("refresh-client -C {}x{}", new.cols, new.rows)]
        );
        assert_eq!(state_of_entity(&env, &mut vcx), NodeState::Attached);

        // A window off screen is not shown either.
        vcx.simulate_visibility_change(gpui::WindowVisibility::Hidden);
        vcx.simulate_resize(gpui::size(px(1200.), px(900.)));
        tmux.settle(&mut vcx);
        assert!(!env.ws.read_with(&vcx, |ws, _| ws.terminal_shown()));
        assert_eq!(size_calls(&env, &mut vcx), vec![], "off screen: no size");
        vcx.simulate_visibility_change(gpui::WindowVisibility::Visible);
        tmux.settle(&mut vcx);
        let last = env.ws.read_with(&vcx, |ws, _| ws.content_size).unwrap();
        assert_eq!(size_calls(&env, &mut vcx), vec![last]);
    }

    fn state_of_entity(env: &Env, vcx: &mut VisualTestContext) -> NodeState {
        env.ws.read_with(vcx, |ws, cx| {
            ws.nodes.last().unwrap().node.read(cx).state.clone()
        })
    }

    /// Terminal moved to the left dock is drawn there with its session
    /// still attached, resized once to its new body.
    #[test]
    fn moving_terminal_left_keeps_sessions() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let mut tmux = fake_node(&env, &mut vcx);
        tmux.settle(&mut vcx);
        size_calls(&env, &mut vcx);

        env.window
            .update(&mut vcx, |ws, _, cx| {
                ws.move_panel(PanelId::Terminal, DockSide::Left, cx)
            })
            .unwrap();
        let written = tmux.settle(&mut vcx);
        env.ws.read_with(&vcx, |ws, _| {
            assert_eq!(ws.shown_panel(DockSide::Left), Some(PanelId::Terminal));
            assert!(ws.terminal_shown());
            assert_eq!(ws.nodes.len(), 1);
        });
        assert_eq!(state_of_entity(&env, &mut vcx), NodeState::Attached);
        assert_eq!(resizes(&written).len(), 1, "{written:?}");
        let size = env.ws.read_with(&vcx, |ws, _| ws.content_size).unwrap();
        assert_eq!(size_calls(&env, &mut vcx), vec![size], "once");
        assert_eq!(
            saved_layout(&env).left.panels,
            vec![PanelId::Resources, PanelId::Terminal]
        );
    }

    /// ⌘T in the centre does nothing; in the Terminal panel it opens a
    /// tmux window.
    #[test]
    fn terminal_commands_need_terminal_focus() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let mut tmux = fake_node(&env, &mut vcx);
        tmux.settle(&mut vcx);
        let new_windows =
            |lines: &[String]| lines.iter().filter(|l| l.starts_with("new-window")).count();

        env.window
            .update(&mut vcx, |ws, window, cx| {
                window.focus(&ws.centre_focus, cx)
            })
            .unwrap();
        vcx.simulate_keystrokes("cmd-t cmd-d cmd-shift-d");
        let written = tmux.settle(&mut vcx);
        assert_eq!(new_windows(&written), 0, "{written:?}");
        assert!(
            !written.iter().any(|l| l.starts_with("split-window")),
            "{written:?}"
        );

        env.window
            .update(&mut vcx, |ws, window, cx| {
                ws.show_terminal(true, window, cx)
            })
            .unwrap();
        vcx.run_until_parked();
        assert!(pane_focused(&env, &mut vcx));
        vcx.simulate_keystrokes("cmd-t");
        let written = tmux.settle(&mut vcx);
        assert_eq!(new_windows(&written), 1, "{written:?}");
    }

    /// Review Focus #5: Esc in a focused pane goes to the shell, as
    /// `\x1b`, and focus stays.
    #[test]
    fn esc_in_terminal_goes_to_shell() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let mut tmux = fake_node(&env, &mut vcx);
        tmux.settle(&mut vcx);
        assert!(pane_focused(&env, &mut vcx));

        vcx.simulate_keystrokes("escape");
        let written = tmux.settle(&mut vcx);
        assert_eq!(
            written
                .iter()
                .filter(|l| l.starts_with("send-keys"))
                .collect::<Vec<_>>(),
            vec!["send-keys -H -t %0 1b"]
        );
        assert!(pane_focused(&env, &mut vcx), "focus stays on the pane");
    }

    /// ⌃` from outside shows Terminal and focuses its pane; from inside
    /// it goes to the centre: the shown overview's own focus.
    #[test]
    fn ctrl_backtick_toggles_terminal_focus() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_guests(&env, "s1", &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let mut tmux = fake_node(&env, &mut vcx);
        tmux.settle(&mut vcx);
        vcx.simulate_keystrokes("cmd-j");
        assert!(!env.ws.read_with(&vcx, |ws, _| ws.terminal_shown()));
        assert!(!pane_focused(&env, &mut vcx));

        vcx.simulate_keystrokes("ctrl-`");
        assert!(env.ws.read_with(&vcx, |ws, _| ws.terminal_shown()));
        assert!(pane_focused(&env, &mut vcx));

        vcx.simulate_keystrokes("ctrl-`");
        assert!(!pane_focused(&env, &mut vcx));
        let centre = env.ws.read_with(&vcx, |ws, _| ws.centre_focus.clone());
        assert!(
            overview_focused(&env, |_| centre.clone(), &mut vcx),
            "the server's page, in the centre"
        );
        assert!(
            env.ws.read_with(&vcx, |ws, _| ws.terminal_shown()),
            "the panel stays"
        );

        select(&env, guest_key(101), &mut vcx);
        vcx.simulate_keystrokes("ctrl-`");
        assert!(pane_focused(&env, &mut vcx));
        vcx.simulate_keystrokes("ctrl-`");
        let guest = view(&env, 101, &mut vcx);
        assert!(overview_focused(
            &env,
            |cx| guest.focus_handle(cx),
            &mut vcx
        ));
    }

    /// Esc in Resources goes to the centre (spec Goal 5), even when the
    /// Terminal was the last place focused.
    #[test]
    fn esc_in_resources_focuses_the_centre() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_guests(&env, "s1", &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let mut tmux = fake_node(&env, &mut vcx);
        tmux.settle(&mut vcx);
        assert!(pane_focused(&env, &mut vcx));
        select_row(&env, &guest_key(101), &mut vcx);
        vcx.simulate_keystrokes("escape");
        tmux.settle(&mut vcx);
        assert!(!pane_focused(&env, &mut vcx));
        let guest = view(&env, 101, &mut vcx);
        assert!(overview_focused(
            &env,
            |cx| guest.focus_handle(cx),
            &mut vcx
        ));
        assert_eq!(env.ws.read_with(&vcx, |ws, _| ws.zone), Zone::Centre);
    }

    /// ⌘1 from the sidebar, with the bottom dock hidden, shows Terminal and
    /// focuses its first tab.
    #[test]
    fn cmd_digit_from_sidebar_focuses_terminal_tab() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let mut tmux = fake_node(&env, &mut vcx);
        tmux.settle(&mut vcx);
        vcx.simulate_keystrokes("cmd-j cmd-0");
        assert!(sidebar_has_focus(&env, &mut vcx));

        vcx.simulate_keystrokes("cmd-1");
        assert!(env.ws.read_with(&vcx, |ws, _| ws.terminal_shown()));
        assert_eq!(env.ws.read_with(&vcx, |ws, _| ws.active), Some(0));
        assert!(pane_focused(&env, &mut vcx));

        vcx.simulate_keystrokes("cmd-0 cmd-}");
        assert!(pane_focused(&env, &mut vcx), "the step keys too");
    }

    /// The `⌄` menu lists the open sessions, then Connect via SSH…; a
    /// session opens a window in it, Connect opens the connect overlay. It
    /// is one overlay at a time. `+` with no session connects.
    #[test]
    fn plus_menu_lists_sessions_and_connect() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[OpenNode::Ssh("pve1".into())]), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let mut tmux = fake_node(&env, &mut vcx);
        tmux.settle(&mut vcx);
        let open_menu = |vcx: &mut VisualTestContext| {
            env.window
                .update(vcx, |ws, window, cx| {
                    ws.open_session_menu(point(px(300.), px(300.)), window, cx)
                })
                .unwrap();
            vcx.run_until_parked();
        };
        open_menu(&mut vcx);
        let labels = env.ws.read_with(&vcx, |ws, cx| {
            ws.session_menu.as_ref().map(|m| m.view.read(cx).labels())
        });
        assert_eq!(
            labels,
            Some(vec![
                "pve1".to_owned(),
                "fake".to_owned(),
                "Connect via SSH…".to_owned()
            ])
        );
        assert!(env.ws.read_with(&vcx, |ws, _| ws.modal_open()));
        vcx.simulate_keystrokes("cmd-shift-n");
        env.ws.read_with(&vcx, |ws, _| {
            assert!(ws.session_menu.is_none(), "one overlay at a time");
            assert!(matches!(ws.overlay, Some(Overlay::AddServer { .. })));
        });
        vcx.simulate_keystrokes("escape");
        assert!(env.ws.read_with(&vcx, |ws, _| ws.overlay.is_none()));

        open_menu(&mut vcx);
        let menu = env
            .ws
            .read_with(&vcx, |ws, _| ws.session_menu.as_ref().unwrap().view.clone());
        menu.update(&mut vcx, |m, cx| m.choose(1, cx));
        let written = tmux.settle(&mut vcx);
        assert_eq!(
            written
                .iter()
                .filter(|l| l.starts_with("new-window"))
                .count(),
            1,
            "{written:?}"
        );
        assert!(env.ws.read_with(&vcx, |ws, _| ws.session_menu.is_none()));

        open_menu(&mut vcx);
        let menu = env
            .ws
            .read_with(&vcx, |ws, _| ws.session_menu.as_ref().unwrap().view.clone());
        menu.update(&mut vcx, |m, cx| m.choose(2, cx));
        vcx.run_until_parked();
        env.ws.read_with(&vcx, |ws, _| {
            assert!(ws.session_menu.is_none());
            assert!(matches!(ws.overlay, Some(Overlay::Connect { .. })));
        });

        let env = open(with_lab(&[]), &mut cx);
        env.window
            .update(&mut cx, |ws, window, cx| ws.plus(window, cx))
            .unwrap();
        assert!(env.ws.read_with(&cx, |ws, _| matches!(
            ws.overlay,
            Some(Overlay::Connect { .. })
        )));
    }

    /// A press on a bare spot of the Terminal panel's strip leaves focus
    /// on the pane (the panel div takes it, then hands it on).
    #[test]
    fn strip_click_keeps_pane_focused() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_guests(&env, "s1", &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let mut tmux = fake_node(&env, &mut vcx);
        tmux.settle(&mut vcx);
        assert!(pane_focused(&env, &mut vcx));
        let strip = vcx.debug_bounds("terminal-strip").expect("strip drawn");
        // Past the one tab, before `+` and `⌄`.
        let at = point(strip.right() - px(100.), strip.center().y);
        vcx.simulate_click(at, gpui::Modifiers::none());
        tmux.settle(&mut vcx);
        assert!(pane_focused(&env, &mut vcx), "the pane keeps focus");
        vcx.simulate_keystrokes("x");
        let written = tmux.settle(&mut vcx);
        assert!(
            written.iter().any(|l| l == "send-keys -H -t %0 78"),
            "{written:?}"
        );
    }

    /// A dock has no header: the Terminal strip is the bottom dock's first
    /// row, just under its 1 px top border.
    #[test]
    fn docks_have_no_header() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        vcx.run_until_parked();
        let dock = vcx.debug_bounds("dock-bottom").expect("dock drawn");
        let strip = vcx.debug_bounds("terminal-strip").expect("strip drawn");
        assert_eq!(strip.top(), dock.top() + px(1.), "{strip:?} in {dock:?}");
    }

    /// The Terminal strip, its background and its bottom line run the
    /// dock's full width, under `+` and `⌄` too; the buttons are 22 px
    /// squares centred in the 30 px row, above its 1 px line.
    #[test]
    fn terminal_strip_spans_dock_width() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        vcx.run_until_parked();
        let dock = vcx.debug_bounds("dock-bottom").expect("dock drawn");
        let strip = vcx.debug_bounds("terminal-strip").expect("strip drawn");
        assert_eq!(strip.left(), dock.left());
        assert_eq!(strip.size.width, dock.size.width);
        assert_eq!(f32::from(strip.size.height), TAB_BAR_HEIGHT);
        let row_centre = strip.top() + (strip.size.height - px(1.)) / 2.;
        for id in ["terminal-plus", "terminal-sessions"] {
            let b = vcx.debug_bounds(id).expect("button drawn");
            assert_eq!(f32::from(b.size.width), 22., "{id}");
            assert_eq!(f32::from(b.size.height), 22., "{id}");
            assert_eq!(b.center().y, row_centre, "{id} centred");
            assert!(b.right() <= strip.right(), "{id}");
        }
    }

    /// The terminal's text area sits inside the panel's padding: 10 px
    /// from each side, 4 px under the tab row.
    #[test]
    fn terminal_content_is_padded() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        vcx.run_until_parked();
        let strip = vcx.debug_bounds("terminal-strip").expect("strip drawn");
        let content = vcx.debug_bounds("terminal-content").expect("content drawn");
        assert_eq!(content.left(), strip.left() + px(10.));
        assert_eq!(content.right(), strip.right() - px(10.));
        assert_eq!(content.top(), strip.bottom() + px(4.));
    }

    /// Dragging the bottom dock's edge across several cells sizes tmux
    /// once, on release, at the final size.
    #[test]
    fn dock_drag_resizes_tmux_once_on_release() {
        use gpui::Modifiers;

        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let mut tmux = fake_node(&env, &mut vcx);
        tmux.settle(&mut vcx);
        size_calls(&env, &mut vcx);
        let before = env.ws.read_with(&vcx, |ws, _| ws.content_size).unwrap();
        let top = env
            .window
            .update(&mut vcx, |ws, window, _| {
                let h = ws.frame_height(window);
                TITLE_BAR_HEIGHT + h - ws.layout.size(DockSide::Bottom, h)
            })
            .unwrap();
        let at = |y: f32| point(px(600.), px(y));
        let left = Some(MouseButton::Left);

        vcx.simulate_mouse_down(at(top), MouseButton::Left, Modifiers::none());
        let mut written = Vec::new();
        for step in 1..=4 {
            vcx.simulate_mouse_move(at(top - 40. * step as f32), left, Modifiers::none());
            written.extend(tmux.settle(&mut vcx));
        }
        assert_ne!(
            env.ws.read_with(&vcx, |ws, _| ws.content_size).unwrap(),
            before,
            "the body grew"
        );
        assert_eq!(size_calls(&env, &mut vcx), vec![], "held mid-drag");
        assert_eq!(resizes(&written), Vec::<String>::new());

        vcx.simulate_mouse_up(at(top - 160.), MouseButton::Left, Modifiers::none());
        let written = tmux.settle(&mut vcx);
        let size = env.ws.read_with(&vcx, |ws, _| ws.content_size).unwrap();
        assert_eq!(size_calls(&env, &mut vcx), vec![size]);
        assert_eq!(
            resizes(&written),
            vec![format!("refresh-client -C {}x{}", size.cols, size.rows)]
        );
    }

    /// Tasks docked into Terminal's dock hides Terminal: the focus the
    /// panel menu gives back, on the pane, moves out of the hidden panel.
    #[test]
    fn panel_menu_move_hiding_focused_panel_gives_focus_back() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let mut tmux = fake_node(&env, &mut vcx);
        env.window
            .update(&mut vcx, |ws, _, cx| {
                ws.move_panel(PanelId::Tasks, DockSide::Right, cx)
            })
            .unwrap();
        env.window
            .update(&mut vcx, |ws, window, cx| {
                ws.show_terminal(true, window, cx)
            })
            .unwrap();
        tmux.settle(&mut vcx);
        assert!(pane_focused(&env, &mut vcx));

        env.window
            .update(&mut vcx, |ws, window, cx| {
                ws.open_panel_menu(PanelId::Tasks, px(400.), window, cx)
            })
            .unwrap();
        vcx.run_until_parked();
        vcx.dispatch_action(DockBottom);
        tmux.settle(&mut vcx);
        assert!(
            env.ws
                .read_with(&vcx, |ws, _| ws.panel_shown(PanelId::Tasks))
        );
        assert!(!env.ws.read_with(&vcx, |ws, _| ws.terminal_shown()));
        let (in_terminal, in_centre) = env
            .window
            .update(&mut vcx, |ws, window, cx| {
                (
                    ws.terminal_focus.contains_focused(window, cx),
                    ws.centre_target(cx).is_focused(window),
                )
            })
            .unwrap();
        assert!(!in_terminal, "not left in the hidden panel");
        assert!(in_centre);
    }

    /// A node added while Terminal is hidden is given no size, but its
    /// attach will start at the panel's last size.
    #[test]
    fn node_added_while_hidden_attaches_at_last_size() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        vcx.run_until_parked();
        let size = env
            .ws
            .read_with(&vcx, |ws, _| ws.content_size)
            .expect("measured");
        vcx.simulate_keystrokes("cmd-j");
        let node = env
            .window
            .update(&mut vcx, |ws, window, cx| {
                let node = cx.new(|_| NodeSession::waiting(tree_origin("pve1"), String::new()));
                ws.push_node(node.clone(), false, window, cx);
                node
            })
            .unwrap();
        node.read_with(&vcx, |n, _| {
            assert_eq!(n.client_size(), size);
            assert!(n.size_calls.is_empty(), "nothing sent");
        });
    }

    /// ⌃` from Terminal while the bottom dock is maximized: the centre
    /// isn't drawn, so the dock is restored first, then the overview
    /// takes focus.
    #[test]
    fn ctrl_backtick_while_maximized() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_guests(&env, "s1", &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let mut tmux = fake_node(&env, &mut vcx);
        select(&env, guest_key(101), &mut vcx);
        vcx.simulate_keystrokes("cmd-shift-escape");
        tmux.settle(&mut vcx);
        assert!(env.ws.read_with(&vcx, |ws, _| ws.maximized()));
        assert!(pane_focused(&env, &mut vcx));

        vcx.simulate_keystrokes("ctrl-`");
        tmux.settle(&mut vcx);
        assert!(!env.ws.read_with(&vcx, |ws, _| ws.maximized()));
        assert!(!saved_layout(&env).bottom_maximized);
        assert!(vcx.debug_bounds("centre").is_some(), "centre drawn");
        let guest = view(&env, 101, &mut vcx);
        assert!(overview_focused(
            &env,
            |cx| guest.focus_handle(cx),
            &mut vcx
        ));
        assert_eq!(env.ws.read_with(&vcx, |ws, _| ws.zone), Zone::Centre);
    }

    /// While the bottom dock is maximized the centre isn't drawn, so the
    /// shown overview doesn't poll; restored, it does again.
    #[test]
    fn maximized_overview_does_not_poll() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_guests(&env, "s1", &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let mut tmux = fake_node(&env, &mut vcx);
        select(&env, guest_key(101), &mut vcx);
        let guest = data(&env, 101, &mut vcx);
        assert!(guest.read_with(&vcx, |d, _| d.visible));

        vcx.simulate_keystrokes("cmd-shift-escape");
        tmux.settle(&mut vcx);
        assert!(env.ws.read_with(&vcx, |ws, _| ws.maximized()));
        assert!(!guest.read_with(&vcx, |d, _| d.visible), "hidden: no polls");

        vcx.simulate_keystrokes("cmd-shift-escape");
        tmux.settle(&mut vcx);
        assert!(!env.ws.read_with(&vcx, |ws, _| ws.maximized()));
        assert!(guest.read_with(&vcx, |d, _| d.visible));
    }

    /// A launch into a saved maximize starts with no overview polling.
    #[test]
    fn maximized_launch_does_not_poll() {
        let mut settings = with_lab(&[]);
        settings.layout.bottom_maximized = true;
        settings.layout.selection = Some(guest_key(101));
        let mut cx = TestAppContext::single();
        let env = open(settings, &mut cx);
        set_guests(&env, "s1", &mut cx);
        assert_eq!(shown(&env, &mut cx), Some(guest_key(101)));
        assert!(env.ws.read_with(&cx, |ws, _| ws.maximized()));
        assert!(!data(&env, 101, &mut cx).read_with(&cx, |d, _| d.visible));
    }

    /// A window notice (a finished task's, say) is drawn while the bottom
    /// dock is maximized, not only in the centre.
    #[test]
    fn notice_drawn_while_maximized() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let mut tmux = fake_node(&env, &mut vcx);
        env.ws.update(&mut vcx, |ws, cx| {
            ws.show_window_notice("Start of web: done".into(), cx)
        });
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("window-notice").is_some(), "drawn");

        vcx.simulate_keystrokes("cmd-shift-escape");
        tmux.settle(&mut vcx);
        assert!(vcx.debug_bounds("centre").is_none());
        let notice = vcx
            .debug_bounds("window-notice")
            .expect("still drawn, maximized");
        assert_eq!(
            f32::from(notice.origin.y),
            TITLE_BAR_HEIGHT + 8.,
            "below the title bar"
        );
        env.ws.update(&mut vcx, |ws, cx| {
            ws.show_window_notice("Stop of web: done".into(), cx)
        });
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("window-notice").is_some(), "a new one too");
    }

    /// A theme notice raised before any window exists (an unknown theme at
    /// startup) is shown once the first window opens.
    #[test]
    fn theme_notice_before_window_is_shown() {
        use crate::theme::global;
        use crate::theme::registry::{Catalog, ThemeDirs, scan};
        use crate::theme::resolve::Appearance;

        let mut cx = TestAppContext::single();
        let tmp = tempfile::tempdir().unwrap();
        let (catalog, errors) = scan(&ThemeDirs::for_home(tmp.path()), &Catalog::default());
        cx.update(|cx| {
            global::init(
                catalog,
                errors,
                settings::ThemeSetting::Static("Nope".into()),
                // The test window's own appearance.
                Appearance::Light,
                cx,
            )
        });
        let env = open(with_lab(&[]), &mut cx);
        let notice = env.ws.read_with(&cx, |ws, _| ws.notice.clone());
        assert_eq!(
            notice.as_deref(),
            Some("Theme “Nope” wasn't found; using Xorp Light.")
        );
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("window-notice").is_some(), "drawn");

        // One raised while the window is open shows too.
        vcx.update(|_, cx| global::set_setting(settings::ThemeSetting::Static("Gone".into()), cx));
        vcx.run_until_parked();
        assert_eq!(
            env.ws.read_with(&vcx, |ws, _| ws.notice.clone()).as_deref(),
            Some("Theme “Gone” wasn't found; using Xorp Light.")
        );
    }

    /// The window's light/dark appearance drives the active theme: GPUI
    /// reports it as the window opens (the test window is light), and a
    /// later change re-resolves.
    #[test]
    fn appearance_change_updates_active_theme() {
        use crate::theme::global::{self, ActiveThemeExt};
        use crate::theme::registry::{Catalog, ThemeDirs, scan};
        use crate::theme::resolve::Appearance;

        let mut cx = TestAppContext::single();
        let tmp = tempfile::tempdir().unwrap();
        let (catalog, errors) = scan(&ThemeDirs::for_home(tmp.path()), &Catalog::default());
        cx.update(|cx| {
            global::init(
                catalog,
                errors,
                settings::ThemeSetting::default(),
                Appearance::Dark,
                cx,
            )
        });
        let name = |cx: &mut TestAppContext| cx.update(|cx| cx.theme().name.to_string());
        assert_eq!(name(&mut cx), "Xorp Dark");
        let env = open(with_lab(&[]), &mut cx);
        assert_eq!(name(&mut cx), "Xorp Light", "the window's own appearance");
        cx.update(|cx| global::set_system_appearance(Appearance::Dark, cx));
        cx.run_until_parked();
        assert_eq!(name(&mut cx), "Xorp Dark");
        assert_eq!(env.ws.read_with(&cx, |ws, _| ws.notice.clone()), None);
    }

    /// First launch with a server and no saved sessions: focus starts in
    /// Resources, not the empty Terminal panel.
    #[test]
    fn first_launch_focuses_resources() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        assert!(sidebar_has_focus(&env, &mut vcx));
    }

    /// ... or, with Resources not drawn, the centre.
    #[test]
    fn first_launch_without_resources_focuses_the_centre() {
        let mut settings = with_lab(&[]);
        settings.layout.left.visible = false;
        let mut cx = TestAppContext::single();
        let env = open(settings, &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let centre = env.ws.read_with(&vcx, |ws, _| ws.centre_focus.clone());
        assert!(overview_focused(&env, |_| centre.clone(), &mut vcx));
        assert_eq!(env.ws.read_with(&vcx, |ws, _| ws.zone), Zone::Centre);
    }

    /// A maximize flag with nothing drawn in the bottom dock (Terminal on
    /// the left, no server for Resources or Tasks) is stale: ⌘J clears it
    /// (and saves) though the empty dock itself ignores the key.
    #[test]
    fn toggle_dock_drops_stale_maximize() {
        let mut settings = Settings::default();
        settings.layout.left = crate::settings::DockSettings {
            panels: vec![PanelId::Terminal],
            active: Some(PanelId::Terminal),
            size: None,
            visible: true,
        };
        settings.layout.bottom = crate::settings::DockSettings {
            panels: vec![PanelId::Resources, PanelId::Tasks],
            active: Some(PanelId::Resources),
            size: None,
            visible: true,
        };
        settings.layout.bottom_maximized = true;
        let mut cx = TestAppContext::single();
        let env = open(settings, &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        // A session (so not the full-window form), opened without showing.
        env.window
            .update(&mut vcx, |ws, window, cx| {
                let node = cx.new(|_| NodeSession::waiting(tree_origin("pve1"), String::new()));
                ws.push_node(node, false, window, cx);
            })
            .unwrap();
        env.ws.read_with(&vcx, |ws, _| {
            assert!(ws.layout.bottom_maximized(), "the flag as saved");
            assert!(!ws.maximized(), "nothing to draw: stale");
        });

        vcx.simulate_keystrokes("cmd-j");
        env.ws.read_with(&vcx, |ws, _| {
            assert!(!ws.layout.bottom_maximized(), "cleared");
            assert!(ws.layout.dock(DockSide::Bottom).visible, "not toggled");
        });
        assert!(!saved_layout(&env).bottom_maximized);
    }

    // ---- theme picker ----

    /// The theme state over the built-ins and a dark "Custom": three
    /// themes, sorted Custom, Xorp Dark, Xorp Light. After `open`: the
    /// test window reports a light appearance as it opens.
    fn init_themes(setting: ThemeSetting, system: Appearance, cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = ThemeDirs::for_home(tmp.path());
        std::fs::create_dir_all(&dirs.xorp).unwrap();
        std::fs::write(
            dirs.xorp.join("custom.json"),
            r##"{"name":"F","themes":[{"name":"Custom","appearance":"dark","style":{"background":"#112233"}}]}"##,
        )
        .unwrap();
        let (catalog, errors) = scan(&dirs, &Catalog::default());
        assert!(errors.is_empty(), "{errors:?}");
        let names: Vec<_> = catalog.entries().iter().map(|e| e.name.clone()).collect();
        assert_eq!(names, ["Custom", "Xorp Dark", "Xorp Light"]);
        cx.update(|cx| theme_global::init(catalog, Vec::new(), setting, system, cx));
    }

    fn active_theme(vcx: &mut VisualTestContext) -> Arc<Theme> {
        vcx.update(|_, cx| cx.theme().clone())
    }

    fn theme_picker_open(env: &Env, vcx: &mut VisualTestContext) -> bool {
        env.ws.read_with(vcx, |ws, _| ws.theme_picker.is_some())
    }

    /// The `theme` value in the settings file.
    fn saved_theme(env: &Env) -> Option<serde_json::Value> {
        let json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&env.path).unwrap()).unwrap();
        json.get("theme").cloned()
    }

    /// The names the open picker lists.
    fn picker_rows(env: &Env, vcx: &mut VisualTestContext) -> Vec<String> {
        env.ws.read_with(vcx, |ws, cx| {
            ws.theme_picker
                .as_ref()
                .unwrap()
                .view
                .read(cx)
                .rows(cx)
                .into_iter()
                .map(|(name, _)| name.to_string())
                .collect()
        })
    }

    /// Review Focus 3: ⌘K in a focused terminal clears its scrollback at
    /// once; the ⌘K ⌘T chord is never left pending there.
    #[test]
    fn cmd_k_in_terminal_clears_without_pending() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let _tmux = fake_node(&env, &mut vcx);
        assert!(pane_focused(&env, &mut vcx));
        let pane = fake_pane(&env, &mut vcx);
        assert_eq!(pane.read_with(&vcx, |p, _| p.scrollback_clears), 0);

        vcx.simulate_keystrokes("cmd-k");
        assert_eq!(pane.read_with(&vcx, |p, _| p.scrollback_clears), 1);
        assert!(!vcx.update(|window, _| window.has_pending_keystrokes()));
        assert!(!theme_picker_open(&env, &mut vcx));
    }

    /// ⌘K ⌘T in the resource tree opens the picker, focused; Esc gives
    /// focus back to the tree.
    #[test]
    fn cmd_k_cmd_t_opens_picker_from_tree() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        init_themes(ThemeSetting::default(), Appearance::Dark, &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        vcx.simulate_keystrokes("cmd-0");
        assert!(sidebar_has_focus(&env, &mut vcx));

        vcx.simulate_keystrokes("cmd-k");
        assert!(vcx.update(|window, _| window.has_pending_keystrokes()));
        vcx.simulate_keystrokes("cmd-t");
        assert!(theme_picker_open(&env, &mut vcx));
        assert!(!sidebar_has_focus(&env, &mut vcx));
        let picker_focused = env
            .window
            .update(&mut vcx, |ws, window, cx| {
                ws.theme_picker
                    .as_ref()
                    .unwrap()
                    .view
                    .focus_handle(cx)
                    .contains_focused(window, cx)
            })
            .unwrap();
        assert!(picker_focused);
        assert_eq!(
            picker_rows(&env, &mut vcx),
            ["Custom", "Xorp Dark", "Xorp Light"]
        );

        vcx.simulate_keystrokes("escape");
        assert!(!theme_picker_open(&env, &mut vcx));
        assert!(sidebar_has_focus(&env, &mut vcx), "focus returns");
    }

    /// Review Focus 5: moving previews live; a rescan mid-picker keeps the
    /// preview; Esc restores the theme from before and saves nothing.
    #[test]
    fn picker_previews_on_move_and_esc_restores() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        init_themes(ThemeSetting::default(), Appearance::Dark, &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let before_file = std::fs::read(&env.path).unwrap();
        let before = active_theme(&mut vcx);
        assert_eq!(before.name.as_ref(), "Xorp Dark");

        vcx.simulate_keystrokes("cmd-k cmd-t");
        assert!(theme_picker_open(&env, &mut vcx));
        vcx.simulate_keystrokes("down");
        assert_eq!(active_theme(&mut vcx).name.as_ref(), "Xorp Light");
        vcx.simulate_keystrokes("down");
        let previewed = active_theme(&mut vcx);
        assert_eq!(previewed.name.as_ref(), "Xorp Light", "the last row stays");
        assert_ne!(previewed, before);
        vcx.simulate_keystrokes("up up");
        assert_eq!(active_theme(&mut vcx).name.as_ref(), "Custom");

        // The watcher's rescan, same entries: the preview holds.
        let catalog = vcx.update(|_, cx| cx.global::<ThemeState>().catalog.clone());
        vcx.update(|_, cx| theme_global::set_catalog(catalog, Vec::new(), cx));
        assert_eq!(active_theme(&mut vcx).name.as_ref(), "Custom");
        assert_eq!(picker_rows(&env, &mut vcx).len(), 3);

        vcx.simulate_keystrokes("escape");
        assert!(!theme_picker_open(&env, &mut vcx));
        assert_eq!(active_theme(&mut vcx), before);
        assert_eq!(
            std::fs::read(&env.path).unwrap(),
            before_file,
            "nothing saved"
        );
        assert_eq!(
            vcx.update(|_, cx| cx.global::<ThemeState>().setting.clone()),
            ThemeSetting::default()
        );
    }

    /// Enter with the object form writes the slot of the system's
    /// appearance (dark); `mode` and `light` are left as they were.
    #[test]
    fn picker_enter_saves_current_slot() {
        let mut cx = TestAppContext::single();
        let setting = ThemeSetting::Dynamic {
            mode: ThemeMode::System,
            light: "Xorp Light".into(),
            dark: "Xorp Dark".into(),
        };
        let mut settings = with_lab(&[]);
        settings.set_theme_choice("Xorp Dark", Appearance::Dark);
        assert_eq!(settings.theme, setting);
        let env = open(settings, &mut cx);
        init_themes(setting, Appearance::Dark, &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let kept = Settings::load(&env.path).unwrap().servers;

        vcx.simulate_keystrokes("cmd-k cmd-t up enter");
        assert!(!theme_picker_open(&env, &mut vcx));
        assert_eq!(
            saved_theme(&env),
            Some(serde_json::json!({"mode": "system", "light": "Xorp Light", "dark": "Custom"}))
        );
        assert_eq!(
            Settings::load(&env.path).unwrap().servers,
            kept,
            "the rest kept"
        );
        // Kept: the setting, not a preview, is in force.
        assert_eq!(active_theme(&mut vcx).name.as_ref(), "Custom");
        let state = vcx.update(|_, cx| cx.global::<ThemeState>().setting.clone());
        assert_eq!(
            state,
            ThemeSetting::Dynamic {
                mode: ThemeMode::System,
                light: "Xorp Light".into(),
                dark: "Custom".into(),
            }
        );
        vcx.update(|_, cx| theme_global::set_system_appearance(Appearance::Light, cx));
        assert_eq!(active_theme(&mut vcx).name.as_ref(), "Xorp Light");
        vcx.update(|_, cx| theme_global::set_system_appearance(Appearance::Dark, cx));
        assert_eq!(active_theme(&mut vcx).name.as_ref(), "Custom");
    }

    /// Enter with the string form replaces the string.
    #[test]
    fn picker_enter_replaces_string_form() {
        let mut cx = TestAppContext::single();
        let mut settings: Settings =
            serde_json::from_value(serde_json::json!({"theme": "Xorp Light"})).unwrap();
        settings.upsert_server(lab());
        assert_eq!(settings.theme, ThemeSetting::Static("Xorp Light".into()));
        let setting = settings.theme.clone();
        let env = open(settings, &mut cx);
        init_themes(setting, Appearance::Dark, &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        assert_eq!(active_theme(&mut vcx).name.as_ref(), "Xorp Light");

        vcx.simulate_keystrokes("cmd-k cmd-t up enter");
        assert_eq!(saved_theme(&env), Some(serde_json::json!("Xorp Dark")));
        assert_eq!(active_theme(&mut vcx).name.as_ref(), "Xorp Dark");
        assert_eq!(
            vcx.update(|_, cx| cx.global::<ThemeState>().setting.clone()),
            ThemeSetting::Static("Xorp Dark".into())
        );
    }

    /// Typing filters by case-insensitive substring and highlights (so
    /// previews) the first match; a filter matching nothing leaves the
    /// preview on the last highlighted theme.
    #[test]
    fn picker_filter_is_case_insensitive() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        init_themes(ThemeSetting::default(), Appearance::Dark, &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        vcx.simulate_keystrokes("cmd-k cmd-t");
        vcx.simulate_input("cUs");
        assert_eq!(picker_rows(&env, &mut vcx), ["Custom"]);
        assert_eq!(active_theme(&mut vcx).name.as_ref(), "Custom");
        vcx.simulate_input("zzz");
        assert!(picker_rows(&env, &mut vcx).is_empty());
        assert_eq!(active_theme(&mut vcx).name.as_ref(), "Custom", "stays");
        // Enter with nothing listed keeps the picker open.
        vcx.simulate_keystrokes("enter");
        assert!(theme_picker_open(&env, &mut vcx));
        assert_eq!(saved_theme(&env), None);
    }

    /// A catalog of the built-ins and `names`, all from one family file.
    fn catalog_with(names: &[String]) -> Catalog {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = ThemeDirs::for_home(tmp.path());
        std::fs::create_dir_all(&dirs.xorp).unwrap();
        let themes: Vec<String> = names
            .iter()
            .map(|n| {
                format!(
                    r##"{{"name":"{n}","appearance":"dark","style":{{"background":"#112233"}}}}"##
                )
            })
            .collect();
        std::fs::write(
            dirs.xorp.join("family.json"),
            format!(r#"{{"name":"F","themes":[{}]}}"#, themes.join(",")),
        )
        .unwrap();
        let (catalog, errors) = scan(&dirs, &Catalog::default());
        assert!(errors.is_empty(), "{errors:?}");
        catalog
    }

    /// A rescan that adds a theme shows it in an open picker at once, though
    /// the active theme is unchanged.
    #[test]
    fn open_picker_lists_a_theme_added_by_rescan() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        init_themes(ThemeSetting::default(), Appearance::Dark, &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        vcx.simulate_keystrokes("cmd-k cmd-t");
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("theme-row:Xorp Dark").is_some());
        assert!(vcx.debug_bounds("theme-row:Added").is_none());
        let before = active_theme(&mut vcx);

        let catalog = catalog_with(&["Added".into(), "Custom".into()]);
        vcx.update(|_, cx| theme_global::set_catalog(catalog, Vec::new(), cx));
        vcx.run_until_parked();
        assert_eq!(active_theme(&mut vcx), before, "unchanged");
        assert!(vcx.debug_bounds("theme-row:Added").is_some(), "drawn");
    }

    /// The picker opens scrolled to the active theme, here far down a long
    /// list.
    #[test]
    fn picker_opens_scrolled_to_active_theme() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let names: Vec<String> = (0..40).map(|i| format!("Theme {i:02}")).collect();
        let catalog = catalog_with(&names);
        cx.update(|cx| {
            theme_global::init(
                catalog,
                Vec::new(),
                ThemeSetting::Static("Xorp Light".into()),
                Appearance::Dark,
                cx,
            )
        });
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        vcx.simulate_keystrokes("cmd-k cmd-t");
        vcx.run_until_parked();
        let list = vcx.debug_bounds("theme-list").expect("list drawn");
        let first = vcx.debug_bounds("theme-row:Theme 00").expect("row drawn");
        let active = vcx.debug_bounds("theme-row:Xorp Light").expect("row drawn");
        assert!(first.top() < list.top(), "scrolled: {first:?} {list:?}");
        assert!(
            active.top() >= list.top() && active.bottom() <= list.bottom(),
            "active row visible: {active:?} in {list:?}"
        );
    }

    /// First launch with no server: the full-window add-server form, and a
    /// theme notice raised at startup is drawn over it.
    #[test]
    fn theme_notice_drawn_over_full_window_form() {
        let mut cx = TestAppContext::single();
        init_themes(
            ThemeSetting::Static("Nope".into()),
            Appearance::Light,
            &mut cx,
        );
        let env = open(Settings::default(), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        vcx.run_until_parked();
        env.ws.read_with(&vcx, |ws, _| {
            assert!(ws.full_window());
            assert!(ws.notice.is_some());
        });
        assert!(vcx.debug_bounds("window-notice").is_some(), "drawn");
    }

    /// Closing the last tab with no server brings back the full-window form;
    /// an open theme picker goes, and its preview with it.
    #[test]
    fn last_tab_closed_drops_theme_picker() {
        let mut cx = TestAppContext::single();
        let env = open(Settings::default(), &mut cx);
        init_themes(ThemeSetting::default(), Appearance::Dark, &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        env.window
            .update(&mut vcx, |ws, window, cx| {
                ws.overlay = None;
                let node = cx.new(|_| NodeSession::waiting(tree_origin("pve1"), String::new()));
                ws.push_node(node, true, window, cx);
            })
            .unwrap();
        vcx.run_until_parked();
        let before = active_theme(&mut vcx);
        env.window
            .update(&mut vcx, |ws, window, cx| {
                ws.toggle_theme_picker(&ToggleThemePicker, window, cx)
            })
            .unwrap();
        assert!(theme_picker_open(&env, &mut vcx));
        vcx.simulate_keystrokes("up");
        assert_ne!(active_theme(&mut vcx), before, "previewing");

        env.window
            .update(&mut vcx, |ws, window, cx| ws.remove_node(0, window, cx))
            .unwrap();
        vcx.run_until_parked();
        env.ws.read_with(&vcx, |ws, _| {
            assert!(ws.full_window());
            assert!(ws.overlay.is_some(), "the add-server form");
            assert!(ws.theme_picker.is_none(), "picker dropped");
        });
        assert_eq!(active_theme(&mut vcx), before, "preview dropped");
    }

    /// Opening the picker closes an open menu first; with an overlay open,
    /// ⌘K ⌘T does nothing.
    #[test]
    fn picker_closes_other_overlays_first() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        init_themes(ThemeSetting::default(), Appearance::Dark, &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        env.window
            .update(&mut vcx, |ws, window, cx| {
                ws.open_panel_menu(PanelId::Tasks, px(400.), window, cx)
            })
            .unwrap();
        vcx.run_until_parked();
        assert!(env.ws.read_with(&vcx, |ws, _| ws.panel_menu.is_some()));
        vcx.simulate_keystrokes("cmd-k cmd-t");
        env.ws.read_with(&vcx, |ws, _| {
            assert!(ws.theme_picker.is_some());
            assert!(ws.panel_menu.is_none(), "one at a time");
            assert!(ws.modal_open());
        });
        // While it is open, nothing else opens over it.
        vcx.simulate_keystrokes("cmd-shift-n");
        env.ws.read_with(&vcx, |ws, _| {
            assert!(ws.overlay.is_none());
            assert!(ws.theme_picker.is_some());
        });
        vcx.simulate_keystrokes("escape");
        assert!(!theme_picker_open(&env, &mut vcx));
        // Focus goes back where it was before the menu, not to the menu.
        assert!(sidebar_has_focus(&env, &mut vcx));

        // An overlay open: the chord opens nothing.
        vcx.simulate_keystrokes("cmd-shift-n");
        assert!(env.ws.read_with(&vcx, |ws, _| ws.overlay.is_some()));
        vcx.simulate_keystrokes("cmd-k cmd-t");
        assert!(!theme_picker_open(&env, &mut vcx));
    }
    /// The centre of the status-bar icon for `panel`.
    fn status_icon_centre(
        vcx: &mut VisualTestContext,
        panel: PanelId,
    ) -> gpui::Point<gpui::Pixels> {
        let name = format!("status-icon-{}", panel_name(panel).to_lowercase());
        vcx.debug_bounds(Box::leak(name.into_boxed_str()))
            .expect("status icon drawn")
            .center()
    }

    /// A status-bar click hides the shown panel's dock, then shows it with
    /// that panel active; a side panel's click ends a maximized bottom dock.
    #[test]
    fn status_click_toggles_and_unmaximizes() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let click = |vcx: &mut VisualTestContext, panel| {
            env.window
                .update(vcx, |ws, window, cx| ws.status_click(panel, window, cx))
                .unwrap()
        };
        assert!(
            env.ws
                .read_with(&vcx, |ws, _| ws.panel_shown(PanelId::Terminal))
        );
        click(&mut vcx, PanelId::Terminal);
        assert!(!dock_visible(&env, DockSide::Bottom, &mut vcx));
        click(&mut vcx, PanelId::Terminal);
        assert!(dock_visible(&env, DockSide::Bottom, &mut vcx));
        env.ws.read_with(&vcx, |ws, _| {
            assert!(ws.panel_shown(PanelId::Terminal));
            assert_eq!(
                ws.layout.dock(DockSide::Bottom).active,
                Some(PanelId::Terminal)
            );
        });

        // Hidden with Terminal active: clicking Tasks shows the dock on Tasks.
        click(&mut vcx, PanelId::Terminal);
        click(&mut vcx, PanelId::Tasks);
        env.ws.read_with(&vcx, |ws, _| {
            assert!(ws.layout.dock(DockSide::Bottom).visible);
            assert!(ws.panel_shown(PanelId::Tasks));
            assert!(!ws.panel_shown(PanelId::Terminal));
        });
        // Shown dock, other panel: switches without hiding.
        click(&mut vcx, PanelId::Terminal);
        env.ws.read_with(&vcx, |ws, _| {
            assert!(ws.layout.dock(DockSide::Bottom).visible);
            assert!(ws.panel_shown(PanelId::Terminal));
        });

        // A hidden left dock is shown with Resources active.
        click(&mut vcx, PanelId::Resources);
        assert!(!dock_visible(&env, DockSide::Left, &mut vcx));
        click(&mut vcx, PanelId::Resources);
        env.ws.read_with(&vcx, |ws, _| {
            assert!(ws.layout.dock(DockSide::Left).visible);
            assert!(ws.panel_shown(PanelId::Resources));
        });

        env.window
            .update(&mut vcx, |ws, window, cx| {
                ws.toggle_maximize_bottom(window, cx)
            })
            .unwrap();
        env.ws.read_with(&vcx, |ws, _| {
            assert!(ws.maximized());
            assert!(!ws.panel_shown(PanelId::Resources), "drawn as not shown");
        });
        click(&mut vcx, PanelId::Resources);
        env.ws.read_with(&vcx, |ws, _| {
            assert!(!ws.maximized());
            assert!(ws.panel_shown(PanelId::Resources));
            assert!(
                ws.layout.dock(DockSide::Bottom).visible,
                "restored, not hidden"
            );
        });

        // Nothing while a modal is open.
        env.window
            .update(&mut vcx, |ws, window, cx| {
                ws.open_panel_menu(PanelId::Tasks, px(400.), window, cx)
            })
            .unwrap();
        click(&mut vcx, PanelId::Resources);
        assert!(dock_visible(&env, DockSide::Left, &mut vcx));
    }

    /// The bar draws an icon per available panel, on its dock's side; a
    /// mouse click on one goes through `status_click`.
    #[test]
    fn status_bar_icons_click() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        vcx.run_until_parked();
        let bar = vcx.debug_bounds("status-bar").expect("status bar drawn");
        assert_eq!(f32::from(bar.size.height), 28.);
        assert_eq!(
            f32::from(bar.bottom()),
            viewport_height(&env, &mut vcx),
            "at the window's bottom"
        );
        let resources = status_icon_centre(&mut vcx, PanelId::Resources);
        let terminal = status_icon_centre(&mut vcx, PanelId::Terminal);
        let tasks = status_icon_centre(&mut vcx, PanelId::Tasks);
        let mid = bar.center().x;
        assert!(resources.x < mid);
        assert!(terminal.x > mid && tasks.x > terminal.x);

        vcx.simulate_click(terminal, gpui::Modifiers::none());
        assert!(!dock_visible(&env, DockSide::Bottom, &mut vcx));
        vcx.simulate_click(terminal, gpui::Modifiers::none());
        assert!(dock_visible(&env, DockSide::Bottom, &mut vcx));
    }

    /// A right press on a status icon opens that panel's menu, inside the
    /// window and above the status bar.
    #[test]
    fn status_icon_right_click_opens_panel_menu_on_screen() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        vcx.run_until_parked();
        let at = status_icon_centre(&mut vcx, PanelId::Tasks);
        vcx.simulate_mouse_down(at, MouseButton::Right, gpui::Modifiers::none());
        vcx.run_until_parked();
        assert_eq!(
            env.ws
                .read_with(&vcx, |ws, _| ws.panel_menu.as_ref().map(|m| m.panel)),
            Some(PanelId::Tasks)
        );
        let menu = vcx.debug_bounds("panel-menu").expect("menu drawn");
        let viewport = vcx.update(|w, _| w.viewport_size());
        assert!(f32::from(menu.left()) >= 0. && f32::from(menu.top()) >= 0.);
        assert!(menu.right() <= viewport.width, "{menu:?} in {viewport:?}");
        let bar = vcx.debug_bounds("status-bar").expect("status bar drawn");
        assert!(menu.bottom() <= bar.top(), "opens upward: {menu:?} {bar:?}");
    }

    /// The running count shows on the Tasks icon even with its dock hidden.
    #[test]
    fn tasks_badge_shows_while_hidden() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("status-tasks-badge").is_none());
        servers(&env, &mut cx).update(&mut cx, |s, cx| {
            s.edit_state_for_test(
                "s1",
                |st| {
                    st.track(
                        "pve1",
                        Upid(
                            "UPID:pve1:00000001:00000000:60000001:qmstart:101:root@pam!xorp:"
                                .into(),
                        ),
                        Some(101),
                        std::time::SystemTime::now(),
                        Instant::now(),
                    );
                },
                cx,
            );
        });
        cx.run_until_parked();
        assert_eq!(
            env.ws
                .read_with(&cx, |ws, cx| ws.tasks_panel.read(cx).running_count()),
            1
        );
        env.window
            .update(&mut vcx, |ws, window, cx| {
                ws.toggle_dock(DockSide::Bottom, window, cx)
            })
            .unwrap();
        vcx.run_until_parked();
        assert!(!dock_visible(&env, DockSide::Bottom, &mut vcx));
        assert!(vcx.debug_bounds("status-tasks-badge").is_some());
    }
}
