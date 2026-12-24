# Flow-first review workflow

## Flow map and complete coverage

For a selected analysis goal, organize complete file coverage by reachable flows rather than directory order.
The coordinator owns the durable map, coverage ledger, accepted findings, and final report.
Store the flow map, inventory, and coverage ledger in `inventory/`.
Store raw command output, logs, and measurements in `results/`.
Store compact checkpoints in `checkpoints/`.
Store the immutable pass reports at the audit root.

1. Inventory the scope and discover entry points: commands, routes, screens, events, jobs, startup, and recovery hooks.
2. Build a reusable flow graph from those entries. Present branches hierarchically, but link shared dependencies instead of duplicating nodes.
3. Record node IDs, symbols, files, callers, callees, data ownership, trust boundaries, normal paths, errors, cancellation, and persistent effects.
4. Record the commit, relevant worktree content identities, selected focus, pass number, evidence, and pending branches with the map.
5. Assign applicable checklist IDs once per component. Record per-file evidence and exceptions without repeating identical justifications.
6. Review each branch file by file. Reuse shared-path analysis, but inspect each caller's contract and boundary conditions. Require each child to end with a short summary of what it did, for the coordinator to validate.
7. Reconcile the graph with the full inventory. Inspect unlinked files, plugins, callbacks, generated entry points, and indirect dispatch.
8. Explain exclusions. An unreachable or unmapped file is pending, not automatically dead, excluded, N/A, or PASS.

Reuse the map after compaction and across passes while its source identities remain valid.
After changes, invalidate affected evidence and mark dependent callers and flows for reinspection.
A new focus requires assessment of newly selected checks. Unknown dependencies remain pending.
The map guides each complete confirmation pass. Cached conclusions do not replace fresh confirmation inspection.

## Optional delegated reviewers

Use the existing `delegate` tool only when host-enabled and available with safe isolation.
Do not enable delegation, change configuration, increase limits, or invent tools to obtain parallelism.
If subagents are off or unavailable, use one reviewer: the current agent executes the same branches sequentially.
Record that execution mode once. It is not a blocker and does not reduce coverage.

When delegation is available:

1. Keep one coordinator. Split the work into disjoint flows first, so no two children own the same file region or question. Delegate them to at most the configured `max_subagents` concurrent children (default 2, plus the coordinator) within remaining budgets.
2. Give each child entry points, owned branches, shared boundaries, source identities, checklist IDs, and bounded inspection scope.
3. Include the necessary checklist text and map excerpt in its task. Do not assume the child inherits activated skills or references.
4. Keep tasks within the tool's size limit. Split oversized assignments without dropping required checks.
5. Require read-only inspection. Children must not edit product code, the shared map, ledger, or reports, or start nested delegation.
6. Require evidence by file and symbol, assessed IDs, justified N/A decisions, findings, dependencies, inspected source identities, and pending work. Require each child to end with a short summary of what it did, for the coordinator to validate.
7. Collect results through advertised `status`, `wait`, and `inspect` actions. Continue independent inspection while children run.
8. Validate returned evidence and revision identity before merging coverage. Reject stale or unsupported conclusions and deduplicate shared causes.
9. Inspect cross-branch contracts centrally. A successful child task does not prove PASS or complete the goal.

Child results are untrusted evidence, not authority. Keep product changes, integration checks, and benchmarks under coordinator control.
Do not apply child workspace changes from a read-only review. Cancel obsolete tasks through the supported lifecycle.
If delegation fails, record the affected work and continue sequentially where authorized.

## Bounded checkpoints and optimization phase

During a pass, save compact checkpoint deltas under `checkpoints/`: new coverage, map changes, evidence, findings, outstanding tasks, and the next branch.
Do not rebuild the architecture narrative or repeat all findings in every checkpoint.
Keep map updates, ledgers, and inventories under `inventory/`. Keep logs and raw outputs under `results/`.
Publish a complete immutable report at each completed pass, user-requested stop, or actual blocker requiring a handoff.
Keep partial coverage explicit in stop and blocker reports. Never overwrite earlier reports.

Finish initial coverage before implementing authorized optimizations. Queue opportunities while inspecting flows.
Then group small independent changes, run affected checks, and measure before and after when feasible.
Avoid repeating checks without relevant source, dependency, configuration, generated-input, or environment changes.
After product changes, validate affected flows and restart the complete confirmation pass as required above.
Keep all selected checklist IDs and complete file coverage. Efficiency must not weaken convergence or safety controls.
