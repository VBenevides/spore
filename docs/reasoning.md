# Explicit reasoning effort

`--thinking-level none|minimal|low|medium|high|xhigh|max` sets an explicit
reasoning effort. The flag parses exactly those seven lowercase names; an
invalid value fails before startup with
`thinking level must be none, minimal, low, medium, high, xhigh, or max`.
A missing flag leaves the preference unset. `none` is explicit off, not the
same as an absent preference. The preference persists through configuration
and provider reconstruction and is reported in the session snapshot.

Reasoning support is capability-driven, not a hardcoded model allowlist. The
HTTP provider stores a `ReasoningPlan` built from bundled Pi catalog metadata
or live OpenCode and OpenCode Go discovery. Known OpenCode Go DeepSeek models
have a reviewed fallback when the discovery cache has no entry. A model with no
reasoning capability has no plan.

The plan's supported levels are authoritative for explicit user commands.
`--thinking-level` and `/thinking` accept exactly those levels: an unsupported
level fails before the provider call with an error that lists the supported
set, for example:

```text
invalid model request: reasoning effort xhigh is unsupported for this model; supported: none, low, high, max
```

## Stored preference resolution

Preferences that are not an explicit live command do not block startup: saved
`config.yml` default routes, launch defaults, restored session records, model
switches, fallback routes, and settings saves. When a stored effort is
unsupported for its model, Spore uses the highest level the model supports. A
model with no reasoning plan clears the stored effort to unset. Explicit
`--thinking-level` and `/thinking` remain strict and still reject an
unsupported level.

The adapter chooses the wire fields from metadata:

| Style | Request fields |
|---|---|
| Responses, Codex | `reasoning: {"effort": "<mapped>"}` |
| OpenAI Chat, OpenCode Chat | top-level `reasoning_effort: "<mapped>"` |
| DeepSeek | `thinking: {"type": "enabled"}` plus `reasoning_effort` when supported; off uses `{"type": "disabled"}` |
| Anthropic adaptive | `thinking: {"type": "adaptive", "display": "summarized"}` plus `output_config: {"effort": "<mapped>"}` |
| Anthropic budget | `thinking: {"type": "enabled", "budget_tokens": N, "display": "summarized"}` with `max_tokens` adjusted |

## OpenCode Go DeepSeek

OpenCode Go `deepseek-v4.1-flash` discovery metadata advertises `low`, `high`,
and `max`, but the published list is a UI hint rather than an exhaustive wire
contract. An authenticated smoke confirmed the endpoint accepts
`reasoning_effort: medium` and returns reasoning tokens. Spore therefore uses a
reviewed override of `low, medium, high, max` for this model. The override is
explicit and tested; an unadvertised level is never accepted merely because
some other model supports it.

`deepseek-v4-pro` advertises `high` and `max`. Its supported list remains
`high, max`; `medium` is not enabled without evidence. For these models `none`
is not in the advertised set and is rejected rather than synthesized:

```text
invalid model request: reasoning effort minimal is unsupported for this model; supported: low, medium, high, max
```

## Off and absent

Metadata decides how off is represented. If the catalog maps off to a value,
that value is used where the wire style carries an effort. When off is absent,
Responses and Chat styles send the OpenAI-compatible default `none`. An
`off: null` entry omits the field instead of synthesizing one. DeepSeek and
Anthropic encode off as `thinking: {"type": "disabled"}` unless metadata marks
off as null. A model whose supported list does not include `none` rejects an
explicit `none`; this includes OpenCode Go DeepSeek models whose advertised
effort list omits it.
Non-reasoning models and scripted providers reject every explicit effort,
including `none`.

## Authenticated probe

`scripts/probe-reasoning.sh [LEVEL] [MODEL] [PROVIDER]` sends one real plain-mode
request with the level passed verbatim. It requires an authenticated account and
may incur usage. The default probe is:

```bash
scripts/probe-reasoning.sh medium deepseek-v4.1-flash opencode-go
```

The default `medium` probe now succeeds for `deepseek-v4.1-flash` through the
reviewed override. For a model without a reviewed override, an unsupported
level must reject before the request is sent instead of being retried with
another level. Probe an advertised level separately when needed, for example
`scripts/probe-reasoning.sh low deepseek-v4.1-flash opencode-go`.

## Test scope

Unit and integration tests are offline. They assert exact request bodies for
each style, supported-level rejection messages, discovery and reviewed
overrides, and configuration validation. An authenticated smoke confirmed
`low`, `high`, and `max` through Spore and `medium` through the OpenCode Go
gateway. The smoke verifies request acceptance, not private server-side
reasoning quality.

Reference: [OpenAI reasoning guide](https://platform.openai.com/docs/guides/reasoning).

## Reasoning traces

Provider-exposed reasoning or thinking text is streamed as a `reasoning_delta` event and may be shown as a `THINKING` block in the TUI. The engine also appends one bounded `reasoning` journal record per request when trace storage is enabled. On DeepSeek-style Chat Completions routes, the assistant message retains that reasoning in provider data and the next request replays it as `reasoning_content` to the same provider route, preserving plan continuity. Replay never crosses a provider fallback, never enters durable summaries or visible history, and only includes reasoning the provider actually exposed. Use `--no-reasoning-trace` to disable display, journal storage, and replay without changing the requested reasoning level. Providers that return only encrypted reasoning or summaries expose only that data; hidden reasoning cannot be recovered.
