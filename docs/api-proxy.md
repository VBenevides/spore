# API proxy

Spore can expose the current session route through a small loopback-only HTTP
listener. Clients that speak the OpenAI or Anthropic wire formats can call that
listener without holding provider credentials. The listener is not an agent
interface: it has no tools, shell, transcript, or journal access.

## Status panel

`/api-proxy status` opens the status panel. It reads the server's latest report;
it does not start or stop anything.

| Field | Meaning |
|---|---|
| Listener | `running` or `stopped`, with `http://127.0.0.1:<port>` |
| Route | `current` or an explicit `provider/model`; `current` also shows the session provider when one is selected |
| Compatibility | `auto`, `openai`, `anthropic`, or `both` |
| Body limit | Maximum request body size, for example `16 MiB` |
| Key file | Path to the proxy key created on first enable |
| Active configuration | Values the running listener uses, or `none (listener stopped)` |
| Saved configuration | Values the next enable will use |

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
- `provider_model=current` follows the session provider. If no provider is
  selected yet, the panel shows both sets and notes that the session route
  decides per request.

Footer hints are `/api-proxy configure`, `/api-proxy enable`,
`/api-proxy disable`, and `Esc close`. The second footer row shows the copy
shortcuts and Up/Down scrolling.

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
different port. Stopping the listener clears its active configuration.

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
