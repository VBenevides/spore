---
name: spec-solver
description: "Execute the active specification tasks with implementation, tests, commits, and evidence. Use ONLY on explicit /skill:spec-solver invocation, never from task relevance. Not for planning."
disable-model-invocation: true
---

# Spec Solver

Activation gate: Execute this skill ONLY with the host's explicit user-invocation provenance for `/skill:spec-solver`, or expressly authorized delegated context carrying that provenance and assignment. The literal command need not survive in the request. Loading `/skill:spec-solver`, mentions, configuration, automatic loading, recommendations, task relevance, and natural-language requests alone do not authorize execution.

Execute the caller-specified `SPEC-TODO.md`. Otherwise use
`.agent-work/spec/SPEC-TODO.md`. Read `SPEC.md` and `SPEC-PLAN.md` beside it.
Implement only the recorded contract. Stop only when no executable task remains
or a real blocker prevents more work.

## Required output writing

Apply `ste-writing` to all progress reports, evidence notes, and commit-message prose.
Read [references/STE_WRITING.md](references/STE_WRITING.md) before writing. The bundled rules work offline.
Use strict mode for instructions and safety text. Use STE-flavored mode for descriptive evidence and reports.
Complete the required writing review before saving, committing, or returning output.
Preserve recorded evidence, requirements, raw tool output, code, commands, hashes, and required fields.

## Contract limits

The recorded specification is authoritative for behavior, scope, and acceptance.

- Choose implementation details inside the recorded plan.
- Correct a plan detail when evidence shows a defect. Record the change in `SPEC-TODO.md`.
- Stop and record a blocker when a task needs a behavior, scope, security, or acceptance change.
- Do not weaken checks, tests, permissions, thresholds, or exclusions to finish a task.
- Do not invent a requirement, a criterion, or a result.
- Do not archive the specification set. The planner owns the archive.

## Required progress checkpoint

Complete this checkpoint after each actionable task.
Do not wait until the end of `SPEC-TODO.md`.

1. Implement the task and add or update its tests.
2. Run the required verification.
3. Load `/skill:format-commit` for the message format, then commit the implementation and tests under this workflow's commit authorization.
4. Capture the implementation commit SHA.
5. Update `SPEC-TODO.md` with the task state, the observed test result, and the SHA.
6. Update the acceptance matrix only with observed evidence.
7. Before deciding whether to commit `SPEC-TODO.md`, run
   `git check-ignore -q --no-index -- <selected SPEC-TODO.md path>`. A successful
   check includes direct and parent-directory rules. If ignored, update it in
   place and do not add it. Otherwise commit the update as a separate evidence
   commit when the file is tracked.
8. Start the next task only after these steps finish.

Do not combine implementation commits or evidence updates.
Do not mark a criterion verified without evidence.

## Do not stop after one item

A progress checkpoint is not a stopping point. Do not return a final answer after one task, and do not ask for confirmation between tasks. After the checkpoint finishes, immediately begin the next unchecked task in the same turn. End the turn only when no executable task remains or a real blocker prevents further progress. If the host goal wrapper supplies a completion marker, use the marker exactly as instructed.

## Startup

Before editing:

1. Find the repository root.
2. Read `SPEC.md`, `SPEC-PLAN.md`, and `SPEC-TODO.md`.
3. Read the applicable `AGENTS.md`, `PLAN.md`, `PLANS.md`, and project configuration files.
4. Run:

   ```bash
   git status --short
   git branch --show-current
   git log -5 --oneline
   ```

5. Inspect existing uncommitted changes.
6. Do not overwrite, revert, stage, or commit unrelated changes.
7. Find the normal test, lint, format, type-check, and build commands.
8. Run a baseline check when it can identify existing failures.
9. Count the actionable unchecked tasks and map their dependencies.
10. Read [references/parallel-subagents.md](references/parallel-subagents.md) before parallel work.

If unrelated changes prevent safe isolation, use a worktree.

## Task scope

Before you write code:

- Read the requirement and the acceptance criterion for the task.
- Identify the affected files and components from the plan.
- Find the relevant tests.
- Find dependencies on unfinished tasks.
- Classify the task as P0, P1, or P2 for delegation.

Keep the change focused. Do not add unrelated refactors.

## Implement and test

Implement the smallest complete change that satisfies the task and its criterion.

- Follow repository conventions.
- Preserve behavior and security controls that the specification does not change.
- Avoid unnecessary dependencies.
- Keep public interfaces intentional.
- Keep required validation, error handling, and security controls.
- Add or update tests for behavior changes.
- Do not weaken tests to make them pass.

Use unit tests for isolated logic.
Use integration tests for module interaction.
Use regression tests for defects.
Use structural checks for build, lint, or format changes.
Do not add unit tests for document or metadata changes only.

## Verify and repair

Run the narrowest useful check first.
Run broader checks when the task requires them:

```text
focused test
→ related test suite
→ type check
→ lint or format check
→ build
```

When a check fails:

1. Decide whether the change, the environment, or earlier work caused the failure.
2. Fix a failure that the change caused.
3. Run the check again until it passes.
4. Record a pre-existing or environmental limitation under `Blockers`.

Do not hide a failure by deleting assertions, skipping tests, or reducing coverage. Only the specification can permit such a behavior change.

## Review and commit

Before the implementation commit, inspect:

```bash
git status --short
git diff
git diff --cached
```

Confirm that the commit contains only the current task.
Check for missing tests, secrets, credentials, generated files, and local environment files.
Stage explicit paths.
Load `/skill:format-commit` and use its implementation commit format. This workflow owns the authorized commit:

```text
type(system): short imperative phrase
```

After the commit, capture the final SHA:

```bash
git rev-parse HEAD
```

## Record evidence

Update the task immediately after the implementation commit.
Keep `Importance Level`, `Requirement`, `Acceptance`, `Description`, and `Test Description`.
Add the completion state, the commands that ran, the observed `Test Result`, and the full `Commit Hash`.

Use `[x]` only when the task is complete.
Do not claim a passed check unless you ran it.
The SHA must identify the implementation commit. It must not identify the evidence commit.

## Blocked tasks

A task is blocked when it needs missing information, access, approval, hardware, a product decision, or a specification change.

When a task is blocked:

1. Leave its checkbox unchecked.
2. Add the cause and the unblock condition under `Blockers` in `SPEC-TODO.md`.
3. Continue with later independent tasks when safe.
4. Report the blocker at the end.

Do not invent manual test results, platform results, API responses, or UI observations.

## Completion

The set is complete when every task is checked and every acceptance criterion has evidence.

1. Confirm that the acceptance matrix has no `Pending` or `Not verified` row.
2. Run the broadest reasonable repository checks.
3. Run:

   ```bash
   git status --short
   git log --oneline --decorate -20
   ```

4. Confirm that no agent scratch files, credentials, or temporary worktrees remain.
5. Report the task count, the verification result, the branch, the working-tree state, and the latest commits.
6. Ask the user to run `/skill:spec-planner` to archive the completed set.

Do not claim completion when an executable task remains or a criterion lacks evidence.

## Final check

Confirm that each checked task has a truthful test result and an implementation commit hash.
Confirm that each acceptance criterion shows observed evidence.
Confirm that every blocker names a cause and an unblock condition.
Confirm that the specification set is unchanged except for task state, evidence, and recorded plan corrections.
Confirm that no test result, commit hash, or observation is invented.
