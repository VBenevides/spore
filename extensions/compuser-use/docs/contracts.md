# Version 1 contract decisions

These decisions precede the first core implementation.
The independent workspace lives at `extensions/compuser-use` and uses the MIT license.
The core has no provider SDK, harness import, desktop process launcher, or agent loop.

## Public operations

Keep the exact tool names `computer_session`, `computer_observe`, and `computer_execute`.
Use discriminated `operation` and `type` unions. Reject unknown fields at every typed request level.

- Session operations: `open`, `status`, `capabilities`, `cancel`, and `close`.
- Observation operations: `list_windows`, `state`, `search_tree`, and `tree_page`.
- MVP actions: `click`, `move`, `scroll`, `type_text`, `keypress`, `activate`, `set_value`, `focus_window`, and `wait_for`.
- Declarative wait conditions: `focused`, `exists`, and `value_equals`.

`click` requires exactly one element or point target. Elements carry `snapshot_id` and `ref`.
Points carry `frame_id`, `x_px`, and `y_px`. Coordinates must be finite and nonnegative.
Actual frame bounds, identity, capability, focus, and authorization remain backend and policy checks.
No schema-valid request grants permission or authorizes an input event.

`drag` and `launch_app` remain unsupported until their later plan items pass.
Shell, executable, script, clipboard, and approval fields are not public MVP operations.
Literal text may contain code. The core treats it as text, not an executable command.
Requested access is `read_only` or `read_write`. A request for write access is not a grant.
Only `desktop` session mode is accepted before the separate-desktop gate.

## Limits and deadlines

- Accept one through eight actions per execution request.
- Accept execution deadlines from 1 through 30000 milliseconds.
- Measure expiry from a trusted monotonic receipt time. The exact deadline instant is expired.
- Accept wait deadlines within the execution deadline, without code-based conditions.
- Limit text and value input to 16384 UTF-8 bytes. Empty text remains valid.
- Limit AX views to 500 nodes and 16384 bytes. Keep screenshot and OCR requests explicit.
- Limit query text to 4096 bytes, page size to 500, and image width to 4096 pixels.
- Bound every wire frame to 1048576 bytes before allocation or JSON parsing.
- Bound request IDs to 128 ASCII letters, digits, underscores, or hyphens.

Unsupported OCR requests return `UNSUPPORTED`. They never trigger a capture fallback.
The core validates each action before calling a backend, including requests constructed by native callers.
A backend must recheck the deadline immediately before real dispatch.

## IDs and generations

A session epoch combines a random 128-bit session nonce with a nonzero 64-bit generation.
Object IDs include the kind, session nonce, generation, and another random 128-bit nonce.
The wire spelling is `<kind>_<session nonce>_<generation>_<object nonce>`, using lowercase hexadecimal components.
Kinds are `ses`, `win`, `obs`, `snap`, and `frame`.
Element references remain snapshot-local identifiers, not global authority.

Treat IDs as opaque handles. Do not infer authorization, process identity, or geometry from them.
A generation restart invalidates all previous object IDs. Another session nonce cannot accept them.
Generation overflow fails instead of wrapping. The runtime must also check retained-object membership and owner identity.
Those runtime checks belong to CU-02, CU-03, and the security items.

## Version policy

The current schema version is `1.0`. Every wire call carries an explicit `schema_version`.
Reject unknown majors, malformed versions, leading zeroes, and versions without exactly two numeric components.
Accept another minor version only with the known request fields and operations.
Additive response metadata may evolve within major 1. Request fields remain strict until the receiver implements them.
A client must negotiate a new capability before sending a new field. No unknown-field fallback exists.
Incompatible operation or field semantics require a new schema major.

## Local wire contract

Use JSON-RPC `2.0` with a string `id`, a public tool `method`, and typed `params`.
The params contain `schema_version` and `arguments`. Notifications, JSON-RPC batches, and duplicate fields are invalid.
Prefix each JSON payload with a four-byte unsigned big-endian length. Reject empty or oversized frames.
The shared user-owned daemon owns sessions. CLI and MCP stdio adapters are clients, not session owners.
MCP framing stays in its adapter. Do not confuse it with the private daemon framing.

The core defines framing and validation, not a listening endpoint.
CU-S03 must validate private runtime paths, socket ownership, peer identity, export permissions, and audit handling before a daemon becomes available.
No TCP endpoint, approval endpoint, or automatic desktop connection exists in this core.

## Errors and backend boundary

Preserve every section 8.5 error code. Add `INVALID_REQUEST` and `INCOMPATIBLE_VERSION` for contract failures.
Errors contain `retryable`, `dispatched`, `request_id`, `action_index`, `message`, and `recovery`.
`dispatched` is `true`, `false`, or `"unknown"`. Unknown outcomes require observation before another attempt.
Schema failures report `dispatched: false`. Do not echo text, executable strings, or malformed payloads in error messages.
A backend error keeps its dispatch outcome, action index, and recovery instruction.
The call boundary fills a missing request identity without replacing the backend error.

Backend implementations receive an immutable validated call. A validated call is not trusted approval.
The backend owns capability checks and typed operations. The core never starts a process or sends input itself.
CLI, MCP, and native adapters must use the same validation boundary.
Live desktop implementation remains blocked by the Phase 0 compatibility gate.
