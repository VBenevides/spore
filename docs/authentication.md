# Authentication

Version 1 accepts nine provider routes. The catalog in
`internal/protocol/catalog.go` is the authoritative list.

The table lists the four original routes:

| Route | Credential | Default transport |
|---|---|---|
| `openai` | `OPENAI_API_KEY` or stored key | OpenAI chat completions |
| `anthropic` | `ANTHROPIC_API_KEY` or stored key | Anthropic messages |
| `codex` | ChatGPT subscription OAuth | Codex responses |
| `claude` | Direct Pi-compatible subscription OAuth | Claude-compatible messages |

The other five routes are `openai-compatible`, `commandcode`,
`commandcode-sub`, `opencode`, and `opencode-go`. An API-key route reads a
stored key or its provider environment variable. A subscription route uses
browser OAuth. The environment variables are `OPENAI_COMPATIBLE_API_KEY`,
`COMMAND_CODE_API_KEY`, `COMMAND_CODE_SUB_API_KEY`, `OPENCODE_API_KEY`, and
`OPENCODE_GO_API_KEY`.

API-key precedence is explicit host input, provider environment variable, then the selected stored key. Empty explicit values fail; they do not fall through to another credential. With explicit default model routes, an environment key's typed quota rejection can continue with stored accounts for that provider before advancing to the next route.

Subscription requests never implicitly switch to API-key billing. Configuring an API route as an ordered default explicitly permits automatic API billing when earlier routes exhaust quota. Credentials are stored separately. Refresh uses a provider-scoped file lock and preserves the previous durable tokens if the network request fails.

## Account pools

One provider route can hold up to eight accounts. Each account has a stable `account-` identity, the credential, and a bounded health record. The store is version 2. A version 1 file with one credential per provider is read as one account, and the next write upgrades the file. Migration keeps the derived identity stable.

List, select, or remove accounts with the server command:

```text
build/go/spore-server accounts codex
spore-server accounts codex --select account-0123456789abcdef
spore-server accounts codex --remove account-0123456789abcdef
```

Selection prefers accounts with quota left. When a healthy account reports 5% or less remaining in its rolling 5h window within the last 30 minutes, Spore uses another usable account of the same provider that has more quota or an unknown quota, and does so before the next request is sent. A reported minimum across windows is used when the provider never reported a 5h window. The stored selection does not change. When no better account exists, the selected account stays in use. A reported 0% marks the account as quota-blocked until its cooldown ends. The client also refreshes quota every minute for the status line. Without fresh data the quota is unknown and the selected account is used.

In `/settings` > Auth, the **Providers** tab lists each provider. Enter opens that provider's accounts, with `+ Add account`, Enter to switch, and `x` to remove. The **Usage** tab shows the quota of every account.

The list prints one JSON array with identities, labels, health state, remaining percentage, and the selected flag. It never prints a secret. Removal deletes the secret material for that account and clears the selection when that account was selected.

Login adds an account. A repeat login with an identical credential refreshes that account instead of adding a duplicate. The selected account serves requests. Without a selection, the first usable account serves requests.

## Automatic account rotation

The host `provider_rotation` setting accepts a boolean. It defaults to `true` and applies to new provider instances. On a typed quota rejection, Spore marks the current account and tries the next usable stored account for the same provider route and credential type, in the stored priority order that Alt+Up and Alt+Down in the account manager set. It never crosses provider routes or mixes subscription and API-key credentials.

The host `auto_continue_on_quota` setting accepts a boolean and defaults to `true`. When a turn fails on a typed quota rejection and account selection actually moved to another account, the host sends one follow-up prompt per move with the text `Continue the interrupted task` on the new account and emits a notice explaining why. The continuation appears in the transcript and session journal as a normal user message, and the prompt is the only text sent. Every later move in the same prompt continues the same way, so a chain from primary to secondary to tertiary keeps going. The chain stops when a failure leaves the account unchanged or when the next account already served an earlier turn of that chain, so a chain of N accounts sends at most N-1 continuations. Set `auto_continue_on_quota` to `false` to require a manual retry.

Rotation happens only after a typed quota rejection that arrives before any response stream. A typed quota rejection is HTTP 402 or 429, or any status with a bounded body carrying `insufficient_quota`, `quota_exceeded`, `usage_limit_reached`, or `billing_hard_limit`. A context-limit rejection is classified first and does not rotate.

Rotation stays inside one provider and one credential type. It never switches a subscription account to API billing, never uses a credential from another provider, and never replays a partial stream. The exhausted account is marked with a quota health state and a cooldown of 900 seconds. The next request prefers a usable account.

Refresh writes are bound to the credential identity that the task read. If another writer already replaced that credential, the newer credential stays. Account removal during a request stops that request with an error. It does not rotate to a different route.

A fresh state selects no provider and no model. A prompt then fails with `No model is selected. Connect a provider with /login, then select a model with /model.` `/login` connects a provider; `/model` selects the primary provider/model and the settings-store integration persists it to `config.yml`. The picker's Ctrl+F action saves the secondary route under the compatibility key `fallback`.

Use `/settings` → Authentication or `/login` in the TUI to select a provider. Both open the same window controls. Login is an explicit immediate action, not a configuration draft. Cancel discards unsaved configuration edits but does not undo completed login or model selection. Esc returns from login to settings; Esc again closes settings. API-key input and OAuth completion input stay hidden. Ctrl+O opens the OAuth URL in a browser. Ctrl+X copies that URL. Login stores credentials without changing the active model route. Use `/model` to select that route. The server also retains its standalone `login` command.

Codex login in the TUI starts a temporary listener on `127.0.0.1:1455`. Browser approval completes login automatically. The listener validates the host, callback path, and OAuth state. It closes after one completion, cancellation, or expiry. Browser success is sent only after credential storage succeeds.

Manual completion remains available. If port 1455 is busy, paste the complete Codex redirect URL from the browser address bar into the hidden input. For remote sessions, forward port 1455 or use manual paste. For Claude, paste the displayed `code#state`. Its registered hosted callback does not redirect to Spore. The standalone server login command also retains manual completion. Do not paste authorization codes into the agent conversation.

OAuth state is mandatory. The login code accepts only the matching state. Unlike the Pi reference, a bare authorization code is not accepted.

The Claude adapter follows the pinned Pi implementation. This is not a claim of Anthropic approval. Provider restrictions and endpoint changes can interrupt access. See https://code.claude.com/docs/en/legal-and-compliance.

Credentials live in `<state_dir>/auth/auth.json` (`~/.spore/auth/auth.json` by default) inside an owner-only `auth/` directory. The credential file must be owner-only (`0600`). A legacy `<state_dir>/auth.json` is read once and copied to the new location without modifying or deleting the legacy file; if both exist, the new file wins. Store credentials outside all writable workspaces and additional read-only roots. Do not expose them to shell commands. Unsandboxed host commands can still read files allowed by the host user.

## Provider recovery

The agent makes up to three attempts for a failed model response: the initial attempt and two retries, with 100 and 200 millisecond backoffs. This includes provider errors in response payloads, malformed streams, and transport failures. Deterministic rejections do not use this retry policy: HTTP 400, 401, 402, 403, 404, 429, schema/model errors, quota exhaustion, and content-policy blocks. HTTP 529 is an overload error and is retryable, not a quota rejection. Cancellation and invalid local requests stop immediately; context-limit recovery remains separate. Retries can repeat billable requests.

Ordinary retries repeat the failed model request, not the whole agent turn. Text and reasoning from that failed attempt are removed from the live display. Earlier output and completed tool calls remain intact. Cancellation interrupts the retry wait.

Streaming calls have a 30-minute total deadline. Waiting for response headers or the next body chunk has a separate two-minute idle limit. Each received chunk starts a new idle wait, including keepalive chunks. An idle timeout closes the response and uses the same `provider_retries` budget to continue the interaction. The next request includes the partial text and a temporary instruction to continue without repeating completed actions. Partial text stays visible and is included once in the final answer; incomplete tool calls are discarded. A notice shows the recovery count. The continuation is budget-checked before sending. No extra retry budget or automatic replay of the original user prompt is created.

The host `provider_retries` setting accepts 0–2 additional attempts and defaults to 2 (three attempts total). Zero disables automatic response retries. Settings show this launch-time value without changing it live. The host assigns this single budget to the agent instead of also enabling HTTP transport retries. Standalone users of the HTTP adapter can still opt into its bounded pre-stream retry policy.

Backoff is 100 then 200 milliseconds without provider guidance. An integer `Retry-After` of at most two seconds is honored. Longer values, HTTP-date values, and invalid guidance stop automatic recovery instead of triggering an early retry. Each attempt has its own total request deadline and idle limit. Cancellation interrupts backoff and transport waits.

Requests retain the same endpoint, model, account, and credential route. Recovery never switches a subscription request to API-key billing. Exhausted retries preserve the final failure as their cause. Error displays show the provider's own response text on one line, cut to 4 KiB. The key or token that the request sent is masked, and terminal control characters are removed. The same text is saved in the session journal (the diagnostic field keeps the first 240 characters).

## OpenAI-compatible endpoints

You can configure several endpoints. Each endpoint has a name, a URL, and its
own accounts. Its route is `oapi_{name}`, so the footer and the model selector
show `oapi_{name}/model`.

To add an endpoint, choose **+ OpenAI-compatible endpoint** in Auth & Models →
Providers, or run `/login openai-compatible`. One form holds the name, the URL,
and an optional API key. Tab or the arrow keys move between fields. Enter goes to
the next field, and saves on the API key field. An error keeps the form open with
your values. A name has 1 to 32 lowercase letters, digits, `-`, or `_`.
`/login oapi_{name}` opens the form with the current URL, to change it or add a
key. Removing the last account of an endpoint removes the endpoint.

The configuration file stores the URLs:

```yaml
endpoints:
  local: http://127.0.0.1:8081
  openrouter: https://openrouter.ai/api/v1
```

The older `endpoint` key and the `openai-compatible` route name mean
`oapi_local`. `OPENAI_COMPATIBLE_API_KEY` applies to `oapi_local` only, so Spore
never sends it to another endpoint.
