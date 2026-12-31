# Metadata-only session worker

`NewSessionWorker` creates owned logical session state. It does not create a process, display, desktop helper, or browser.
The initial state is `created`, with read-only access and no observation.
An available backend report does not make the session ready or authorize an effect.
A disabled worker refuses direct tool requests as well as live requests.

The worker serves `computer_session` status, capabilities, cancel, and close through the existing validated boundary.
Desktop open, observation, and input remain denied for enabled workers too.
The schema version remains `1.0`. No new model-facing approval field exists.

## Identity and lifecycle

Each worker has its own session ID, epoch, controller, context, and retained reference set.
Reference acceptance requires current generation, exact kind, retained membership, and the owning worker.
An epoch-shaped string alone does not establish membership.
The worker retains at most `MaxSessionHandles`, currently 256 references.
The trusted host must bound and refresh reference lifetimes in the eventual adapter integration.

`RecordObservation` stores only an approved observation ID after session, generation, and window membership checks.
It does not store warnings, application text, screenshots, or frame content.
The trusted caller must complete observation consent and output-scope checks before recording that ID.
A recorded synthetic observation does not establish live desktop readiness.

Close and cancel are idempotent. Both cancel the owned context, clear retained references, and invalidate the generation.
Parent cancellation also closes logical state. A worker or display failure can mark the worker failed through `Invalidate`.
A failed worker does not restart automatically or replay a previous request.
An explicit new worker starts with new identity and read-only access.

## Linux private IPC

`ServeConnection` serves one existing Unix connection. The caller must create the listener through the reviewed private-directory path.
The worker checks the kernel peer UID against its bound owner before reading requests.
The existing strict JSON-RPC parser and bounded big-endian framing remain effective.
Multiple metadata requests can use the same connection and worker.

Reads and writes have bounded deadlines. Session cancellation interrupts pending reads without waiting for an audit writer.
A final close reply can finish before the connection closes. A pending write remains subject to its transport deadline.
A failed reply reports `OUTCOME_UNKNOWN`, invalidates active logical state, and never triggers automatic replay.
The status does not claim that a failed write proves an action did not occur.

A same-UID Unix endpoint does not isolate applications from other processes with that UID.
The production host must bind each endpoint to its Spore session and approved sandbox gateway.
A Windows helper needs a separate authenticated transport and Windows identity checks.

## Current acceptance limits

Tests use metadata workers, synthetic references, and temporary private Unix sockets.
No daemon executable, owned graphical process, live input, process-tree cleanup, or Windows transport is implemented here.
Real worker startup, stop routing, seat cleanup, policy integration, and full lifecycle acceptance remain separate requirements.
