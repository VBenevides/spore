---
name: bug-analysis
description: Find the root cause of a defect, failure, regression, or unexpected result. Use it for errors, incidents, logs, or failed tests. Produces BUG_REPORT.md.
---

# Bug Analysis

Use evidence to find the root cause of a symptom.

## Required output writing

Apply `ste-writing` to all new or revised output prose, including reports and status summaries.
Read [references/STE_WRITING.md](references/STE_WRITING.md) before writing. The bundled rules work offline.
Use strict mode for instructions and safety text. Use STE-flavored mode for descriptive reports.
Complete the required writing review before saving or returning output.
Preserve literal evidence, code, commands, hashes, and required output fields.

## Core contract

- Write a caller-specified output path when provided. Otherwise write
  `.agent-work/bug-analysis/BUG_REPORT.md`.
- Primary output: `BUG_REPORT.md`.
- Reproduce the issue or collect evidence before you state the root cause.
- Distinguish symptom, contributing factors, and root cause.
- Do not propose a fix from an error message alone.
- First, show the cause-and-effect chain.
- `BUG_REPORT.md` owns the regression plan. Do not create a separate `TEST_PLAN.md`.

## Artifact layout

Write the final report at the caller path or `.agent-work/bug-analysis/BUG_REPORT.md`.
Put auxiliary files under `.agent-work/bug-analysis/` in these subfolders: `inventory/` for reproduction inventories and source lists, `checkpoints/` for investigation checkpoints, `results/` for logs, reproduction output, and evidence, and `history/` for superseded notes.
Do not place auxiliary files beside `BUG_REPORT.md` or at the `.agent-work` root.
Create a subfolder only when a file needs it.

## Workflow

1. Record:
   - expected behavior
   - actual behavior
   - environment
   - reproduction steps
   - frequency and scope
2. Reproduce the issue when this action is safe and practical.
3. Inspect relevant logs, stack traces, tests, recent changes, configuration, and code paths.
4. Form hypotheses.
5. Test the hypotheses. Use the least costly evidence that can distinguish them.
6. Trace the failure to the earliest incorrect state or violated invariant.
7. Identify affected components and the probable scope.
8. Determine whether the bug is:
   - regression
   - latent defect
   - configuration/environment issue
   - dependency/platform change
   - invalid assumption
   - data issue
9. Propose the smallest correct fix direction.
10. Define each required regression test.
11. Include its scenario, expected result, test layer, and validation command.

## BUG_REPORT.md format

```markdown
# Bug Report: <title>

## Summary
## Expected Behavior
## Actual Behavior
## Environment
## Reproduction
## Evidence
## Root Cause
## Contributing Factors
## Affected Components
## Blast Radius
## Proposed Fix Direction
## Regression Tests Required
## Risks
## Open Questions
```

If evidence does not prove the root cause, write `Root Cause: Unconfirmed`.
List the main hypotheses and the evidence required to test them.

For each confirmed bug, define a regression test that fails before the fix.
The same test must pass after the fix.
If this test is not practical, explain why. Define the smallest reliable alternative check.

## Handoff

- If behavior needs clarification, record the open question in `BUG_REPORT.md` and ask the user for the intended behavior. Do not start planning or implementation before the user answers.
- Otherwise load and execute `/skill:todo-planner` only when the current request or delegated context explicitly authorizes that handoff; otherwise recommend the command with `BUG_REPORT.md` as input.
- For security-relevant defects, recommend `/skill:engineering-audit focus=security` with `BUG_REPORT.md` as input. Do not run that review unless the user explicitly invokes it or an authorized handoff carries that provenance. Ordinary security checks do not require that workflow.

## Completion checks

- Evidence supports the root cause, or the report marks it as unconfirmed.
- The report gives reproduction steps when possible.
- The report identifies the affected scope.
- The report defines regression verification.
- The proposed fix addresses the cause and not only the symptom.
