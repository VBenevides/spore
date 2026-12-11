//! Release-bundled skill text. Local files take precedence by name.
macro_rules! references {
    ($($path:literal),* $(,)?) => { &[$(($path, include_str!(concat!("../../../skills/", $path)))),*] };
}

pub const REFERENCES: &[(&str, &str)] = references![
    "bug-analysis/references/STE_WRITING.md",
    "engineering-audit-skill/references/STE_WRITING.md",
    "engineering-audit-skill/references/ai.md",
    "engineering-audit-skill/references/api.md",
    "engineering-audit-skill/references/arch.md",
    "engineering-audit-skill/references/async.md",
    "engineering-audit-skill/references/backend.md",
    "engineering-audit-skill/references/build.md",
    "engineering-audit-skill/references/cache.md",
    "engineering-audit-skill/references/cfg.md",
    "engineering-audit-skill/references/code.md",
    "engineering-audit-skill/references/conc.md",
    "engineering-audit-skill/references/cost.md",
    "engineering-audit-skill/references/data.md",
    "engineering-audit-skill/references/db.md",
    "engineering-audit-skill/references/dist.md",
    "engineering-audit-skill/references/frontend.md",
    "engineering-audit-skill/references/mem.md",
    "engineering-audit-skill/references/net.md",
    "engineering-audit-skill/references/obs.md",
    "engineering-audit-skill/references/operation-inventory.md",
    "engineering-audit-skill/references/ops.md",
    "engineering-audit-skill/references/pipe.md",
    "engineering-audit-skill/references/rel.md",
    "engineering-audit-skill/references/report-storage.md",
    "engineering-audit-skill/references/report-template.md",
    "engineering-audit-skill/references/res.md",
    "engineering-audit-skill/references/scale.md",
    "engineering-audit-skill/references/sec.md",
    "engineering-audit-skill/references/sources.md",
    "engineering-audit-skill/references/test.md",
    "engineering-audit-skill/references/time.md",
    "engineering-audit-skill/references/ui.md",
    "format-commit/references/STE_WRITING.md",
    "ste-writing/references/OUTPUT_RULES.md",
    "todo-planner/references/STE_WRITING.md",
    "todo-solver/references/commit-and-todo-format.md",
    "todo-solver/references/parallel-subagents.md",
    "todo-solver/references/STE_WRITING.md",
    "update-changelog/references/changelog-format.md",
    "update-changelog/references/STE_WRITING.md",
    "update-docs/references/COMMIT_FORMAT.md",
    "update-docs/references/DIAGRAMS.md",
    "update-docs/references/README.md",
    "update-docs/references/STE_WRITING.md",
];
/// References delivered with a native skill before its workflow starts.
/// Other bundled references remain available through the resources tool.
pub const REQUIRED_REFERENCES: &[(&str, &str)] = &[
    ("bug-analysis", "references/STE_WRITING.md"),
    ("engineering-audit-skill", "references/STE_WRITING.md"),
    ("engineering-audit-skill", "references/report-storage.md"),
    ("engineering-audit-skill", "references/report-template.md"),
    ("format-commit", "references/STE_WRITING.md"),
    ("ste-writing", "references/OUTPUT_RULES.md"),
    ("todo-planner", "references/STE_WRITING.md"),
    ("todo-solver", "references/STE_WRITING.md"),
    ("update-changelog", "references/STE_WRITING.md"),
    ("update-docs", "references/STE_WRITING.md"),
];

pub const SKILLS: &[(&str, &str)] = &[
    (
        "bug-analysis",
        include_str!("../../../skills/bug-analysis/SKILL.md"),
    ),
    (
        "engineering-audit-skill",
        include_str!("../../../skills/engineering-audit-skill/SKILL.md"),
    ),
    (
        "format-commit",
        include_str!("../../../skills/format-commit/SKILL.md"),
    ),
    (
        "ste-writing",
        include_str!("../../../skills/ste-writing/SKILL.md"),
    ),
    (
        "todo-planner",
        include_str!("../../../skills/todo-planner/SKILL.md"),
    ),
    (
        "todo-solver",
        include_str!("../../../skills/todo-solver/SKILL.md"),
    ),
    (
        "update-changelog",
        include_str!("../../../skills/update-changelog/SKILL.md"),
    ),
    (
        "update-docs",
        include_str!("../../../skills/update-docs/SKILL.md"),
    ),
];
