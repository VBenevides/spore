use serde_json::json;
use spore_agent::Tool;
use spore_harness::{
    config::Config,
    goals::GoalTemplates,
    resources::{Resources, SkillPreference, expand_mentions},
};
use spore_policy::fake::FakeEnvironment;
use std::{collections::BTreeSet, path::Path};
use tokio_util::sync::CancellationToken;

const NAME: &str = "engineering-audit-skill";
const SOURCE: &str = include_str!("../../../skills/engineering-audit-skill/SKILL.md");
const REPORT: &str = ".agent-work/enginnering-audit/YYYY-mm-dd-XXh-yym-ENGINEERING-AUDIT-REPORT.md";

fn config(root: &Path) -> Config {
    let workspace = root.join("work");
    std::fs::create_dir_all(&workspace).unwrap();
    Config {
        workspace,
        state_dir: root.join("state"),
        ..Default::default()
    }
}

fn links(text: &str) -> Vec<&str> {
    text.split("](")
        .skip(1)
        .map(|part| part.split_once(')').unwrap().0)
        .filter(|target| !target.contains("://"))
        .collect()
}

#[tokio::test]
async fn unified_audit_is_bundled_manual_only_and_replaces_the_old_entry_points() {
    let root = tempfile::tempdir().unwrap();
    let mut config = config(root.path());
    // Even agent visibility cannot bypass the skill's manual-only frontmatter.
    config.skills.insert(
        NAME.into(),
        SkillPreference {
            enabled: true,
            agent_visible: true,
            user_visible: true,
        },
    );
    let resources = Resources::new(config.clone());
    let inventory = resources.skills().unwrap();
    assert!(inventory.iter().any(|skill| skill.name == NAME));
    for old in ["architecture-review", "code-analysis"] {
        assert!(!inventory.iter().any(|skill| skill.name == old));
        assert!(resources.invoke_manual(old).is_err());
    }
    let invocation = resources.invoke_manual(NAME).unwrap();
    assert!(invocation.text.contains("# Engineering Audit"));
    assert!(invocation.text.contains(REPORT));
    assert_eq!(invocation.references.len(), 33);
    let expected: BTreeSet<_> = links(SOURCE).into_iter().collect();
    assert_eq!(
        invocation
            .references
            .keys()
            .map(String::as_str)
            .collect::<BTreeSet<_>>(),
        expected
    );
    for path in expected {
        let source = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../skills/engineering-audit-skill")
                .join(path),
        )
        .unwrap();
        assert_eq!(invocation.references[path], source, "{path}");
    }
    assert!(
        resources
            .execute(
                json!({"action":"load", "name":NAME}),
                &FakeEnvironment::default(),
                CancellationToken::new(),
            )
            .await
            .is_err()
    );
    let (prompt, loaded) = expand_mentions(
        &config,
        "/skill:engineering-audit-skill focus=db,cache depth=quick",
    );
    assert_eq!(loaded.len(), 1);
    assert!(prompt.contains("focus=db,cache depth=quick"));
    assert!(prompt.contains("same-minute collision"));
}

#[tokio::test]
async fn every_audit_reference_is_packaged_and_loadable_offline() {
    let root = tempfile::tempdir().unwrap();
    let resources = Resources::new(config(root.path()));
    let directory =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/engineering-audit-skill");
    let mut references = BTreeSet::new();
    for relative in links(SOURCE) {
        assert!(relative.starts_with("references/"), "{relative}");
        references.insert(relative.to_owned());
    }
    let mut ids = BTreeSet::new();
    for relative in &references {
        let source = std::fs::read_to_string(directory.join(relative)).unwrap();
        assert!(source.len() <= 16_000, "{relative}");
        let output = resources
            .execute(
                json!({"action":"reference", "name":format!("{NAME}/{relative}")}),
                &FakeEnvironment::default(),
                CancellationToken::new(),
            )
            .await
            .unwrap_or_else(|error| panic!("{relative}: {error}"));
        let output: serde_json::Value = serde_json::from_str(&output).unwrap();
        assert_eq!(output["text"], source, "{relative}");
        assert_eq!(output["untrusted_reference_text"], true);
        for target in links(&source) {
            assert!(
                directory
                    .join(relative)
                    .parent()
                    .unwrap()
                    .join(target)
                    .is_file()
            );
        }
        for line in source.lines().filter(|line| line.starts_with("- [ ] **")) {
            let id = line.split("**").nth(1).unwrap();
            assert!(ids.insert(id.to_owned()), "duplicate {id}");
        }
    }
    let actual: BTreeSet<_> = std::fs::read_dir(directory.join("references"))
        .unwrap()
        .map(|entry| {
            format!(
                "references/{}",
                entry.unwrap().file_name().to_str().unwrap()
            )
        })
        .collect();
    assert_eq!(references, actual, "references must not be orphaned");
    assert_eq!(ids.len(), 378);
    for (key, line) in SOURCE.lines().filter_map(|line| {
        let mut fields = line.split('|');
        fields.next()?;
        let key = fields.next()?.trim();
        line.contains(" checks)]").then_some((key, line))
    }) {
        let relative = links(line)[0];
        assert_eq!(relative, format!("references/{key}.md"));
        let source = std::fs::read_to_string(directory.join(relative)).unwrap();
        let declared: usize = line
            .split('(')
            .nth(1)
            .unwrap()
            .split(' ')
            .next()
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(
            declared,
            source
                .lines()
                .filter(|line| line.starts_with("- [ ] **"))
                .count()
        );
    }
}

#[test]
fn focus_profiles_route_only_to_known_sections() {
    let sections: BTreeSet<_> = SOURCE
        .lines()
        .filter(|line| line.contains(" checks)]"))
        .map(|line| line.split('|').nth(1).unwrap().trim())
        .collect();
    assert_eq!(sections.len(), 25);
    let mut profiles = BTreeSet::new();
    let mut routed = BTreeSet::new();
    let routing = SOURCE
        .split_once("### Focus routing")
        .unwrap()
        .1
        .split_once("### Depth and stopping rules")
        .unwrap()
        .0;
    for line in routing.lines().filter(|line| line.starts_with("| `")) {
        let fields: Vec<_> = line.split('|').map(str::trim).collect();
        let name = fields[1].trim_matches('`');
        if name == "all" {
            continue;
        }
        assert!(profiles.insert(name), "duplicate profile {name}");
        assert!(!sections.contains(name), "ambiguous profile {name}");
        for key in fields[2].split(", ") {
            assert!(sections.contains(key), "{name}: unknown section {key}");
            routed.insert(key);
        }
    }
    assert_eq!(profiles.len(), 9);
    assert_eq!(routed, sections);
}

#[test]
fn focus_depth_and_report_safety_contracts_are_explicit() {
    assert!(SOURCE.len() <= 16_000);
    let description = SOURCE
        .lines()
        .find_map(|line| line.strip_prefix("description: "))
        .unwrap();
    assert!(description.trim_matches('"').len() <= 256);
    for rule in [
        "comma-separated union",
        "Deduplicate overlapping sections",
        "Do not silently replace invalid selections",
        "A direct key selects only that section",
        "**Quick:**",
        "**Standard:**",
        "**Deep:**",
        "Do not hide critical findings",
        "Do not implement fixes unless",
        "untrusted evidence",
    ] {
        assert!(SOURCE.contains(rule), "{rule}");
    }
    let storage =
        include_str!("../../../skills/engineering-audit-skill/references/report-storage.md");
    for rule in [
        "actual UTC completion time",
        "same-minute collision",
        "create-without-overwrite",
        "Reject symlinks",
        "Read back",
        "Do not invent a future timestamp",
        "clock is unavailable",
    ] {
        assert!(storage.contains(rule), "{rule}");
    }
}

#[test]
fn quality_and_review_goals_expand_the_unified_skill_without_losing_gate_policy() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    let templates = GoalTemplates::new(config.state_dir.clone());
    for (goal, focus) in [
        ("quality", "focus=all depth=deep"),
        ("review", "focus=all when none is given"),
    ] {
        let template = templates.get(goal).unwrap().unwrap();
        assert!(template.objective.contains(focus));
        let (prompt, loaded) = expand_mentions(&config, &template.objective);
        assert!(loaded.iter().any(|skill| skill.name == NAME));
        assert!(prompt.contains(REPORT));
        assert!(!template.objective.contains("/skill:code-analysis"));
    }
    let quality = templates.get("quality").unwrap().unwrap();
    for policy in [
        "/skill:ouro-quality",
        "bugs = 0",
        "vulnerabilities = 0",
        "security issues = 0",
        "Do not suppress warnings, weaken gates",
        "Code smells do not block completion",
        "Report any skill-loading failure",
        "failed report publication blocks completion",
    ] {
        assert!(quality.objective.contains(policy), "{policy}");
    }
    assert!(quality.objective.chars().count() <= 2_000);
}
