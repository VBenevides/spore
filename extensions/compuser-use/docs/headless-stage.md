# Headless dispatch boundary

The harness core provides an opt-in `StageGate` for trusted adapters.
A new gate starts in `CodeOnly`. Its zero value refuses dispatch.
The gate does not start a browser, connect to a display, or register a Spore tool.

## Policy

| Effect | CodeOnly | BrowserFixtures |
|---|---|---|
| Logical session metadata | Allowed | Allowed |
| Headless browser callback | Denied | Allowed |
| Headed browser callback | Denied | Denied |
| Desktop observation | Denied | Denied |
| Desktop input | Denied | Denied |
| GUI file opening | Denied | Denied |

`StageController` belongs to trusted host code. Model arguments, stored profiles, and JSON cannot construct that authority.
`SetStage` requires the matching controller. Unknown stages fail without changing policy.
A stage change cancels active callbacks. `Close` cancels callbacks and permanently blocks new work without waiting for them.
A cancelled callback cannot report success merely because it returns a value. An unreported dispatch outcome remains unknown.

## Existing call boundary

`StageGate.Wrap` returns a `Backend` for `Invoke`, `InvokeJSON`, and `InvokeRPC`.
Existing strict parsing and validation still run before that backend receives the request.
Session `status`, `capabilities`, `cancel`, and `close` use logical metadata dispatch.
Desktop session opening, observations, and input remain denied in both supported stages.
Trusted metadata implementations must enforce session ownership and must not start graphical workers.

The wrapper does not change the current schemas, tool names, or approval guard.
It does not register Computer Use in Spore or modify the legacy browser tool.

## Adapter requirements and limits

1. Keep the controller outside model-facing request handlers.
2. Classify effects in trusted adapter code, not in model arguments.
3. Check callback cancellation immediately before each external effect.
4. Clean up only resources owned by the cancelled operation.
5. Do not retry uncertain effects automatically.
6. Do not use another display or browser as a fallback.

This callback gate is not a filesystem, network, environment, or kernel isolation boundary.
It cannot determine whether arbitrary shell code starts a GUI application.
It cannot stop a callback that ignores cancellation or lies about its effect.
Child-environment restrictions, reviewed test selection, process cleanup, private fixtures, and Spore adapter integration remain separate requirements.
The existing live compatibility gates remain closed. No `BrowserFixtures` execution is authorized by this document.

## Verification scope

The stage tests use callbacks and counters only. They launch no browser, desktop helper, or graphical application.
They cover denied effects, forged fields, saved-state rejection, unavailable callbacks, current-policy checks, browser-only permissions, cancellation, and invalid inputs.
They do not verify real child environments, runner selection enforcement, browser behavior, or graphical isolation.
