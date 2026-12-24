# Parallel Subagent Playbook

Use this reference when a TODO has enough independent work to benefit from parallel execution.

## Objective

Keep the main agent focused on orchestration and integration while subagents execute bounded independent work.

## Minimum expectation

Delegation is off by default. When the optional `delegate` tool is enabled and
safe isolation is available:

- 4+ actionable leaf TODOs and at least 2 independent workstreams -> spawn at least 2 children.
- Large milestones with disjoint ownership -> prefer 3–5 concurrent children.
- Small TODOs -> still use read-only support children when exploration, review, or testing can proceed independently.

Spore delegation runs each child in a private workspace copy. Use the `delegate`
actions `spawn`, `status`, `wait`, `inspect`, `read`, `apply`, and `discard`.
The configured `max_subagents` value bounds concurrent children. The default is 2
and the accepted range is 1–8. Do not invent flags, `cwd`, or other isolation
arguments. If delegation is unavailable, execute sequentially and record the
reason. If writer isolation cannot be dispatched, implement sequentially;
read-only support can still be delegated where safe.

## Dependency map

Classify:

```text
P0 = integration-sensitive/main-path
P1 = independent implementation
P2 = independent support/review/testing
```

Example:

```text
P0: wire account switch service into the main request path
P1: implement account repository
P1: implement SQLite migrations
P1: implement rollout token parser
P2: design parser fixtures
P2: review auth-file secret handling
```

## Workspace isolation pattern

Each writing child requires an isolated workspace. Spore delegation supplies a
private workspace copy for each child. A separate branch in the same directory
is not writer isolation. Do not add a Git worktree for a delegated child unless
the user explicitly asks for one. Do not invent `cwd` or isolation parameters.

`code_worker` is a persistent runtime inside a sandbox that supports a live
runtime. It keeps state between calls for one conversation. It does not create
a separate workspace copy and is not a writer-isolation mechanism. Use
`code_worker` only for bounded stateful checks, not for parallel writers.

If delegation is unavailable, execute implementation items sequentially. Give
each child explicit file ownership. Do not let children modify `TODO.md` in
parallel.

## Integration loop

```text
child finishes
   ↓
main inspects the completion report and changed files
   ↓
apply accepted changes
   ↓
rerun focused verification in the main workspace
   ↓
fix integration issues
  ↓
canonical implementation commit
  ↓
record SHA in TODO.md
  ↓
evidence commit
  ↓
discard the finished record and admit another child
```

## Good agent roles

### Implementation agent
Owns a leaf TODO and tests.

### Scout
Maps files, APIs, dependencies, and risks without editing.

### Test planner
Finds the strongest focused verification and missing coverage.

### Reviewer
Inspects integrated changes for correctness/regressions.

### Debugger
Reproduces failing tests and proposes minimal fixes.

### Security reviewer
Checks secrets, permissions, input validation, and unsafe filesystem/process behavior.

## Avoid

- Multiple writers in one workspace copy.
- Two children editing the same central manifest or migration.
- Letting children independently mark TODO items complete.
- Treating a child's provisional commit as a canonical hash.
- Spawning children with vague goals like "work on the backend."
- Waiting for all children to finish before integrating completed independent work.
