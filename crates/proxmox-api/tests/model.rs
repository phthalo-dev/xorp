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
            maxmem: Some(68719476736)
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
            template: true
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
            maxmem: None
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
            template: true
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
        c,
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
        s,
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
            maxmem: None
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
    let c = parse_cluster_status(j).unwrap();
    assert_eq!(c.len(), 1);
    assert_eq!(c[0].name, "a");
}
