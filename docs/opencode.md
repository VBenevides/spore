# OpenCode model providers

Spore supports OpenCode Zen (`opencode`) and OpenCode Go (`opencode-go`) as separate
model providers. Both use OpenAI-compatible Chat Completions streaming. Zen uses
bearer API-key authentication. Go accepts `OPENCODE_GO_API_KEY` for compatibility
and also supports an OpenCode Console subscription device-code login through
`/login opencode-go`.

## Select a route

1. Set `OPENCODE_API_KEY` for Zen or `OPENCODE_GO_API_KEY` for Go in the server's
   environment. Do not put the key in a configuration file or command-line argument.
   Alternatively, use `/login opencode` for a Zen API key or `/login opencode-go`
   for the Go subscription device flow. A Go API key is also accepted by
   `/login opencode-go` only through the environment/CLI key path. Device login
   stores an OAuth account separately and selects it without replacing an existing
   Go API-key account. Environment keys still take precedence at request time.
2. Start the TUI with the chosen route and exact model ID:

   ```sh
   spore-tui --provider opencode-go --model kimi-k3
   ```

   For Zen, replace `opencode-go` with `opencode`. The default model for both routes
   is `kimi-k3`. Model availability depends on the account and can change.
3. For an existing session, use `/model opencode-go kimi-k3` or
   `/model opencode kimi-k3`. Custom model IDs use the existing add-model workflow.

The server CLI also accepts `spore-server key opencode-go` and
`spore-server key opencode`. Keys are read from standard input, not arguments.

## Authentication

`OPENCODE_GO_API_KEY` remains supported for API-key compatibility. `/login
opencode-go` in the TUI starts the device flow, displays the verification URL and
user code, and polls in a server background task. Pending and `slow_down` responses
are retried, while `expired_token` and `access_denied` end the login with a fixed
message. On success the OAuth credential is stored as a separate account, selected
for the route, and any existing Go API key is preserved. The model layer exposes
the device-code core for OpenCode Go only (`Kind::supports_device_login`); Zen and
the other providers return false and are refused by `DeviceFlow::for_kind`.

The core follows the OpenCode Console protocol:

1. `POST https://opencode.ai/console/auth/device/code` with
   `{"client_id":"opencode-cli","supports_org_scope":true}` returns `device_code`,
   `user_code`, `verification_uri`, `verification_uri_complete`, `expires_in`, and
   `interval`.
   Upstream sends relative verification paths such as `/console/device`; the core
   resolves them against the configured Console origin, prefers the complete URL,
   and otherwise appends the user code to `verification_uri` (also accepting the
   `verification_url` alias).
2. `POST https://opencode.ai/console/auth/device/token` polls with
   `{"grant_type":"urn:ietf:params:oauth:grant-type:device_code","device_code":...,"client_id":"opencode-cli"}`.
   `authorization_pending` is retried, `slow_down` adds five seconds to the interval,
   and `expired_token` or `access_denied` is terminal.
3. After a successful token response, the core requests
   `GET https://opencode.ai/console/api/user` and
   `GET https://opencode.ai/console/api/orgs` with
   `Authorization: Bearer <access>`. `user.id` becomes the stored `account_id`;
   `orgs` is parsed as a bounded list of `{id,name}`. If the token carries
   `org_id` (or `orgId`/`orgID`), that organization must appear in the list and is
   selected. Otherwise exactly one available organization is selected. A token
   without an organization that sees zero or multiple organizations fails with a
   clear error instead of silently choosing one.
4. The result is stored in the existing OAuth credential shape
   `{access, refresh, expires_at, account_id, org_id}`. The selected `org_id` is
   sent as `x-org-id` on OpenCode Go chat requests. Refresh posts the same endpoint
   with `{"grant_type":"refresh_token","refresh_token":...,"client_id":"opencode-cli"}`.
   A refresh that omits `org_id` preserves the stored organization; an explicit
   changed organization is verified against `/api/orgs` before it is persisted.
   Existing credentials created before organization scoping lack a verified
   `org_id`, so they must be refreshed (or the user must log in again) and may
   receive HTTP 403 from OpenCode Go until then; re-run `/login opencode-go`.

Device codes are bounded to fifteen minutes, poll intervals to 1–60 seconds, token
lifetimes to 30 days, and all OAuth responses to 64 KiB. Transport requests time out
and are cancellation-aware. `DeviceAuthorization`, `DevicePoll`, and errors never
print device codes, tokens, provider error text, or response bodies. The server URL
defaults to `https://opencode.ai/console`; a host may override it only through
`SPORE_OPENCODE_CONSOLE_URL` (or the compatibility alias `OPENCODE_CONSOLE_URL`).
The endpoint must use HTTPS, except for explicit loopback fixtures. Parsers and the
`DeviceHttp` seam are injectable; tests use fixtures only and make no live requests.
The TUI protocol and the standalone `spore-server login opencode-go` command both
use this core. Use `spore-server key opencode-go` when an API key is preferred.

## Discovery and transport

`spore-server models --provider opencode-go --refresh` requests the provider's
model list and uses the existing private bounded discovery cache. Omit `--refresh`
for the cached result. Use `opencode` to discover Zen models separately.
No OpenCode models are added to the generated bundled catalog. Explicit model
selection and provider discovery avoid stale account-specific availability claims.

| Route | Credential ID | Environment variable | Chat endpoint |
| --- | --- | --- | --- |
| Zen | `opencode` | `OPENCODE_API_KEY` | `https://opencode.ai/inference/openai/v1/chat/completions` |
| Go | `opencode-go` | `OPENCODE_GO_API_KEY` | `https://opencode.ai/inference/go/openai/v1/chat/completions` |

Model discovery uses `/inference/v1/models` for Zen and `/inference/go/v1/models`
for Go on the same host. Existing endpoint overrides support explicit loopback
fixtures and HTTPS proxies. Responses and Anthropic Messages overrides are refused
for these routes. This implementation uses only the Chat Completions gateway.

Text, tool calls, usage, cancellation, and bounded retry use the existing streaming
adapter. Other transports and provider-specific reasoning controls are not enabled.
Image payloads use the gateway's OpenAI format, but actual image support depends on
the selected model. Spore does not claim that every OpenCode model accepts images.

## Billing and credential isolation

Zen and Go keep separate credentials, discovery entries, and account-rotation pools.
A Go rejection never switches to Zen, OpenAI, or another paid route. Opt-in account
rotation stays inside the selected provider. Spore does not import OpenCode CLI
credentials, dashboard cookies, or pig-plugins quota data automatically.

The Go-specific environment variable follows pig-plugins' explicit Go key convention.
To reuse a Zen workspace key with Go, supply it explicitly as `OPENCODE_GO_API_KEY`
or through `spore-server key opencode-go`. `/login opencode-go` performs subscription
device login instead. There is no implicit cross-route credential lookup.

## Evidence and references

Offline fixtures cover bearer authentication, chat payloads, fragmented text and
tool-call streaming, usage, rejected and incomplete streams, provider identities,
endpoint refusal, key-store separation, configuration, TUI commands, model selection,
device-code start, pending and slow-down polling, authorization, terminal errors,
refresh, TUI challenge rendering and notification handling, preservation of an
existing Go API key, OAuth selection, redaction, and response bounds. No live account request was made, and
account-specific quotas are not verified.

- [OpenCode Go](https://opencode.ai/docs/go/)
- [OpenCode Zen](https://opencode.ai/docs/zen/)
- Local reference: `pig-plugins/internal/betterfooter/sources.go`,
  `OpenCodeGoAPIKey` (explicit Go environment key and provider-specific storage).
