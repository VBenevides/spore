//! Release-bundled skill text. Local files take precedence by name.
macro_rules! references {
    ($($path:literal),* $(,)?) => { &[$(($path, include_str!(concat!("../../../skills/", $path)))),*] };
}

pub const REFERENCES: &[(&str, &str)] = references![
    "architecture-review/HELP.md",
    "architecture-review/README.md",
    "architecture-review/references/backend.md",
    "architecture-review/references/frontend.md",
    "architecture-review/references/report-storage.md",
    "architecture-review/references/report-template.md",
    "architecture-review/references/STE_WRITING.md",
    "bug-analysis/references/STE_WRITING.md",
    "code-analysis/references/README.md",
    "code-analysis/references/REPORT_FORMAT.md",
    "code-analysis/references/STE_WRITING.md",
    "format-commit/references/STE_WRITING.md",
    "spec-planner/references/STE_WRITING.md",
    "spec-solver/references/parallel-subagents.md",
    "spec-solver/references/STE_WRITING.md",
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
    ("architecture-review", "references/STE_WRITING.md"),
    ("bug-analysis", "references/STE_WRITING.md"),
    ("code-analysis", "references/STE_WRITING.md"),
    ("format-commit", "references/STE_WRITING.md"),
    ("spec-planner", "references/STE_WRITING.md"),
    ("spec-solver", "references/STE_WRITING.md"),
    ("ste-writing", "references/OUTPUT_RULES.md"),
    ("todo-planner", "references/STE_WRITING.md"),
    ("todo-solver", "references/STE_WRITING.md"),
    ("update-changelog", "references/STE_WRITING.md"),
    ("update-docs", "references/STE_WRITING.md"),
];

pub const SKILLS: &[(&str, &str)] = &[
    (
        "architecture-review",
        include_str!("../../../skills/architecture-review/SKILL.md"),
    ),
    (
        "bug-analysis",
        include_str!("../../../skills/bug-analysis/SKILL.md"),
    ),
    (
        "code-analysis",
        include_str!("../../../skills/code-analysis/SKILL.md"),
    ),
    (
        "format-commit",
        include_str!("../../../skills/format-commit/SKILL.md"),
    ),
    (
        "spec-planner",
        include_str!("../../../skills/spec-planner/SKILL.md"),
    ),
    (
        "spec-solver",
        include_str!("../../../skills/spec-solver/SKILL.md"),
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
