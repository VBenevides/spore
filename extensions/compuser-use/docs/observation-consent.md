# Exact observation consent

`Guard.ApproveObservation` records trusted consent for one validated `computer_observe` state request.
`Guard.Observe` consumes that consent before its callback runs.
The trusted controller remains outside tool arguments and observed application content.
Read-only session access does not grant capture or accessibility observation.

The approval binds the exact request, owner, session, generation, window, application, and inspected target state.
The current target must be verified, permitted, supported, and classified as normal.
Sensitive windows, lock screens, elevation prompts, foreign owners, and changed targets fail before the callback.
Approval expires within 30 seconds and no later than the request deadline.
Replay, changed requests, and changed target state cannot reuse a consumed approval.
A callback failure or panic does not restore consent.

A guard restart or access change clears pending observation consent.
JSON restoration into a guard fails. Saved state cannot grant access.
This path covers exact state observations only. It does not authorize an unscoped window list or another observation operation.

## Integration requirements

1. Resolve current target evidence through a trusted adapter.
2. Request consent through the trusted controller.
3. Keep the selected backend behind `StageGate`.
4. Apply `CapturePolicy` before capture or remote image delivery.
5. Revalidate target identity and the effective policy before each effect.
6. Treat application text and accessibility content as untrusted data.

Observation consent never authorizes input, focus changes, clipboard access, or remote image export.
Terminal input remains a mutation. Its approval text must state that terminal input can execute code.
The existing mutation guard still requires read-write access, exact approval, and an authorized input route.

## Current limits

The tests use synthetic requests, target evidence, and callback drivers.
The code-only stage gate still rejects all desktop observation, even after exact observation consent.
This library does not register a tool, show a consent dialog, inspect a display, or prove sandbox isolation.
Production adapter enforcement, trusted approval presentation, and operating-system isolation require separate integration and acceptance evidence.
