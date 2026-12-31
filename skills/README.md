# Spore default skills

These ten skills are defaults for the Spore AI coding harness. They are available from the workspace `skills/` root and the binary bundle. Engineering audit consolidates the former architecture-review and code-analysis workflows.

## Skills

| Skill | Access | Purpose |
| --- | --- | --- |
| [bug-analysis](bug-analysis/SKILL.md) | Model-invocable | Find the root cause of a defect and write `BUG_REPORT.md`. |
| [clean-agent-work](clean-agent-work/SKILL.md) | Manual only | Clean `.agent-work`: remove obsolete scratch, organize auxiliaries, and archive clutter that cannot be deleted. |
| [engineering-audit](engineering-audit/SKILL.md) | Manual only | Select audit sections with `focus` and save `.agent-work/enginnering-audit/YYYY-mm-dd-XXh-yym-ENGINEERING-AUDIT-REPORT.md`. |
| [format-commit](format-commit/SKILL.md) | Manual only | Format commit messages. Explicit invocation also authorizes the requested commit. |
| [generate-pdf](generate-pdf/SKILL.md) | Manual only | Create a themed Typst source and PDF under `.agent-work/generate-report/` when Typst is enabled and available. |
| [ste-writing](ste-writing/SKILL.md) | Model-invocable | Rewrite prose in ASD-STE100 Simplified Technical English. |
| [todo-planner](todo-planner/SKILL.md) | Manual only | Convert a work list into a structured `TODO.md` without implementation. |
| [todo-solver](todo-solver/SKILL.md) | Manual only | Execute actionable `TODO.md` items with tests, commits, and evidence. |
| [update-changelog](update-changelog/SKILL.md) | Manual only | Update a changelog from commits unique to the current Git branch. |
| [update-docs](update-docs/SKILL.md) | Manual only | Maintain README and documentation, including diagrams, then commit docs. |

## Discovery

Spore discovers immediate child directories with `SKILL.md` under the native workspace and global skill roots. Explicitly configured roots retain their project-trust requirements. The binary bundle supplies defaults when no selected local copy owns the name. The TUI offers `/skill:<name>` mentions. Manual-only skills remain available for explicit invocation, not automatic model loading.

Each skill keeps its own `references/` directory. Relative links in each `SKILL.md` resolve inside that skill directory.

## Artifact layout

Skills keep final deliverables at the root of their `.agent-work/<skill>/` directory, or at the caller-specified path.
Auxiliary artifacts belong in these subfolders:

| Folder | Contents |
| --- | --- |
| `inventory/` | Inventories, maps, coverage tables, ledgers, and source lists. |
| `checkpoints/` | Resumable progress and state notes. |
| `results/` | Logs, test output, measurements, raw evidence, and reproduction artifacts. |
| `history/` | Completed-item archives and superseded outputs that must remain. |

Do not leave intermediate files beside final deliverables or at the `.agent-work` root.
The `clean-agent-work` skill removes disposable scratch and moves uncertain clutter to `.agent-work/archive/YYYY-mm-dd/`.

## Workflow chain

1. `bug-analysis` proves a cause and writes `BUG_REPORT.md`.
2. `todo-planner` turns the work list into `TODO.md`.
3. `todo-solver` executes one item, tests it, and commits it.
4. `format-commit` supplies the message rules for each commit.
5. `update-changelog` and `update-docs` record the result after the work.

Each step may recommend the next one. A recommendation is not authorization to run it.

## Origin and port

The original ported skills came from `pig-plugins` at `.agent-work/references/harnesses/pig-plugins/skills/`. The Spore port makes these changes:

- It uses `/skill:<name>` invocation syntax throughout.
- It removes unavailable pig workflow skills. A behavior clarification becomes a direct user question. A security review becomes a recommendation for `/skill:engineering-audit focus=security`.
- It adapts delegation guidance to the Spore `delegate` and `code_worker` behavior.

Engineering audit retains backend/frontend guidance and security/performance evidence rules from the former review skills. See its [usage and migration notes](engineering-audit/README.md). Existing locally installed review skills are not deleted automatically.
