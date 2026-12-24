# Default model routes

Open `/settings` → Model → **Default Models**. Each row selects one combined
`provider/model - thinking` route: **Primary**, **Secondary**, **Tertiary**,
**Quaternary**, **Quinary**, **Senary**, and **Septenary**. Enter opens the model picker, then the selected model's supported
thinking levels. Choose `default` to use the provider default. Press `a` to save
and apply the settings. Restore (`r`) clears the selected slot.

The saved `config.yml` uses this shape:

```yaml
default_models:
  primary:
    provider: codex
    model: gpt-6.1-sol
    thinking: high
  secondary:
    provider: claude
    model: claude-opus-4-6
    thinking: max
  tertiary:
    provider: opencode-go
    model: glm-5.1
    thinking: null
  quaternary:
    provider: openai
    model: gpt-4.1
    thinking: null
```

Slots are optional. Null clears a slot; an explicitly empty `default_models`
object selects no model. Each route has its own thinking level, which is validated against that
model before saving. Stale saved levels that the model no longer supports are
resolved to the highest supported level when configuration loads; a route whose
model has no reasoning plan clears its thinking level instead of blocking
startup.
Adding an API route explicitly permits API billing when Spore reaches that slot.
Credentials remain separate and must be connected through `/login`.

## Session selection and quota order

An explicit `/model` selection pins the complete `provider/model` pair for that
session. Another provider that offers the same model is a separate selection.
Quota exhaustion, missing credentials, or provider errors do not clear the pin
or select another route. Select another pair explicitly to switch, or clear
Pinned Model in `/settings` to restore automatic default routing. Resume restores
the pinned pair. A new session does not inherit it.

The automatic route order below applies only when the session is not pinned.
Account rotation within the selected provider does not change the pinned pair.

1. A fresh launch and `/new` use the configured default routes in order.
   `/new` does not inherit a manual pin. If no routes are configured, no model
   is selected. Resuming restores the recorded model and thinking level,
   including a manual `/model` pin. An unpinned session whose recorded route no
   default slot names any more moves to the first default route that can serve,
   and the move is written to the journal. This covers a slot edited since the
   session last ran. Clearing Pinned Model in `/settings` writes
   a session record without the pin, so the resumed session keeps its route and
   does not restore the pin. Spore skips
   routes with no usable credentials or known account cooldowns. Startup uses
   saved health metadata, not a billed probe; unknown quota exhaustion is learned
   when a real request is made.
2. A pre-stream typed quota rejection marks the current account and tries every
   other usable account for that provider and credential type. Explicit default
   routes always rotate accounts, even if the legacy `provider_rotation` setting
   is false. An environment API key is tried first; if it rejects for quota,
   configured defaults can continue with stored accounts for that same provider.
3. Only after those accounts are exhausted does Spore try Secondary, then
   Tertiary, Quaternary, Quinary, Senary, and Septenary, with each route's thinking level. Later slots for an
   already exhausted provider are skipped. Missing credentials and known
   cooldowns are also skipped.
4. Every route move is announced instead of happening quietly: Spore stops the
   attempt that hit the quota, reports `primary → secondary`, `secondary →
   tertiary`, and so on, and sends the question again on the new route. When the
   switch happens mid-work the same question is re-sent with the work already
   done, so a tool that already ran is never executed twice.
5. The successful route stays active for the current turn. The next turn asks
   the slots above it in order: Primary, then Secondary, and so on. The first one
   with quota takes the session back (`tertiary → secondary` while Primary is
   still exhausted), so it does not stay on a fallback forever. If
   every route is exhausted, the quota error remains visible. Attempts are bounded
   by the seven routes and the existing eight-account limit per provider.

A context-limit rejection, cancellation, validation error, or tool failure never
causes a same-turn route retry. A retry is safe only before any model output or
tool effect is committed. Spore never replays a partial stream. Route changes
preserve the conversation and reset an explicit endpoint when the provider changes.
The footer and model metadata follow the active route. A quota fallback skips a
route whose context or output limit cannot hold the prepared request, so the
active model window is not reduced to the smallest route in the chain.

Explicit `--provider` or `--model` launch flags override the session route without
changing the saved defaults. `/model` changes only the current session and does
not write global settings or change other sessions. With
explicit defaults configured, Shift+Tab and `/thinking` save changes to the active
slot's thinking level. Ctrl+F in the model picker updates Secondary (preserving
its thinking when the selected pair is unchanged); Ctrl+Shift+F clears Secondary.

## Compatibility and visibility

Without `default_models`, the legacy `provider`, `model`, `reasoning_effort`,
`fallback`, and `provider_rotation` settings retain their existing behavior.
Settings displays that legacy pair as Primary and `fallback` as Secondary. The
first default-route edit saves all seven displayed slots, preserving untouched
routes. Legacy files do not need a manual migration.

The session snapshot includes `default_models`, the active `reasoning_effort`,
and `route_role`: `primary`, `secondary`, `tertiary`, `quaternary`, `quinary`,
`senary`, or `septenary` for explicit
slots, and the legacy `fallback`, `custom`, or `none` values where applicable.
`fallback` remains a compatibility view of Secondary. The footer shows the active
slot and colored thinking level. A route move is announced by name and keeps the
footer on the model that is answering. Notices never include credentials or
response bodies. `/btw` and `/request` promote successful quota switches;
compaction does not permanently change the conversation route.
