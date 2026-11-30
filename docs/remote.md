# SSH stdio clients

Run the local TUI against an explicitly selected remote server:

```text
spore-tui --ssh user@host --remote-server /absolute/path/spore-server --workspace /remote/project --backend bubblewrap
```

`--plain` uses the same encrypted stdio transport. Local `--server` cannot be combined with remote mode. All forwarded server paths refer to the remote host. The remote server owns policy, execution, credentials, journals, jobs, and session state. The client receives the existing bounded JSON-RPC stream.

## Host trust and authentication

Provision and verify the SSH host key through a trusted channel before connecting. The transport uses `/usr/bin/ssh`, strict host-key checking, batch authentication, no PTY, no agent or X11 forwarding, no port forwarding, no local command, no connection multiplexing, and bounded connection/keepalive deadlines. Unknown or changed host keys fail. Authentication failure is visible. The TUI does not collect passwords or disable host-key verification.

SSH can use the user's local key configuration or agent for authentication, but the agent is not forwarded. The child environment contains only fixed PATH and LANG plus HOME and SSH_AUTH_SOCK when present. Model-provider environment credentials are not inherited. User SSH configuration remains trusted local configuration, including any explicitly configured jump host or proxy command.

Remote executables require an absolute bounded path. Each forwarded argument is independently POSIX-quoted into one remote `exec` command. No local shell is used. Host-option injection, control characters, oversized argument lists, and unsafe program paths are rejected.

## Disconnect and recovery

Disconnect closes the SSH channel. The remote stdio server uses its existing EOF cancellation and owned-work cleanup. A client does not reconnect or replay a prompt automatically. Reconnect explicitly with the remote session identity using `--resume`. Durable journal recovery still never replays uncertain tool effects; restoring history closes an unanswered call with an error result instead.

The existing protocol-version handshake, frame limits, event ordering, terminal timing, question ownership, and session identities apply unchanged. There is no built-in TCP listener and no unauthenticated remote endpoint.

Offline tests verify required SSH security options, exact argument roundtrips with hostile shell text, invalid target rejection, and existing protocol/transport checks. No authenticated remote-host or live host-key-change test was available in this environment. Provisioned SSH access is required for that separate integration check.
