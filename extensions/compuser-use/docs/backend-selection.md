# Explicit backend selection

`SelectBackend` binds one host-selected service ID to the existing harness `Backend` interface.
The caller supplies a trusted inventory, a session context, and a `StageGate`.
Selection does not inspect environment variables, connect to a display, or start a driver.
An empty selection is invalid even when the inventory has one service.

## Route labels

| Kind | Route label | Native acceptance label |
|---|---|---|
| `sway` | Sway Wayland | Native Wayland |
| `gnome` | GNOME Wayland | Native Wayland |
| `kde` | KDE Wayland | Native Wayland |
| `x11` | X11 server | Native X11 |
| `xwayland` | XWayland client route | Neither native matrix row |
| `wslg` | WSL Linux GUI route | Separate WSL row |
| `windows` | Windows helper route | Separate Windows row |

These labels describe the selected route. They do not establish measured compatibility or authorize a connection.
A missing ID returns an unavailable selection. A missing driver or a false availability flag also makes the route unavailable.
Duplicate IDs, unknown kinds, and invalid identifiers fail before dispatch.
Multiple services can have the same kind if their IDs differ.

## Capability results

Each capability reports `supported`, `authorized`, and `reason` separately.
The fixed reasons are `available`, `unavailable`, `unsupported`, and `permission_denied`.
Service unavailability takes precedence, then unsupported capability, then missing permission.
Permission does not imply support. Support does not imply permission.
A capability report is a detached value. Changing it does not change retained grants.

The driver selection stays fixed after construction. Changing the source inventory does not redirect later calls.
A missing service or a driver failure never selects another route.
The selected driver remains responsible for current target identity, ownership, consent, and cancellation.

## Existing validation and stage checks

`Invoke`, `InvokeJSON`, and `InvokeRPC` retain the current strict parser and semantic validation.
Unknown or duplicate fields, missing required values, incompatible versions, and action-budget failures remain pre-dispatch errors.
The action limit remains `MaxActions`, currently eight. Zero actions and nine actions are invalid.
A schema-valid action still receives `PERMISSION_DENIED` from the code-only stage gate.
The selected backend checks required capability grants and always wraps its driver with that gate.
No caller can enable desktop input merely by setting all capability booleans to true.

## Identity and version rules

The three public tool names and schema version `1.0` remain unchanged.
Backend selection belongs to trusted host configuration, not a new model-facing JSON field.
The current session, generation, window, observation, snapshot, and frame IDs retain their existing contracts.
IDs remain opaque references, not evidence of a live operating-system object.
Real adapters must revalidate process and window identity before effects. A matching title alone is insufficient.
These metadata reports do not replace the existing approval guard.

The tests use mock inventories and callback drivers only. No native display or Windows helper compatibility is claimed.
