# Spore default skills

These eleven skills are Spore-native default skills discovered from the workspace `skills/` root. Nine come from the `pig-plugins` harness skill set. The two specification skills are original to Spore.

## Skills

| Skill | Access | Purpose |
| --- | --- | --- |
| [architecture-review](architecture-review/SKILL.md) | Manual only | Review backend/frontend architecture and write `.agent-work/architecture-review/ARCHITECTURE_REVIEW.md`. |
| [bug-analysis](bug-analysis/SKILL.md) | Model-invocable | Find the root cause of a defect and write `BUG_REPORT.md`. |
| [code-analysis](code-analysis/SKILL.md) | Manual only | Review security and performance, then write `ANALYSIS_REPORT.md`. |
| [format-commit](format-commit/SKILL.md) | Model-invocable | Format commit messages. Explicit invocation also authorizes the requested commit. |
| [spec-planner](spec-planner/SKILL.md) | Manual only | Create or update one active `SPEC.md`, `SPEC-PLAN.md`, and `SPEC-TODO.md` set without implementation. |
| [spec-solver](spec-solver/SKILL.md) | Manual only | Execute the active `SPEC-TODO.md` with tests, commits, and acceptance evidence. |
| [ste-writing](ste-writing/SKILL.md) | Model-invocable | Rewrite prose in ASD-STE100 Simplified Technical English. |
| [todo-planner](todo-planner/SKILL.md) | Manual only | Convert a work list into a structured `TODO.md` without implementation. |
| [todo-solver](todo-solver/SKILL.md) | Manual only | Execute actionable `TODO.md` items with tests, commits, and evidence. |
| [update-changelog](update-changelog/SKILL.md) | Manual only | Update a changelog from commits unique to the current Git branch. |
| [update-docs](update-docs/SKILL.md) | Manual only | Maintain README and documentation, including diagrams, then commit docs. |

## Discovery

Spore discovers each immediate child directory with a `SKILL.md` when the host selects this `skills/` directory as a `skill_root`. Discovery requires reviewed frontmatter and a host `project_trust` approval for each file. The TUI offers `/skill:<name>` mentions in the composer. Manual-only skills are omitted from model-visible lists and remain available for explicit invocation.

Each skill keeps its own `references/` directory. Relative links in each `SKILL.md` resolve inside that skill directory.

## Origin and port

The nine ported skills come from `pig-plugins` at `.agent-work/references/harnesses/pig-plugins/skills/`. The Spore port makes these changes:

- It uses `/skill:<name>` invocation syntax throughout.
- It removes unavailable pig workflow skills. A behavior clarification becomes a direct user question. A security review becomes a recommendation for `/skill:code-analysis`.
- It adapts delegation guidance to the Spore `delegate` and `code_worker` behavior.

No Rust code changes are part of this port.

## Specification flow

`spec-planner` and `spec-solver` add a specification stage to the existing TODO flow. One workspace holds one active set in `.agent-work/spec/`. The planner owns the archive. The solver writes evidence and never archives.

```text
request
  → spec-planner: SPEC.md, SPEC-PLAN.md, SPEC-TODO.md
  → spec-solver: implementation, tests, commits, acceptance evidence
  → spec-planner: archive under archive/completed or archive/superseded
```

Completed work goes to `.agent-work/spec/archive/completed/<NNN>-<slug>/`.
Replaced work goes to `.agent-work/spec/archive/superseded/<NNN>-<slug>/`.
Blocked work remains active.
