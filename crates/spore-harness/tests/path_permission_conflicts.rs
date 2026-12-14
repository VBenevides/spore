use spore_harness::path_permissions::conflicts;
use spore_policy::deny_paths::DenyPaths;
use std::path::Path;

fn paths(read: &[&str], write: &[&str], exceptions: &[&str], roots: &[&str]) -> DenyPaths {
    let rows = |items: &[&str]| items.iter().map(|item| item.to_string()).collect();
    DenyPaths {
        deny_read: rows(read),
        deny_write: rows(write),
        allow_exceptions: rows(exceptions),
        writable_roots: rows(roots),
    }
}

#[test]
fn parent_denial_wins_and_descendant_denial_is_partial() {
    for (denied, partial) in [("~/Projects", false), ("~/Projects/spore/private", true)] {
        let result = conflicts(
            &paths(&[], &[denied], &[], &["/home/u/Projects/spore"]),
            Path::new("/home/u"),
        );
        assert_eq!(result.as_array().unwrap().len(), 1);
        assert_eq!(result[0]["winner_list"], "deny_write");
        assert_eq!(result[0]["shadowed_list"], "writable_roots");
        assert_eq!(
            result[0]["kind"],
            if partial { "partial" } else { "blocking" }
        );
        assert_eq!(
            result[0]["message"]
                .as_str()
                .unwrap()
                .starts_with("partial "),
            partial
        );
    }
}

#[test]
fn equivalent_paths_and_globs_use_the_policy_matcher() {
    for denied in [
        "/home/u/Projects/spore",
        "/home/u/Projects/**",
        "/home/*/Projects/*",
    ] {
        let result = conflicts(
            &paths(&[], &[denied], &[], &["/home/u/Projects/spore"]),
            Path::new("/home/u"),
        );
        assert_eq!(result.as_array().unwrap().len(), 1);
        assert_eq!(result[0]["kind"], "blocking", "{denied}");
    }
}

#[test]
fn exceptions_never_override_write_denials_but_read_exceptions_are_intentional() {
    let result = conflicts(
        &paths(&["/private/**"], &["/private/**"], &["/private/key"], &[]),
        Path::new("/home/u"),
    );
    // Read exceptions do not grant writes, so write denials do not conflict.
    assert_eq!(result, serde_json::json!([]));
    use spore_policy::deny_paths::{Access, DenyMatcher, Verdict};
    let matcher = DenyMatcher::new(
        &paths(&["/private/**"], &["/private/**"], &["/private/key"], &[]),
        Path::new("/home/u"),
    )
    .unwrap();
    assert!(!matches!(
        matcher.check(Path::new("/private/key"), Access::Read),
        Verdict::Denied { .. }
    ));
    assert!(matches!(
        matcher.check(Path::new("/private/key"), Access::Write),
        Verdict::Denied { .. }
    ));
    assert_eq!(
        conflicts(
            &paths(&["/private/**"], &[], &["/private/key"], &[]),
            Path::new("/home/u")
        ),
        serde_json::json!([])
    );
}

#[test]
fn empty_and_unrelated_paths_do_not_conflict() {
    for input in [
        paths(&[], &[], &[], &[]),
        paths(&["/project-other"], &["/project-old"], &[], &["/project"]),
    ] {
        assert_eq!(
            conflicts(&input, Path::new("/home/u")),
            serde_json::json!([])
        );
    }
}

#[test]
fn descendant_globs_report_possible_overlaps_without_scanning_files() {
    for rule in ["/project/**/private", "**/.env", "/project/*/secret"] {
        let result = conflicts(
            &paths(&[], &[rule], &[], &["/project"]),
            Path::new("/home/u"),
        );
        assert_eq!(result.as_array().unwrap().len(), 1, "{rule}");
        assert_eq!(result[0]["kind"], "possible");
        assert!(
            result[0]["message"]
                .as_str()
                .unwrap()
                .starts_with("possible partial overlap")
        );
    }
    assert_eq!(
        conflicts(
            &paths(&[], &["/elsewhere/**/private"], &[], &["/project"]),
            Path::new("/home/u")
        ),
        serde_json::json!([])
    );
}

#[test]
fn read_exception_globs_do_not_conflict_with_internal_write_protections() {
    let result = conflicts(
        &paths(
            &["**/.env", "**/.env.*"],
            &[
                "~/.spore/approval-grants.json",
                "~/.spore/path-permissions.json",
            ],
            &[
                "**/.env.example",
                "**/.env.sample",
                "**/.env.example.template",
            ],
            &["/home/u/Projects"],
        ),
        Path::new("/home/u"),
    );
    let rows = result.as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(
        rows.iter()
            .all(|row| row["kind"] == "possible" && row["winner_list"] == "deny_read")
    );
}

#[cfg(unix)]
#[test]
fn symlink_aliases_report_the_same_overlap() {
    let root = tempfile::tempdir().unwrap();
    let real = root.path().join("real");
    let alias = root.path().join("alias");
    std::fs::create_dir(&real).unwrap();
    std::os::unix::fs::symlink(&real, &alias).unwrap();
    let input = paths(
        &[],
        &[real.to_str().unwrap()],
        &[],
        &[alias.to_str().unwrap()],
    );
    assert_eq!(conflicts(&input, root.path()).as_array().unwrap().len(), 1);
}
