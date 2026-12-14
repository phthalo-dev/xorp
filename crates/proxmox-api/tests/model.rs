//! Fixtures in tests/fixtures/*_handwritten.json are hand-written from
//! knowledge of Proxmox VE 8/9 output; they are NOT recorded from a server.
use proxmox_api::model::*;
use proxmox_api::upid::Upid;

fn fx(name: &str) -> String {
    std::fs::read_to_string(format!(
        "{}/tests/fixtures/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

#[test]
fn resources_parse_nodes_guests_storage() {
    let r = parse_resources(&fx("resources_handwritten.json")).unwrap();
    assert_eq!(r.len(), 7);
    assert_eq!(
        r[0],
        Resource::Node {
            node: "pve1".into(),
            status: "online".into(),
            cpu: Some(0.0412),
            maxcpu: Some(16),
            mem: Some(8589934592),
            maxmem: Some(68719476736),
            uptime: Some(864000)
        }
    );
    assert_eq!(
        r[1],
        Resource::Guest {
            kind: GuestKind::Qemu,
            vmid: 100,
            node: "pve1".into(),
            name: Some("debian-tpl".into()),
            status: "stopped".into(),
            template: true,
            cpu: Some(0.0),
            maxcpu: Some(2),
            mem: Some(0),
            maxmem: Some(2147483648),
            memhost: None,
            disk: Some(0),
            maxdisk: Some(34359738368),
            netin: Some(0),
            netout: Some(0),
        }
    );
    assert!(matches!(
        &r[2],
        Resource::Guest {
            vmid: 101,
            template: false,
            ..
        }
    ));
    assert!(matches!(
        &r[3],
        Resource::Guest {
            kind: GuestKind::Lxc,
            vmid: 200,
            ..
        }
    ));
    assert!(matches!(
        &r[4],
        Resource::Guest {
            kind: GuestKind::Lxc,
            vmid: 201,
            ..
        }
    ));
    assert_eq!(
        r[6],
        Resource::Storage {
            node: "pve1".into(),
            storage: "local-lvm".into(),
            plugintype: Some("lvmthin".into()),
            disk: Some(10737418240),
            maxdisk: Some(214748364800),
            status: Some("available".into())
        }
    );
    assert_eq!(GuestKind::Qemu.path(), "qemu");
    assert_eq!(GuestKind::Lxc.path(), "lxc");
}

#[test]
fn resources_tolerate_odd_entries() {
    let r = parse_resources(&fx("resources_odd_handwritten.json")).unwrap();
    // pve2, 105, 206, sdn (Other), nfs; the malformed vmid is skipped.
    assert_eq!(r.len(), 5);
    assert_eq!(
        r[0],
        Resource::Node {
            node: "pve2".into(),
            status: "offline".into(),
            cpu: None,
            maxcpu: None,
            mem: None,
            maxmem: None,
            uptime: None
        }
    );
    assert_eq!(
        r[1],
        Resource::Guest {
            kind: GuestKind::Qemu,
            vmid: 105,
            node: "pve1".into(),
            name: None,
            status: "running".into(),
            template: true,
            cpu: None,
            maxcpu: None,
            mem: None,
            maxmem: Some(1073741824),
            memhost: None,
            disk: None,
            maxdisk: None,
            netin: None,
            netout: None,
        }
    );
    assert!(matches!(
        &r[2],
        Resource::Guest {
            vmid: 206,
            template: true,
            ..
        }
    ));
    assert_eq!(r[3], Resource::Other);
    assert!(matches!(
        &r[4],
        Resource::Storage {
            disk: Some(1000),
            maxdisk: Some(2000),
            ..
        }
    ));
    assert!(parse_resources("not json").is_err());
}

#[test]
fn cluster_status_marks_local_node() {
    let c = parse_cluster_status(&fx("cluster_status_cluster_handwritten.json")).unwrap();
    assert_eq!(
        c.nodes,
        vec![
            ClusterNode {
                name: "pve1".into(),
                ip: Some("192.168.1.11".into()),
                local: true,
                online: true
            },
            ClusterNode {
                name: "pve2".into(),
                ip: Some("192.168.1.12".into()),
                local: false,
                online: false
            },
        ]
    );
    let s = parse_cluster_status(&fx("cluster_status_standalone_handwritten.json")).unwrap();
    assert_eq!(
        s.nodes,
        vec![ClusterNode {
            name: "pve".into(),
            ip: Some("10.0.0.5".into()),
            local: true,
            online: true
        }]
    );
}

#[test]
fn cluster_tasks_parse_running_and_done() {
    let t = parse_cluster_tasks(&fx("cluster_tasks_handwritten.json")).unwrap();
    assert_eq!(t.len(), 3);
    assert_eq!(t[0].kind, "qmstart");
    assert_eq!(t[0].id.as_deref(), Some("101"));
    assert_eq!(t[0].endtime, None);
    assert_eq!(t[0].status, None);
    assert_eq!(t[0].starttime, 1738731520);
    assert_eq!(t[0].upid.node(), Some("pve1"));
    assert_eq!(t[1].status.as_deref(), Some("OK"));
    assert_eq!(t[1].endtime, Some(1738727500));
    assert_eq!(t[1].id, None);
    assert_eq!(t[2].status.as_deref(), Some("VM quit/powerdown failed"));
}

#[test]
fn task_status_and_log() {
    let r = parse_task_status(&fx("task_status_running_handwritten.json")).unwrap();
    assert_eq!(
        r,
        TaskStatus {
            running: true,
            exitstatus: None
        }
    );
    let d = parse_task_status(&fx("task_status_stopped_handwritten.json")).unwrap();
    assert_eq!(
        d,
        TaskStatus {
            running: false,
            exitstatus: Some("OK".into())
        }
    );
    let l = parse_task_log(&fx("task_log_handwritten.json")).unwrap();
    assert_eq!(
        l,
        vec!["starting VM 101".to_string(), "TASK OK".to_string()]
    );
}

#[test]
fn version_parses() {
    let v = parse_version(&fx("version_handwritten.json")).unwrap();
    assert_eq!(
        v,
        Version {
            version: "9.0.3".into(),
            release: Some("9.0".into())
        }
    );
}

#[test]
fn upid_node_and_response() {
    let u = parse_upid_response(&fx("upid_response_handwritten.json")).unwrap();
    assert_eq!(
        u.0,
        "UPID:pve1:0003A1B2:01C2CFE4:67A2F000:qmstart:101:root@pam!xorp:"
    );
    assert_eq!(u.node(), Some("pve1"));
    assert_eq!(Upid("garbage".into()).node(), None);
    assert!(parse_upid_response(r#"{"data":null}"#).is_err());
}

#[test]
fn upid_fields() {
    let u = Upid("UPID:pve1:0003A1B2:01C2CFE4:67A2F000:qmstart:101:root@pam!xorp:".into());
    assert_eq!(u.kind(), Some("qmstart"));
    assert_eq!(u.id(), Some("101"));
    assert_eq!(u.user(), Some("root@pam!xorp"));
    assert_eq!(u.starttime(), Some(0x67A2_F000));
    // No worker id: `None`, not an empty string.
    let u = Upid("UPID:pve1:0003A000:01C2D000:67A2E000:vzdump::root@pam:".into());
    assert_eq!(u.kind(), Some("vzdump"));
    assert_eq!(u.id(), None);
    assert_eq!(u.user(), Some("root@pam"));
    let bad = Upid("UPID:pve1:x".into());
    assert_eq!(
        (bad.kind(), bad.id(), bad.user(), bad.starttime()),
        (None, None, None, None)
    );
    assert_eq!(
        Upid("UPID:pve1:1:2:zz:qmstart:1:u:".into()).starttime(),
        None
    );
}

#[test]
fn resources_display_fields_are_lenient() {
    let j = r#"{"data":[
{"type":"lxc","id":"lxc/300","node":"pve1","vmid":300,"status":"running","maxcpu":0.5,"mem":"garbage"},
{"type":"qemu","id":"qemu/301","node":"pve1","vmid":"bad","status":"running"}
]}"#;
    let r = parse_resources(j).unwrap();
    assert_eq!(r.len(), 1);
    assert!(matches!(&r[0], Resource::Guest { vmid: 300, .. }));
    let n = r#"{"data":[{"type":"node","node":"pve1","status":"online","mem":"garbage","maxcpu":0.5,"cpu":"x"}]}"#;
    assert_eq!(
        parse_resources(n).unwrap()[0],
        Resource::Node {
            node: "pve1".into(),
            status: "online".into(),
            cpu: None,
            maxcpu: Some(1),
            mem: None,
            maxmem: None,
            uptime: None
        }
    );
}

/// "NaN" and "inf" parse as f64 but aren't numbers a node can show: they
/// read as absent, never as `NaN%`.
#[test]
fn non_finite_numeric_strings_are_absent() {
    for cpu in ["NaN", "inf", "-inf", "infinity"] {
        let j = format!(
            r#"{{"data":[{{"type":"node","node":"pve1","status":"online","cpu":"{cpu}"}}]}}"#
        );
        match &parse_resources(&j).unwrap()[0] {
            Resource::Node { cpu, .. } => assert_eq!(*cpu, None, "{j}"),
            other => panic!("{other:?}"),
        }
    }
    let ok = r#"{"data":[{"type":"node","node":"pve1","status":"online","cpu":" 0.25 "}]}"#;
    assert!(matches!(
        &parse_resources(ok).unwrap()[0],
        Resource::Node { cpu: Some(c), .. } if *c == 0.25
    ));
}

#[test]
fn cluster_tasks_missing_fields_and_string_starttime() {
    let j = r#"{"data":[
{"upid":"UPID:pve1:0003A1B2:01C2CFE4:67A2F000:qmstart:101:root@pam:","node":"pve1","type":"qmstart","starttime":"1738731520"},
{"upid":"UPID:pve1:0003A1B2:01C2CFE4:67A2F000:qmstart:101:root@pam:","type":"qmstart","user":"root@pam","starttime":1},
{"upid":"UPID:pve1:0003A1B2:01C2CFE4:67A2F000:qmstart:101:root@pam:","node":"pve1","type":"qmstart","starttime":1}
]}"#;
    // First lacks `user`, second lacks `node`, third lacks `user`: all skipped.
    assert!(parse_cluster_tasks(j).unwrap().is_empty());
    let ok = r#"{"data":[{"upid":"UPID:pve1:0003A1B2:01C2CFE4:67A2F000:qmstart:101:root@pam:","node":"pve1","type":"qmstart","user":"root@pam","starttime":"1738731520"}]}"#;
    assert_eq!(parse_cluster_tasks(ok).unwrap()[0].starttime, 1738731520);
}

#[test]
fn cluster_status_skips_nameless_node() {
    let j = r#"{"data":[{"type":"node","ip":"1.2.3.4","local":1,"online":1},{"type":"node","name":"a","local":0,"online":1}]}"#;
    let c = parse_cluster_status(j).unwrap().nodes;
    assert_eq!(c.len(), 1);
    assert_eq!(c[0].name, "a");
}

// ---- guest detail -------------------------------------------------------------

#[test]
fn guest_status_parses() {
    let s = parse_guest_status(&fx("guest_status_qemu_handwritten.json")).unwrap();
    assert_eq!(s.status, "running");
    assert_eq!(s.uptime, Some(86412));
    assert_eq!(s.cpus, Some(4));
    assert_eq!(s.maxmem, Some(4294967296));
    assert!(s.agent);

    let s = parse_guest_status(r#"{"data":{"status":"stopped","agent":"0"}}"#).unwrap();
    assert_eq!(s.uptime, None);
    assert!(!s.agent);
}

#[test]
fn agent_interfaces_parse() {
    let i = parse_agent_interfaces(&fx("agent_interfaces_handwritten.json")).unwrap();
    let counts: Vec<(&str, usize)> = i.iter().map(|i| (i.name.as_str(), i.addrs.len())).collect();
    assert_eq!(
        counts,
        [("lo", 2), ("eth0", 3), ("docker0", 1), ("tailscale0", 1)]
    );
    assert_eq!(i[3].addrs[0].to_string(), "100.101.2.3");
}

#[test]
fn lxc_interfaces_parse() {
    let i = parse_lxc_interfaces(&fx("lxc_interfaces_handwritten.json")).unwrap();
    assert_eq!(i.len(), 3);
    assert_eq!(i[1].addrs[0].to_string(), "192.168.1.40");
    assert_eq!(i[1].addrs.len(), 2);
    assert_eq!(i[2].addrs.len(), 1);
    assert_eq!(i[2].addrs[0].to_string(), "10.0.5.7");
}

#[test]
fn config_keeps_order_and_digest() {
    let c = parse_guest_config(&fx("qemu_config_handwritten.json")).unwrap();
    assert_eq!(c.entries[0].0, "boot");
    assert_eq!(c.entries[1], ("cores".to_string(), "4".to_string()));
    assert!(c.digest.starts_with("a1b2"));
    assert!(c.entries.iter().all(|(k, _)| k != "digest"));
    let keys: Vec<&str> = c.entries.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(keys[..4], ["boot", "cores", "memory", "name"]);
}

#[test]
fn pending_parses() {
    let p = parse_guest_pending(&fx("pending_handwritten.json")).unwrap();
    assert_eq!(p.len(), 4);
    assert_eq!(p[1].key, "memory");
    assert_eq!(p[1].value.as_deref(), Some("2048"));
    assert_eq!(p[1].pending.as_deref(), Some("4096"));
    assert!(!p[1].delete);
    assert_eq!(p[0].pending, None);
    assert!(p[3].delete);
}

#[test]
fn snapshots_drop_current() {
    let (snaps, parent) = parse_snapshots(&fx("snapshots_handwritten.json")).unwrap();
    assert_eq!(snaps.len(), 2);
    assert_eq!(parent.as_deref(), Some("pre-upgrade"));
    assert_eq!(snaps[0].name, "pre-upgrade");
    assert_eq!(snaps[0].parent.as_deref(), Some("base"));
    assert_eq!(snaps[0].snaptime, Some(1734000000));
    assert!(!snaps[0].vmstate);
    assert!(snaps[1].vmstate);
    assert_eq!(snaps[1].parent, None);
}

#[test]
fn node_rrd_pve9_parses() {
    let rows = parse_node_rrd(&fx("node_rrd_pve9_handwritten.json")).unwrap();
    assert_eq!(rows.len(), 5);
    let first = &rows[0];
    assert_eq!(first.time, 1765600140);
    assert_eq!(first.memavailable, Some(26843545600.0));
    assert_eq!(first.arcsize, Some(15032385536.0));
    assert_eq!(first.cpu, Some(0.21));
    assert_eq!(rows[1].netin, Some(1250000.5));
    // null fields are gaps
    let null_row = rows.iter().find(|r| r.time == 1765600260).unwrap();
    assert_eq!(null_row.cpu, None);
    assert_eq!(null_row.memused, None);
    assert_eq!(null_row.memavailable, None);
    assert_eq!(null_row.arcsize, None);
    assert_eq!(null_row.memtotal, Some(68719476736.0));
    // absent fields are gaps too
    let sparse = rows.iter().find(|r| r.time == 1765600320).unwrap();
    assert_eq!(sparse.cpu, None);
    assert_eq!(sparse.netout, None);
}

#[test]
fn node_rrd_pve8_parses() {
    let rows = parse_node_rrd(&fx("node_rrd_pve8_handwritten.json")).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].memavailable, None);
    assert_eq!(rows[0].arcsize, None);
    assert_eq!(rows[0].memused, Some(12884901888.0));
}

#[test]
fn rows_sorted_and_timeless_skipped() {
    let rows = parse_node_rrd(&fx("node_rrd_pve9_handwritten.json")).unwrap();
    let times: Vec<i64> = rows.iter().map(|r| r.time).collect();
    assert_eq!(
        times,
        vec![1765600140, 1765600200, 1765600260, 1765600320, 1765600380]
    );
    let rows = parse_guest_rrd(&fx("guest_rrd_handwritten.json")).unwrap();
    let times: Vec<i64> = rows.iter().map(|r| r.time).collect();
    assert_eq!(times, vec![1765600080, 1765600140, 1765600200]);
    let rows = parse_storage_rrd(&fx("storage_rrd_handwritten.json")).unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[2].used, None);
    assert_eq!(rows[2].total, Some(102005473280.0));
    assert!(parse_node_rrd(r#"{"data":[]}"#).unwrap().is_empty());
    assert!(
        parse_node_rrd(r#"{"data":[{"cpu":1.0}]}"#)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn guest_rrd_memhost() {
    let rows = parse_guest_rrd(&fx("guest_rrd_handwritten.json")).unwrap();
    // sorted: 1765600080 (no memhost), 1765600140 (memhost), 1765600200 (nulls)
    assert_eq!(rows[0].memhost, Some(1400000000.0));
    assert_eq!(rows[1].memhost, Some(1342177280.0));
    assert_eq!(rows[1].mem, Some(1073741824.0));
    assert_eq!(rows[1].maxmem, Some(4294967296.0));
    assert_eq!(rows[1].diskwrite, Some(20480.5));
    assert_eq!(rows[2].memhost, None);
    assert_eq!(rows[2].cpu, None);
    assert_eq!(rows[2].netout, None);
}

#[test]
fn storage_content_parses() {
    let v = parse_storage_content(&fx("storage_content_handwritten.json")).unwrap();
    assert_eq!(v.len(), 5);
    assert_eq!(v[0].volid, "local-lvm:vm-101-disk-0");
    assert_eq!(v[0].vmid, Some(101));
    assert_eq!(v[0].content, "images");
    assert_eq!(v[0].size, Some(53687091200));
    assert_eq!(v[0].used, Some(8589934592));
    assert_eq!(v[1].content, "rootdir");
    assert_eq!(v[1].used, None);
    assert_eq!(v[2].content, "backup");
    assert_eq!(v[2].vmid, Some(101));
    assert_eq!(v[3].content, "iso");
    assert_eq!(v[3].vmid, None);
}

#[test]
fn resources_guest_usage() {
    let r = parse_resources(&fx("resources_usage_handwritten.json")).unwrap();
    let Resource::Guest {
        vmid,
        mem,
        maxmem,
        memhost,
        netin,
        netout,
        cpu,
        maxcpu,
        disk,
        maxdisk,
        ..
    } = &r[2]
    else {
        panic!("expected guest");
    };
    assert_eq!(*vmid, 102);
    assert_eq!(*mem, Some(17179869184));
    assert_eq!(*maxmem, Some(34359738368));
    assert_eq!(*memhost, None);
    assert_eq!(*netin, Some(5_000_000_000));
    assert_eq!(*netout, Some(4_000_000_000));
    assert_eq!((*cpu, *maxcpu), (Some(0.31), Some(8)));
    assert_eq!((*disk, *maxdisk), (Some(0), Some(107374182400)));
    assert!(matches!(
        &r[1],
        Resource::Guest {
            memhost: Some(1342177280),
            ..
        }
    ));
    // a stopped guest with no usage fields
    assert!(matches!(
        &r[4],
        Resource::Guest {
            mem: None,
            netin: None,
            cpu: None,
            ..
        }
    ));
}

#[test]
fn timeframe_strings() {
    let all: Vec<&str> = Timeframe::ALL.iter().map(|t| t.as_str()).collect();
    assert_eq!(all, ["hour", "day", "week", "month", "year"]);
}

#[test]
fn cluster_status_keeps_quorum() {
    let c = parse_cluster_status(&fx("cluster_status_cluster_handwritten.json")).unwrap();
    assert_eq!(
        c.quorum,
        Some(Quorum {
            nodes: 2,
            quorate: true
        })
    );
    assert_eq!(c.nodes.len(), 2);
    assert_eq!(c.nodes[0].name, "pve1");
}

#[test]
fn standalone_status_has_no_quorum() {
    let s = parse_cluster_status(&fx("cluster_status_standalone_handwritten.json")).unwrap();
    assert_eq!(s.quorum, None);
}

#[test]
fn quorum_accepts_bool_and_string_flags() {
    let j = r#"{"data":[{"type":"cluster","name":"c","nodes":"3","quorate":false}]}"#;
    assert_eq!(
        parse_cluster_status(j).unwrap().quorum,
        Some(Quorum {
            nodes: 3,
            quorate: false
        })
    );
}

#[test]
fn quorum_without_quorate_is_unknown() {
    // A missing `quorate` is not lost quorum, like a missing `nodes`.
    let j = r#"{"data":[{"type":"cluster","name":"c","nodes":3}]}"#;
    assert_eq!(parse_cluster_status(j).unwrap().quorum, None);
    let j = r#"{"data":[{"type":"cluster","name":"c","nodes":3,"quorate":null}]}"#;
    assert_eq!(parse_cluster_status(j).unwrap().quorum, None);
    let j = r#"{"data":[{"type":"cluster","name":"c","quorate":1}]}"#;
    assert_eq!(parse_cluster_status(j).unwrap().quorum, None);
}

#[test]
fn zfs_pools_parse() {
    let p = parse_zfs_pools(&fx("node_zfs_handwritten.json")).unwrap();
    assert_eq!(p.len(), 2);
    assert_eq!(p[0].name, "rpool");
    assert_eq!(p[0].health, "ONLINE");
    assert_eq!(p[1].name, "tank");
    assert_eq!(p[1].health, "DEGRADED");
}

#[test]
fn disks_parse() {
    let d = parse_disks(&fx("node_disks_handwritten.json")).unwrap();
    assert_eq!(d.len(), 3);
    assert_eq!(d[0].health.as_deref(), Some("PASSED"));
    assert_eq!(d[1].health.as_deref(), Some("FAILED"));
    assert_eq!(d[2].devpath, "/dev/nvme0n1");
    assert_eq!(d[2].model, None);
    assert_eq!(d[2].health.as_deref(), Some("UNKNOWN"));
}

#[test]
fn node_uptime_parses() {
    let with = r#"{"data":[{"type":"node","node":"pve1","status":"online","uptime":1036800}]}"#;
    let without = r#"{"data":[{"type":"node","node":"pve1","status":"online"}]}"#;
    let uptime = |j| match &parse_resources(j).unwrap()[0] {
        Resource::Node { uptime, .. } => *uptime,
        other => panic!("not a node: {other:?}"),
    };
    assert_eq!(uptime(with), Some(1036800));
    assert_eq!(uptime(without), None);
}
