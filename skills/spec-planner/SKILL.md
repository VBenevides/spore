---
name: spec-planner
description: "Create or update one active specification set: SPEC.md, SPEC-PLAN.md, and SPEC-TODO.md. Use ONLY on explicit /skill:spec-planner invocation, never from task relevance. Plan only. Do not implement code or run tests."
disable-model-invocation: true
---

# Spec Planner

Activation gate: Execute this skill ONLY with the host's explicit user-invocation provenance for `/skill:spec-planner`, or expressly authorized delegated context carrying that provenance and assignment. The literal command need not survive in the request. Loading `/skill:spec-planner`, mentions, configuration, automatic loading, recommendations, task relevance, and natural-language requests alone do not authorize execution.

Create or update the active specification set. Use `.agent-work/spec/` unless the
caller supplies another path. Plan only. Do not implement code, run tests, or
create commits.

## Required output writing

Apply `ste-writing` to all specification prose, task text, and status summaries.
Read [references/STE_WRITING.md](references/STE_WRITING.md) before writing. The bundled rules work offline.
Use strict mode for instructions, constraints, and error behavior. Use STE-flavored mode for descriptive sections.
Complete the required writing review before saving or returning output.
Preserve recorded decisions, evidence, identifiers, commands, and hashes unchanged.

## One active specification

A workspace has at most one active specification set in the selected directory:

| File | Content |
| --- | --- |
| `SPEC.md` | Required behavior, scope, constraints, and acceptance criteria |
| `SPEC-PLAN.md` | Technical design, implementation order, risks, and test strategy |
| `SPEC-TODO.md` | Executable tasks, observed evidence, and the acceptance matrix |

Do not create a second active set. An existing set takes this order:

1. Extend it when a task remains pending or blocked.
2. Archive it under `archive/completed/` when every acceptance criterion has evidence.
3. Archive it under `archive/superseded/` when the user replaces the work.
4. Ask when the correct action changes scope or removes evidence.

Blocked work stays active unless the user explicitly replaces it. Never classify blocked work as completed.

## Workflow

1. Read the request and its evidence.
2. Read the three files when they exist. Preserve decisions, identifiers, and observed results.
3. Identify missing behavior, limits, security constraints, and compatibility requirements. Do not guess an answer that changes behavior.
4. Write `SPEC.md` first. Use stable identifiers.
5. Write or update `SPEC-PLAN.md` from the specification.
6. Write or update `SPEC-TODO.md` from the plan.
7. Verify that each requirement has an acceptance criterion, each criterion has a task, and each task has a test description.
8. Collect the open points. Ask the user before implementation starts.

## `SPEC.md` format

```markdown
# <Specification title>

- Status: Active | Blocked | Complete
- Created: <date>
- Updated: <date>

## Problem

## Objective

## Scope

### Included

### Excluded

## Behavior

- R-001: <required behavior>

## Errors and limits

## Security and compatibility

## Acceptance criteria

- AC-001: <observable result for R-001>

## Decisions

- D-001: <decision> - <reason>

## Open Points and Questions

| # | Question | Impact | Recommendation |
|---|----------|--------|----------------|
| 1 | <open point> | <what changes if the answer differs> | <recommended answer> |
```

Rules:

- Use one identifier for one statement. Do not renumber a recorded identifier.
- Write each acceptance criterion as an observable result. Do not write internal steps.
- State the check when a criterion needs a manual test.
- Record a decision only after an answer exists. Keep unanswered points in the table.
- Remove an answered point and reflect the answer in the requirement.
- Write `None.` under the heading when no open point remains.

## `SPEC-PLAN.md` format

```markdown
# <Specification title> plan

- Status: Active | Blocked | Complete
- Specification: SPEC.md

## Affected components

## Design decisions

- P-001: <decision> - <reason> - <alternative rejected>

## Implementation order

1. <step> - covers R-001, AC-001

## Test strategy

## Migration and rollback

## Risks
```

Do not repeat the specification. Reference identifiers instead.
Include a step only when it supports a recorded requirement.
Record a rejected alternative when the choice affects behavior, security, or compatibility.

## `SPEC-TODO.md` format

```markdown
# <Specification title> tasks

- Status: Active | Blocked | Complete
- Specification: SPEC.md
- Plan: SPEC-PLAN.md

## Tasks

- [ ] T-001 <short title>
  - Importance Level: High
  - Requirement: R-001
  - Acceptance: AC-001
  - Description: <what changes and why>
  - Test Description: <how to verify>
  - Test Result: Not run
  - Commit Hash: Not committed

## Acceptance Matrix

| Criterion | Evidence | Status |
| --- | --- | --- |
| AC-001 | Not verified | Pending |

## Blockers

None.
```

Rules:

- Order tasks by dependency, then by importance: Critical, High, Medium, Low.
- Keep one task in one place. Do not duplicate a task across sections.
- Use `Not run` and `Not committed` before work starts. Use supplied evidence only when it exists.
- Keep a blocked task unchecked. Add its cause and its unblock condition under `Blockers`.
- Do not mark a criterion verified without evidence. Do not invent evidence.

## Archive a specification set

1. Select `archive/completed/` or `archive/superseded/`.
2. List the numbered directories in the selected archive. Use one more than the highest number. Do not fill gaps.
3. Create `<NNN>-<slug>/` and copy the three files. Preserve the content verbatim.
4. Read every copied file and compare it with the source.
5. Remove the active files only after the comparison succeeds.
6. Stop and keep the active files when any step fails.

Never overwrite an existing archive directory.
Never use `archive/completed/` for a set with pending tasks or unverified criteria.
Use `archive/superseded/` only when the user explicitly replaces the work. Preserve pending tasks and blockers unchanged.

## Handoff contract

Another skill can hand off a specification request only when the current request or delegated context authorizes `/skill:spec-planner`. The handoff must carry the authorization, the planning assignment, and the source paths. Otherwise recommend `/skill:spec-planner` with those paths. A recommendation alone is not invocation. This skill owns the specification structure. The calling skill must not create another format.

## Final check

Confirm that exactly one active set exists.
Confirm that each requirement has a criterion and a task.
Confirm that each task has all seven fields.
Confirm that the acceptance matrix covers every criterion.
Confirm that no test result, commit hash, or observed value is invented.
Confirm that the last section of `SPEC.md` lists the open points with impact and recommendation, and that the response repeats them.
Confirm that an archived set holds all three files and unchanged content.
