use std::path::Path;

/// Build a private `/proc` tree that holds one process group.
fn proc_tree(root: &Path, members: &[u32], group: u32, tables: &[(&str, &str)]) {
    for (name, text) in tables {
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
    }
    for pid in members {
        let dir = root.join(pid.to_string()).join("fd");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            root.join(pid.to_string()).join("stat"),
            format!("{pid} (cmd) S 1 {group} {group} 0 -1\n"),
        )
        .unwrap();
    }
}

fn link_socket(dir: &Path, name: &str, inode: u64) {
    std::os::unix::fs::symlink(format!("socket:[{inode}]"), dir.join(name)).unwrap();
}

const HEADER: &str = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n";

#[test]
fn a_host_without_proc_reports_no_listener() {
    let root = tempfile::tempdir().unwrap();
    assert!(
        spore_policy::group_listeners_in(root.path(), 1234).is_empty(),
        "E1: no /proc gives no warning"
    );
    assert!(spore_policy::group_listeners(0).is_empty());
    assert!(spore_policy::group_listeners(1).is_empty());
}

#[test]
fn a_listening_port_held_by_a_child_is_reported_once() {
    let root = tempfile::tempdir().unwrap();
    // 6379 is 0x18EB and 8080 is 0x1F90. Only state 0A listens.
    let tcp = format!(
        "{HEADER}   0: 0100007F:18EB 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 4242 1 0 100 0 0 10 0\n\
         \x20  1: 0100007F:1F90 0100007F:9C40 01 00000000:00000000 00:00000000 00000000  1000        0 4343 1 0 20 4 30 10 -1\n"
    );
    proc_tree(root.path(), &[500, 600], 500, &[("net/tcp", &tcp)]);
    link_socket(&root.path().join("500/fd"), "3", 4242);
    // A child in the same group owns the second descriptor.
    link_socket(&root.path().join("600/fd"), "5", 4242);
    assert_eq!(
        spore_policy::group_listeners_in(root.path(), 500),
        vec![6379],
        "E2: a child socket is detected and the port is reported once"
    );
    assert!(
        spore_policy::group_listeners_in(root.path(), 600).is_empty(),
        "another group is not reported"
    );
}

#[test]
fn a_unix_socket_and_a_closed_port_are_not_reported() {
    let root = tempfile::tempdir().unwrap();
    let tcp = format!(
        "{HEADER}   0: 0100007F:0FA0 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 4242 1 0 100 0 0 10 0\n"
    );
    proc_tree(root.path(), &[500], 500, &[("net/tcp", &tcp)]);
    let fd = root.path().join("500/fd");
    std::os::unix::fs::symlink("/run/app.sock", fd.join("3")).unwrap();
    link_socket(&fd, "4", 9999);
    assert!(
        spore_policy::group_listeners_in(root.path(), 500).is_empty(),
        "E4: a unix socket and an unknown inode give no warning"
    );
    std::fs::remove_file(fd.join("4")).unwrap();
    assert!(
        spore_policy::group_listeners_in(root.path(), 500).is_empty(),
        "E3: a port without a held descriptor gives no warning"
    );
}

#[test]
fn a_tcp6_listener_is_reported() {
    let root = tempfile::tempdir().unwrap();
    let tcp6 = format!(
        "{HEADER}   0: 00000000000000000000000000000000:18EB 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 5151 1 0 100 0 0 10 0\n"
    );
    proc_tree(root.path(), &[700], 700, &[("net/tcp6", &tcp6)]);
    link_socket(&root.path().join("700/fd"), "3", 5151);
    assert_eq!(
        spore_policy::group_listeners_in(root.path(), 700),
        vec![6379]
    );
}
