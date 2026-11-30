use spore_harness::subagents::Subagent;

#[test]
fn concurrent_copies_share_a_private_parent_and_preserve_nested_files() {
    let root = tempfile::tempdir().unwrap();
    let parent = root.path().join("parent");
    let state = root.path().join("state");
    std::fs::create_dir_all(parent.join("a/b/c")).unwrap();
    std::fs::create_dir(&state).unwrap();
    std::fs::write(parent.join("a/b/c/source.txt"), "source").unwrap();
    let barrier = std::sync::Barrier::new(8);
    let copies = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    barrier.wait();
                    Subagent::prepare(&state, &parent).unwrap()
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect::<Vec<_>>()
    });
    let mut paths = std::collections::HashSet::new();
    for copy in copies {
        assert!(paths.insert(copy.workspace().to_path_buf()));
        assert_eq!(
            std::fs::read_to_string(copy.workspace().join("a/b/c/source.txt")).unwrap(),
            "source"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(copy.workspace())
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o700
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn a_symlinked_shared_parent_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let parent = root.path().join("parent");
    let state = root.path().join("state");
    let outside = root.path().join("outside");
    for path in [&parent, &state, &outside] {
        std::fs::create_dir(path).unwrap();
    }
    std::os::unix::fs::symlink(&outside, state.join("agents")).unwrap();
    assert!(Subagent::prepare(&state, &parent).is_err());
    assert_eq!(std::fs::read_dir(outside).unwrap().count(), 0);
}
