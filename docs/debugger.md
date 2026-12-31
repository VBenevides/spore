# Debugger integration

The `debugger` tool runs one bounded Debug Adapter Protocol session. The adapter is a reviewed project command, and the exchange runs inside the selected execution sandbox.

## Enable

Add `debugger` to the host tool list. The tool is refused in PLAN mode because an adapter can start a target process. Use EXEC mode and a reviewed command file.

```json
{
  "debug": {
    "demo": {
      "program": "/usr/bin/demo-adapter",
      "arguments": ["--stdio"]
    }
  }
}
```

The command file is `.spore/commands.json` by default. The file must be approved for trust, like the `lsp`, `mcp`, `checks`, and `extensions` families. The approval covers the exact file bytes.

## Call

```json
{
  "configuration": ".spore/commands.json",
  "adapter": "demo",
  "timeout_ms": 10000,
  "requests": [
    {"command": "initialize", "arguments": {}},
    {"command": "setBreakpoints", "arguments": {"source": {"path": "main.py"}, "breakpoints": [{"line": 3}]}},
    {"command": "configurationDone"},
    {"command": "threads"},
    {"command": "stackTrace", "arguments": {"threadId": 1}}
  ]
}
```

The call returns one JSON object with `responses` and `events`.

## Allowed commands

`initialize`, `launch`, `attach`, `setBreakpoints`, `setExceptionBreakpoints`, `configurationDone`, `threads`, `stackTrace`, `scopes`, `variables`, `continue`, `next`, `stepIn`, `stepOut`, `disconnect`, `evaluate`.

Any other command is refused before the adapter starts. `evaluate` and `attach` are code execution and target access. Both stay behind EXEC permission and the per-call approval gate when that gate is enabled.

## Bounds

- 1 to 24 requests per call.
- 1 to 60 seconds for the whole exchange. The default is 10 seconds.
- 1 MiB per frame.
- 128 collected events. Later events are dropped.
- Adapter arguments: at most 32, each at most 1024 characters.
- Adapter path: absolute, at most 1024 characters, no shell metacharacter, no parent component.

A malformed header, a duplicate length header, an invalid length, a truncated body, invalid JSON, or an unsupported message type ends the exchange with an error. The adapter process is killed and reaped on every exit path, including cancellation and the deadline.

## Isolation

The exchange is one `Operation::Debug` execution, so the adapter runs where every other operation runs. In the Bubblewrap and container backends it sees the sandbox mounts, the filtered environment, and no network. It never receives credentials from the host environment.

## Limits

- A session cannot continue across calls. Each call starts a fresh adapter, so interactive stepping is not available. Send the whole scripted sequence in one call.
- Breakpoint state does not survive between calls.
- The console has no debugger panel.
- Only the fixture adapter is verified. A real adapter is unverified.
- The adapter's own file access is limited by the sandbox, not by this module. Use a sandboxed backend for untrusted targets.

## Verification

- `internal/sandbox/adapters_test.go` covers a scripted session with responses and events, a malformed frame, an unsupported message type, an unsuccessful response, cancellation, and every input bound. It uses `tests/fixtures/dap_adapter.py`.
- `internal/harness/adapter_tools_test.go` covers PLAN refusal, EXEC authorization, the reviewed-command requirement, an unapproved adapter, an unfiltered command, an approved scripted session with `evaluate`, and cancellation.
