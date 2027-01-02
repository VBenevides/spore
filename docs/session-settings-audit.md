# Session settings

The server applies settings and owns session state. Clients display confirmed values from the server.
A setting does not grant tool permission or remove host restrictions.

## Saved settings and active sessions

| Change | Behavior |
| --- | --- |
| Save `job_budget_ms` | The running session uses the saved budget. |
| Save `compact_keep_recent_tokens` or `compact_summary_tokens` | The running context manager uses the saved values. |
| Clear `pinned_model` with `null` | The application selects a default route. |
| Save an invalid `agent_backend` | The update fails without advancing the saved revision. |
| Select an approval policy | The selected policy replaces the legacy permission preset. |
| Select PLAN mode, then start a new session | The chosen mode remains in effect. |
| Switch models | The current session and its complete history remain unchanged. |
| Reopen a session | The application restores its identity and complete history. |

These behaviors have regression tests in
[`live_settings_test.go`](../internal/harness/live_settings_test.go) and
[`application_state_port_test.go`](../internal/harness/application_state_port_test.go).
Failed-write behavior is covered by
[`settings_durability_test.go`](../internal/harness/settings_durability_test.go).

See [configuration](../README.md#configuration), [session state](state.md), and [the protocol](protocol.md) for storage and command details.
