# Private seat ownership

`SeatBroker` coordinates retained ownership and cleanup metadata for explicitly registered private seat IDs.
The broker does not discover displays, perform input, authorize actions, or release physical keys.
A `SeatController` belongs to trusted host code. Tool arguments and restored JSON cannot create that authority.

Only one lease can own a seat. Each lease binds an owner, session, generation, seat, issued ID, and expiry.
The maximum lease duration is 30 seconds. A separate seat can have another owner at the same time.
A copied handle, detached metadata record, expired handle, or previous owner's cleanup cannot authorize a new operation.
Each active lease permits only one in-flight operation.

## Driver contract

1. Keep every effect behind the existing approval and stage checks.
2. Reserve the operation with `BeginInput` before input dispatch.
3. Record each pressed key or button before the driver attempts its press.
4. Clear a tracked release only after the driver confirms that release.
5. Check lease cancellation and current policy before every later action.
6. Report completion through `EndInput`.
7. If completion is uncertain, report `false`.

The broker tracks at most eight held keys and the three supported mouse buttons.
Repeated press records are idempotent. Cleanup snapshots are detached values, not mutable broker state.
The broker does not store typed-text payloads or write an audit log.

## Stop and cleanup

`Stop` cancels the current lease immediately and returns its tracked cleanup snapshot.
It does not wait for an active driver, model request, user interface, or audit sink.
The stopped lease cannot start another operation or record another press.

1. Use the approved private driver to attempt release of every tracked key and button.
2. Use a separate bounded cleanup context, not the cancelled action context.
3. Wait for the active operation to finish or establish its termination through the trusted host.
4. Call `ConfirmReleased` only with the verified cleanup result.

An active operation keeps the seat busy. Failed or uncertain cleanup keeps the seat quarantined.
A later lease cannot bypass that quarantine. Positive trusted cleanup confirmation clears ownership without replaying any action.
An expired idle lease can be replaced only when no operation or held input remains and the seat is not quarantined.

## Platform and integration limits

All clients of one physical desktop must use one authoritative broker.
Separate per-distribution brokers do not prevent concurrent Windows input.
The Windows-side helper must own the shared Windows seat, authenticate its clients, and enforce this ownership boundary.
A trusted adapter must report detected human intervention through the stop path. This broker does not detect focus or human input.

The tests use metadata, cancelled contexts, and synthetic worker state only.
No physical key release, desktop connection, Windows helper, cross-process arbitration, or intervention detection has been verified.
The code-only stage gate still denies all desktop input. Lease ownership does not relax that gate.
