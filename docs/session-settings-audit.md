# Session settings audit

This historical audit references original sources under `crates/`, which are not part of the current tree.
It has not been rechecked against the current harness server.

Keep credentials, provider definitions, and saved defaults global. The server owns session overrides. A session switch must not write an override into global settings.

| Setting or command | Owner and current storage | Session scope and switch cost | Protocol change |
|---|---|---|---|
| PLAN/EXEC (`SetMode`) | Server command and harness `Config.mode` | Store an override in the session journal. Apply a reduction to the active guard at once. Defer an increase until the next turn. | No new command if the existing command targets the active session. |
| Approval policy (`SetApprovalPolicy`) | Server command and harness `Config.permission_mode` | Store an override in the session journal. Restore the effective policy on switch. Preserve host restrictions. | No new command if the existing command targets the active session. |
| Sandbox (`ApplySettings`) | Harness `Config.backend` and execution environment | Store the requested backend in the journal. Rebuild the execution environment before it accepts work. Do not reuse workers from a previous environment. | Add a scope distinction if the same settings action edits both global defaults and session overrides. |
| Route and pin (`SelectModel`, `ApplySettings`) | Harness `session_config` and `model` journal records | The journal already restores route and pin state. `switch_session` prepares the provider and context before replacing the session. | None for existing records. |
| Reasoning (`SetThinking`) | Harness `session_config` and `model` and `thinking` journal records | Restore the preference with its route. Resolve support against the destination model. | None for existing records. |
| Fallback (`SetFallback`) | Server command and harness `Config.fallback` | Store a route override in the journal. Rebuild the fallback chain for the next turn. | No new command if the existing command targets the active session. |
| Delegation (`SetDelegation`) | Server command and harness runtime settings | Store an override in the journal. Stop or rebind session workers on switch. Keep host and parent limits. | No new command if the existing command targets the active session. |
| Goals (`GoalSet`, `GoalClear`, `GoalPause`, `GoalResume`, `GoalStatus`) | Server goal command handlers and session state directory | Keep goals session-scoped. Do not resume work for the previous session. | None. |
| Working directory (`NewSession`, `Resume`) | Harness `Config.workspace` and the first session record | Already bound to a workspace. `switch_session` rejects a different workspace. A cross-workspace switch would need a new execution environment and workspace context. | Needed if clients can request a workspace change. |
| Shell environment (`ApplySettings`) | Harness `Config.shell_environment` and `Config.shell_home` | Keep global by default. A later override must rebuild the environment without storing secrets in the journal. | Add explicit scope if exposed. |
| Tool visibility (`ApplySettings`) | Harness `Config.tools` and the tool registry | A later override can narrow visible tools. Rebuild the advertised schemas. Visibility does not grant authorization. | Add explicit scope if exposed. |
| UI preferences (`ApplySettings`) | Client display state and saved interface settings | Keep global by default. Store any later per-session display state on the client. | None unless the server shares these preferences. |
| Accounts, provider endpoints, and saved defaults | Credential store and global harness settings | Keep global. A session may select an existing route but must not change the credential store on switch. | None. |

Source entry points: `crates/spore-server/src/lib.rs` handles commands and saved settings. `crates/spore-harness/src/config.rs` defines the defaults. `crates/spore-harness/src/application/interaction.rs` reads model and reasoning journal records. `crates/spore-harness/src/application.rs` prepares and switches sessions. `crates/spore-protocol/src/settings.rs` defines the settings keys.
