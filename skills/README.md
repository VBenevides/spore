# Spore default skills

These nine skills are Spore-native defaults, available from the workspace `skills/` root and the binary bundle. Engineering audit consolidates the former architecture-review and code-analysis workflows.

## Skills

| Skill | Access | Purpose |
| --- | --- | --- |
| [bug-analysis](bug-analysis/SKILL.md) | Model-invocable | Find the root cause of a defect and write `BUG_REPORT.md`. |
| [engineering-audit-skill](engineering-audit-skill/SKILL.md) | Manual only | Select audit sections with `focus` and save `.agent-work/enginnering-audit/YYYY-mm-dd-XXh-yym-ENGINEERING-AUDIT-REPORT.md`. |
| [format-commit](format-commit/SKILL.md) | Model-invocable | Format commit messages. Explicit invocation also authorizes the requested commit. |
| [generate-pdf](generate-pdf/SKILL.md) | Manual only | Create a themed Typst source and PDF under `.agent-work/generate-report/` when Typst is enabled and available. |
| [ste-writing](ste-writing/SKILL.md) | Model-invocable | Rewrite prose in ASD-STE100 Simplified Technical English. |
| [todo-planner](todo-planner/SKILL.md) | Manual only | Convert a work list into a structured `TODO.md` without implementation. |
| [todo-solver](todo-solver/SKILL.md) | Manual only | Execute actionable `TODO.md` items with tests, commits, and evidence. |
| [update-changelog](update-changelog/SKILL.md) | Manual only | Update a changelog from commits unique to the current Git branch. |
| [update-docs](update-docs/SKILL.md) | Manual only | Maintain README and documentation, including diagrams, then commit docs. |

## Discovery

Spore discovers immediate child directories with `SKILL.md` under the native workspace and global skill roots. Explicitly configured roots retain their project-trust requirements. The binary bundle supplies defaults when no selected local copy owns the name. The TUI offers `/skill:<name>` mentions. Manual-only skills remain available for explicit invocation, not automatic model loading.

Each skill keeps its own `references/` directory. Relative links in each `SKILL.md` resolve inside that skill directory.

## Origin and port

The original ported skills came from `pig-plugins` at `.agent-work/references/harnesses/pig-plugins/skills/`. The Spore port makes these changes:

- It uses `/skill:<name>` invocation syntax throughout.
- It removes unavailable pig workflow skills. A behavior clarification becomes a direct user question. A security review becomes a recommendation for `/skill:engineering-audit-skill focus=security`.
- It adapts delegation guidance to the Spore `delegate` and `code_worker` behavior.

Engineering audit retains backend/frontend guidance and security/performance evidence rules from the former review skills. See its [usage and migration notes](engineering-audit-skill/README.md). Existing locally installed review skills are not deleted automatically.
