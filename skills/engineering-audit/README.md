# Engineering audit skill

One manual-only skill covers architecture, correctness, security, performance, reliability, operations, and maintainability.
It consolidates the former architecture-review and code-analysis skills. It does not require those skills or invoke them.
The 25 checklist sections contain 378 stable check IDs. Backend/frontend guidance adds architecture, accessibility, and state-flow detail.

## Usage

```text
/skill:engineering-audit focus=architecture depth=standard
/skill:engineering-audit focus=security,performance path=crates/spore-harness
/skill:engineering-audit focus=db,cache depth=quick
/skill:engineering-audit focus=all depth=deep
```

`focus` accepts comma-separated profiles and direct section keys. Overlapping sections run once.
Profiles: architecture, security, performance, reliability, maintainability, data-systems, frontend, operations, agents, all.
Direct keys: arch, code, time, mem, db, data, conc, async, cache, net, api, dist, rel, scale, res, sec, obs, cfg, test, build, ops, cost, ui, pipe, ai.
Defaults are `focus=all depth=standard scope=all`. `scope=backend` or `scope=frontend` limits application surfaces.
`path` limits source inspection, not the report destination. Invalid selections require correction instead of silently broadening coverage.

Quick reviews sample one or two paths. Standard reviews sample several paths. Deep reviews assess selected sections in bounded batches.
Every depth reports exclusions and unknowns. No depth proves exhaustive quality, accessibility, or security conformance.
References load only when relevant. Evidence-backed findings matter more than checkbox counts.

## Reports and safety

Reports use the reviewed project root, actual UTC completion time, and this exact pattern:

```text
.agent-work/enginnering-audit/YYYY-mm-dd-XXh-yym-ENGINEERING-AUDIT-REPORT.md
```

Example: `.agent-work/enginnering-audit/2026-12-01-09h-05m-ENGINEERING-AUDIT-REPORT.md`.
The directory spelling is intentional. Same-minute collisions stop publication without overwriting existing reports.
Keep intermediate artifacts in `inventory/`, `checkpoints/`, `results/`, or `history/` subfolders. Keep only final reports at the audit root.
Symlinks, unsafe destinations, unavailable clocks, and unavailable exclusive creation are reported as blockers.
The skill verifies the saved report before claiming success.

Application code stays read-only unless remediation is separately authorized. Executable checks require authorization.
The selected `quality` goal requests `focus=all depth=deep`, alongside the existing Ouro deep gate and thresholds.
The `full-analysis` goal uses all checklist sections unless the user specifies a focus. The `security-analysis`, `performance-analysis`, and `architecture-analysis` goals use their named focus and do not change product code. Each analysis goal reviews file by file, traces cross-file execution paths, and keeps a durable coverage ledger across turns. After the initial pass, it repeats full passes until a confirmation pass finds no new findings; known unresolved findings remain in the report. Incomplete coverage blocks completion. Only `full-analysis` authorizes optimizations.
Selecting either goal does not bypass tool policy. Missing skill loads and unavailable checks must be reported.

## Distribution and migration

The repository `skills/` directory holds maintained skill sources and supports workspace discovery.
The binary embeds this skill and its references. Neither installer copies built-in skill files into the state directory.
Release archives contain no loose built-in skills. Both installers preserve existing local copies of this skill.
Previously installed architecture-review and code-analysis copies can therefore remain visible after an upgrade.
Inspect and preserve any local customization before removing those old directories yourself. Installation does not delete them automatically.
Existing reports in the old output directories remain unchanged.
Earlier releases named this skill `engineering-audit-skill`. That name is retired. Update saved goal templates and local copies that still use `/skill:engineering-audit-skill`.

See [SKILL.md](SKILL.md) for the workflow, focus mapping, evidence rules, and reference links.
