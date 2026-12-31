# API proxy

Spore exposes one fixed provider/model route through a loopback-only HTTP
listener shared by instances using the same state directory. Clients that speak the OpenAI or Anthropic wire formats can call that
listener without holding provider credentials. The listener is not an agent
interface: it has no tools, shell, transcript, or journal access.

## Status panel

`/api-proxy status` opens the status panel. It reads the server's latest report;
it does not start or stop anything. All instances with the same `state_dir`
report the same running listener, even when their sessions and saved ports differ.
Separate state directories remain isolated. The instance that enables the proxy
owns its lifetime. Closing that instance stops it. Closing an observer does not.

| Field | Meaning |
|---|---|
| Listener | `running` or `stopped`, with `http://127.0.0.1:<port>` |
| Route | The fixed `provider/model` resolved before the listener starts |
| Compatibility | `auto`, `openai`, `anthropic`, or `both` |
| Reasoning | `default`, `none`, `minimal`, `low`, `medium`, `high`, `xhigh`, or `max` |
| Body limit | Maximum request body size, for example `16 MiB` |
| Key file | Path to the proxy key created on first enable |
| Active configuration | Values the running listener uses, or `none (listener stopped)` |
| Saved configuration | Values the next enable will use |

Set the proxy level before enable with `/api-proxy set reasoning-level=high`,
or select **Reasoning level** in `/api-proxy configure`. The level stays fixed
until disable and enable. Unsupported levels fail before the listener starts.
`default` preserves existing behavior: a current route inherits session reasoning
at enable, while an explicit route uses the provider default. Request-level
`reasoning_effort` does not override this setting.

When the active and saved configurations differ, the panel warns that the saved
changes apply only after `/api-proxy disable` followed by `/api-proxy enable`.

The panel also lists the endpoints the listener serves. `GET /v1/models` is
always available. OpenAI compatibility adds `POST /v1/chat/completions` and
`POST /v1/responses`; Anthropic compatibility adds `POST /v1/messages` and
`POST /v1/messages/count_tokens`; `both` serves all of them. With `auto`, the
route decides the family:

- `provider_model=anthropic/...` or `provider_model=claude/...` serves the
  Anthropic endpoints.
- Other explicit provider routes serve the OpenAI endpoints.
- `provider_model=current` resolves the current provider/model once at enable.
  The running route and endpoint family do not follow later session changes.
  Enabling fails if no model is selected.

Press `L` or click `L Logs` to open the last 30 calls. `/api-proxy log` opens
the same view from any instance. Press `S` to return to status. `Esc` closes.
The second footer row shows copy shortcuts and Up/Down scrolling.

The log table shows receipt time (UTC), response duration in milliseconds,
method and endpoint, fixed provider/model, and HTTP status. A sanitized error
continues on an indented line below its call. Each row fits the panel width.
Rows appear newest first by receipt order. Active calls show `-` until they
complete. Streaming duration includes the response body. An SSE failure can
have HTTP status `200` with an error entry. Interrupted responses are marked
separately. Unknown paths are redacted. A failed provider call returns and logs
the provider's error text. Logs otherwise exclude prompts, response text,
headers, and credentials. The bounded report lives under
`<state>/auth/api-proxy/` and resets on enable. An open panel refreshes every
two seconds and keeps the scroll position. A pending refresh never queues a
second request, and a reply that arrives after `Esc` does not reopen the panel.
Press `L` or `S` to switch views immediately.

## Request fields

The proxy accepts the text and client-tool subset. A rejected field returns
`400` and names it, for example `Unsupported request field: logprobs`.

Sampling and provider preference fields are accepted and not forwarded:
`temperature`, `top_p`, `seed`, `stop`, `user`, `parallel_tool_calls`,
`service_tier`, `reasoning_effort`, prompt-cache keys, and metadata. The fixed
route and Spore's provider settings decide those values. Fields that change the
response shape stay rejected, including `logprobs`, image content, and
non-function tools.

### Structured output

`response_format` accepts `{"type":"json_object"}` and
`{"type":"json_schema","json_schema":{"name":...,"schema":...}}` on
`POST /v1/chat/completions`. The schema is bounded to 16 KiB.

The route has no schema field, so the proxy does not forward it. The proxy adds
one instruction to the system prompt and requires a JSON reply. A non-streaming
reply that does not parse as JSON returns `502` with a named error. A streamed
reply is not validated because the status is already sent. The schema is
requested, not enforced by the provider. Invalid shapes return `400` and name
`response_format`.

The panel supports mouse drag selection in the terminal. `Ctrl+C` or `Ctrl+Y`
copies the selected text, and `c` copies the two test commands shown in the
Test section, including the current key path and listener address.

## Configuration

Open the API Proxy tab in the settings window:

```text
/api-proxy configure
```

`configure` opens the window without contacting the listener. The same fields
can be set from the composer:

```text
/api-proxy set port=9001 provider-model=current compatibility=auto max-body-bytes=16777216
```

`provider-model` is either `current` or a `provider/model` route such as
`openai/gpt-4.1`. `compatibility` is one of `auto`, `openai`, `anthropic`, or
`both`. The body limit accepts `1 KiB` through `64 MiB` in bytes.

Start and stop the listener with:

```text
/api-proxy enable
/api-proxy disable
```

The listener must be disabled before configuration edits. The server rejects a
`set` while it is running with `Disable the API proxy before edits`. Disabling
first makes the active/saved difference explicit in the status panel and avoids
changing the meaning of a listener that is already accepting requests.

`enable` validates the saved route and body limit, checks that the provider
route is available, creates the proxy key if needed, and binds the loopback
port. A port that is already in use is reported instead of being retried on a
different port. An owner lock prevents a second listener even on another port.
Enabling from an observer returns the existing listener. Disabling from any
instance stops that listener. Stopping clears its active configuration.
Private control files reject symlinks and public permissions.

## Testing with curl

The status panel shows the key path for the current state directory. The
default is `~/.spore/auth/api-proxy.key`, or more generally
`<state>/auth/api-proxy.key`. Read it into the shell without printing it:

```sh
KEY=$(cat ~/.spore/auth/api-proxy.key)
```

The key file is owner-only and separate from every provider credential. Never
use a provider API key as the proxy key, and do not paste the key into a
conversation.

### Health check

The primary check is `GET /v1/models`:

```sh
curl -sS -H "Authorization: Bearer $KEY" \
  http://127.0.0.1:9001/v1/models
```

This checks the listener, the proxy key, and route resolution without making a
provider completion. It returns the resolved provider model id. If the route
cannot be resolved, the listener returns `503` instead of calling a provider.
Change `9001` if `port` was configured differently.

### OpenAI-compatible completion

When the listener serves the OpenAI family, a minimal chat completion is:

```sh
curl -sS http://127.0.0.1:9001/v1/chat/completions \
  -H "Authorization: Bearer $KEY" \
  -H "Content-Type: application/json" \
  -d '{"model":"spore","messages":[{"role":"user","content":"Say hello"}]}'
```

`POST /v1/responses` accepts the Responses API shape. The placeholder
`"model":"spore"` is a client label; the configured route chooses the actual
provider and model. Providers usually ignore the client model name.

### Anthropic-compatible messages

When the listener serves the Anthropic family, use the Anthropic headers and
body shape. `max_tokens` is required for a real messages request:

```sh
curl -sS http://127.0.0.1:9001/v1/messages \
  -H "x-api-key: $KEY" \
  -H "anthropic-version: 2023-06-01" \
  -H "Content-Type: application/json" \
  -d '{"model":"spore","max_tokens":64,"messages":[{"role":"user","content":"Say hello"}]}'
```

`Authorization: Bearer $KEY` is accepted instead of `x-api-key`. If both are
sent, they must contain the same proxy key. `POST /v1/messages/count_tokens`
returns a local estimate and does not call the provider.

## Security notes

- The listener binds `127.0.0.1` only and is not a remote-access service.
- Every request requires the proxy key. Browser requests carrying `Origin` or
  `Sec-Fetch-Site` are rejected.
- The proxy key authenticates clients to the listener; it does not replace or
  expose provider credentials. Provider credentials stay in the server's auth
  store.
- Requests are JSON-only, query parameters are not supported, and request
  bodies are bounded by `max-body-bytes`.
- The status panel prints the key file path and the `cat` command, never the key
  value.
