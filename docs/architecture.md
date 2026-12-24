# Component boundaries

The engine runs without a terminal. The TUI imports only the wire protocol and client transport dependencies.

```text
models      policy      protocol
   \         /             |
      agent                tui
        |
      tools
        |
     harness
        |
      server ----- protocol
```

`spore-agent` owns provider, tool, context, and session contracts. `spore-policy` owns backend-neutral execution contracts. Tool implementations depend on these contracts, not the reverse.

Provider adapters own endpoint and authentication details. Execution adapters own runtime-specific settings and capability checks. Neither belongs in protocol types.

Session records and process-local events are not the wire contract. The server translates application events into protocol events.

A text-only completion that stops at the provider's output limit is continued at most twice per user turn. The continuation instruction is ephemeral, tool turns are never continued, and an exhausted budget leaves a metadata-only `truncated` session record. See [truncated-answer continuation](continuation.md).

Optional modules must not start work merely because their code is linked. Activation and shutdown are explicit.

## Runtime context

This view shows process and trust boundaries, not crate dependencies. The user starts the TUI, which exchanges JSON-RPC with the server. The server owns provider calls, state, and execution.

```mermaid
flowchart LR
    User["User"] -->|"Terminal input"| TUI["spore-tui process"]
    TUI -->|"JSON-RPC stdio"| Server["spore-server process"]
    Client["Local API client"] -->|"Authenticated loopback HTTP"| Server
    Server -->|"HTTPS model requests"| Provider["External provider"]
    Server -->|"Read and write"| State["Private state directory"]
    Server -->|"Authorized tool operations"| Backend["Execution backend"]
    Backend -->|"Configured filesystem access"| Workspace["Workspace"]
```

## Server components and resources

The harness and proxy run inside the server process. The proxy handles model requests without agent tools or journal access. The harness controls agent turns and execution policy. At server startup, it also starts the model catalog refresh and the Ouro skill check in the background.

```mermaid
flowchart LR
    Protocol["Server request loop"] -->|"Agent commands"| Harness["Application harness"]
    HTTP["Loopback proxy listener"] -->|"Decoded model requests"| Models["Provider adapters"]
    Harness -->|"Model requests"| Models
    Harness -->|"Policy-controlled tools"| Execution["Execution environment"]
    Harness -->|"Journal records"| Journals["Session store"]
    Catalog["Model catalog refresh"] -->|"HTTPS GET without credentials"| Public["Public model catalog"]
    Catalog -->|"Atomic write"| Stored["model-catalog.json"]
    Sync["Ouro skill check"] -->|"Run ouro skill"| Ouro["Ouro executable"]
    Sync -->|"Replace a different file"| Skill["Local ouro-quality skill"]
    Cleanup["Startup or explicit cleanup"] -->|"Lock idle journals"| Journals
    Cleanup -->|"Delete expired owned data"| Scratch["Session scratch and saved payloads"]
```

| Component or resource | Responsibility and source | Consumers and interface | Lifecycle and boundary |
| --- | --- | --- | --- |
| TUI | [Entry point](../crates/spore-tui/src/main.rs) | User, terminal, JSON-RPC client | Starts the sibling server executable |
| Server | [Request loop](../crates/spore-server/src/lib.rs) | TUI over stdio JSON-RPC | Owns application state and optional proxy lifecycle |
| API proxy | [Listener and adapters](../crates/spore-server/src/api_proxy.rs) | Local HTTP clients | Loopback-only, separate proxy key, no agent tool execution |
| Harness | [Application](../crates/spore-harness/src/application.rs) | Server commands and model events | Owns the session route and execution environment |
| Journals | [Session store](../crates/spore-harness/src/sessions.rs) | Harness and maintenance lock | Private durable files, retained while open |
| Cleanup | [Storage policy](../crates/spore-harness/src/storage.rs) | Startup and `clean_storage` | Deletes expired idle sessions and owned data, including favorites |
| Model catalog | [Refresh](../crates/spore-harness/src/model_catalog.rs) | Server startup and `spore-server catalog` | Additive entries in `model-catalog.json`, see [model discovery](model-discovery.md) |
| Ouro skill check | [Check](../crates/spore-harness/src/ouro_skill.rs) | Server startup | Changes only an existing regular `SKILL.md` and keeps `SKILL.md.bak` |
| Goals | [Goal records and templates](../crates/spore-harness/src/goals.rs) | `/goal` commands and the server | One private record for each session |
| Installation | [Installer](../scripts/install_release.sh) | Prebuilt archive files | Copies binaries with embedded skills without compilation |

See [release packaging](releases.md) for the installation sequence, [state storage](state.md) for persistence, and [API proxy](api-proxy.md) for HTTP boundaries.

## Tool batches, early starts, and hooks

Tool calls from one assistant response are finalized in the order the model emitted them. Calls may execute concurrently only when every call in a contiguous group is read-only and explicitly opts in with `parallel_safe`; mutations and tools without the opt-in are ordering barriers. Preflight, authorization, approvals, journal intents, start events, tool results, finish events, and timing remain ordered even when execution completes out of order.

A read-only tool may also opt in to `early_start`. Providers that expose a complete tool call before the stream ends can then start that call while the assistant response is still streaming. Adoption repeats authorization and guard checks and requires the exact call ID, name, and arguments from the final response; otherwise the speculative run is aborted. Early starts write no intent or result record until adoption. Currently only the bounded `search` tool opts in; `read` remains a post-reply call because it records an edit receipt.

Host tool hooks can observe or fail a call before execution and observe the finalized result afterward. Hooks cannot grant authorization, alter tool arguments, or replace results. A failing `before_tool_call` fails closed before an intent is written.

Provider-exposed reasoning is separate from visible answer text. The model stream may emit `ReasoningDelta`; the engine forwards it as a display event and appends one bounded `reasoning` journal record per request. On DeepSeek-style Chat Completions routes, the assistant message retains the exposed reasoning in provider data and the next request replays it as `reasoning_content` to the same provider route, preserving plan continuity. Replay never crosses a provider fallback and never enters durable summaries or visible history. Providers that keep reasoning private, or return only encrypted reasoning, produce no readable trace. `--no-reasoning-trace` disables display, journaling, and replay.
