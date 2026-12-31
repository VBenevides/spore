# Parallel workspace preparation

## Scope

`harness.OpenParallelJobs` is a Linux host API for a caller-selected worktree or disposable clone. It wraps the existing job manager.
It is not a model-facing tool, a scheduler, a worktree creator, or a graphical launcher.
Production tool registration does not use this API yet.

Preparation resolves the operator directory, selected target, environment workspace, state directory, and artifact directory.
It refuses the operator workspace, an ancestor of that workspace, and aliases that resolve to either location.
A nested target is valid only if Git identifies that target as a separate repository root.
A normal source subdirectory is not a separate workspace.

The caller must supply a dedicated environment that reports filesystem isolation and uses the selected target.
This check trusts the host backend. It does not prove isolation at the operating-system boundary.
The caller must not grant write access to the operator workspace through additional mounts or other host permissions.
The API does not select another backend or enable unsandboxed execution.

## Host procedure

1. Select an authorized, existing worktree or disposable clone.
2. Supply each required source file and its exact expected bytes in `ParallelWorkspace.RequiredFiles`.
3. Create a dedicated sandbox environment for the selected target through the existing host policy.
4. Supply an existing state directory outside the operator workspace or inside the separate target.
5. Call `OpenParallelJobs` with the operator directory, target, environment, state directory, and session identity.
6. Use the returned job manager with the existing command and service mechanisms.
7. Call `ParallelJobs.Shutdown` when the task ends or the host cancels it.
8. If cleanup fails, retain the handle and retry cleanup before resource reuse.

Preparation does not read operator source files, copy changes, reset files, stash changes, or create commits.
A missing or different required source file blocks preparation.
A nil or empty requirements map declares no required source files. It does not establish equivalence with the operator source.
An empty expected value requires an existing empty regular file.
Required source bytes have an aggregate limit of 8 MiB.
Relative traversal and symlinks that leave the target fail. Special files cannot block a baseline read.
Errors do not include source values or filenames.

## Resource ownership

A private `.agent-work/parallel-workspace.lock` file holds a nonblocking operating-system lock.
The reservation directory must have mode `0700`. The regular, singly linked lock file must have mode `0600`.
Both must belong to the current effective user. Preparation does not change existing permissions or replace unsafe resources.
Concurrent task owners and path aliases cannot acquire the same reservation.

The lock file remains after shutdown. Its presence alone does not indicate an active owner.
Preparation does not unlink that file because a replacement inode could allow concurrent ownership.
Process exit releases the operating-system lock without a stale process-marker takeover.
These locks coordinate cooperating host processes. They do not isolate hostile processes with the same user identity.

A successful open transfers the dedicated environment to `ParallelJobs`.
A failed open leaves environment ownership with the caller.
Shutdown first stops and waits for the existing job manager, then shuts down the owned environment.
The workspace reservation remains held if either cleanup step fails.
Repeated successful shutdown does not stop the environment again.
Do not reuse the embedded job manager after shutdown.

The existing job manager retains its job, service, dependency, deadline, and output bounds.
The supplied sandbox environment retains its CPU, memory, and other host limits.
Preparation does not increase a limit, claim arbitrary host ports, or stop a process to resolve a collision.
A service must report its own bind or readiness failure through the existing lifecycle result.

## Evidence limits

The focused tests use synthetic Git repositories, mock environments, operating-system file locks, and a loopback port fixture.
They check operator-file preservation, invalid targets, source baselines, ownership races, cancellation, and cleanup failures.
Separate existing service tests cover non-graphical subprocess readiness and shutdown.
This evidence does not establish real sandbox mount isolation, graphical compatibility, or all host resource-limit boundaries.
No browser, GUI application, compositor, capture, or input operation is part of this API or its tests.
