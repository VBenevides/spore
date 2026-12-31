# Model roles, prewalk, and advisor configuration

Model roles are explicit provider/model routes for bounded jobs such as delegation, planning, vision, commits, and an optional advisor. This page documents configuration and resolution. Turn-time provider switching, prewalk execution, and advisor calls are implemented by the runtime layer.

## Roles

| Role | Used for | Resolution |
| --- | --- | --- |
| `general` | The choice that the other roles follow | Own route or source, then the current model |
| `default` | Main conversation | Explicit `model` with a selected provider first, then a configured `default` role, then the selected provider's default model. A fresh configuration has no default route. |
| `smol` | Small/cheap work, commit and title helpers, task fallback | Own route, then default |
| `slow` | Deliberately deliberate/large work | Own route, then default |
| `plan` | Plan-mode work | Own route, then default |
| `commit` | Commit messages and similar summaries | Own route, then `smol`, then default |
| `vision` | Turns carrying images | Own route, then default |
| `task` | Delegated child agents | Own route, then `smol`, then default |
| `advisor` | Passive reviewer notes | Own route, then default |

A role route is a provider/model pair. The compact string form and the object form are equivalent:

```json
{
  "provider": "openai",
  "model": "gpt-4.1-mini",
  "roles": {
    "smol": "openai/gpt-4.1-mini",
    "plan": {"provider": "anthropic", "model": "claude-sonnet-4-6"},
    "task": "opencode/kimi-k3",
    "vision": "openai/gpt-4.1"
  }
}
```

Accepted providers are `openai`, `anthropic`, `codex`, `claude`, `opencode`, and `opencode-go`. Model identities are limited to 256 non-control, non-whitespace characters. The provider may still reject a well-formed identity at request time.

At most nine roles may be configured. A role without a route can name a source in `role_sources`: `current`, a default model slot such as `primary`, or `general`. A role with neither entry follows `general`, and `general` follows the current model. The runtime does not use these choices yet. Unknown role names, malformed routes, and invalid model identities fail validation with fixed errors. The configuration is read-only at runtime; use an explicit launch or a trusted configuration file.

## Precedence

1. An explicit `--model` together with `--provider` selects the default route. It wins over a configured `default` role.
2. A configured `default` role supplies the default route when no explicit provider/model pair is set.
3. A selected provider's built-in default model supplies the route when no explicit model is present.
4. With no selected provider, there is no default route. `/login` connects a provider and `/model` selects one.
4. Named roles always use their own explicit route when present; otherwise they follow the fallback chain above.
5. Profiles change permissions, tools, delegation, and network only. They do not select or rewrite model roles.

`--role ROLE=PROVIDER/MODEL` may be repeated. A later occurrence replaces the earlier route for the same role. `--model` still determines the default route.

## Credentials and billing

Each role route carries its provider. Provider construction resolves credentials from that provider's own environment variable or stored account pool. A role never reuses another route's credential or account. Switching from a subscription route to an API route, or the reverse, is visible in configuration and never an automatic fallback. Missing or rejected credentials fail closed.

A role falling back to the default route uses the default route's credentials. That fallback is the documented resolution rule, not a silent cross-billing fallback.

## Prewalk

`prewalk` selects whether the harness may switch to a smaller or cheaper role after a plan exists:

| Value | Configuration meaning |
| --- | --- |
| `off` | Disabled. This is the default. |
| `auto` | Runtime may switch at the first edit/write after a plan or todo list exists. |
| `on` | Runtime may switch immediately after a plan exists. |

`prewalk_into` names the target role. It defaults to `smol`. When `prewalk` is not `off`, the target must be explicitly configured or be `default`; otherwise validation fails with `prewalk_into requires a configured model role`.

CLI forms:

```text
spore-server --role smol=openai/gpt-4.1-mini --prewalk auto
spore-server --role smol=openai/gpt-4.1-mini --prewalk on --prewalk-into smol
spore-server --prewalk off
```

The runtime contract, when present, is bounded to one switch per turn, never switches on read-only work, and records the switch in the session. This page does not claim that turn routing is active yet.

## Advisor

`advisor` is an optional passive reviewer. It has no tool registry, approval gate, or permission authority. When enabled, its role must be explicitly configured or be `default`; otherwise validation fails with `advisor role requires a configured model role`.

```json
{
  "roles": {
    "advisor": "openai/gpt-4.1-mini"
  },
  "advisor": {
    "enabled": true,
    "role": "advisor"
  }
}
```

CLI forms:

```text
spore-server --role advisor=openai/gpt-4.1-mini --advisor
spore-server --advisor-role default
spore-server --no-advisor
```

The runtime contract, when present, is one bounded review call, bounded notes, no tool grants, no loop, and no effect on the main turn if review fails. This page does not claim that advisor execution is active yet.

## Example trusted configuration

```json
{
  "provider": "codex",
  "model": "gpt-6.1-sol",
  "roles": {
    "smol": "openai/gpt-4.1-mini",
    "plan": "claude/claude-opus-4-6",
    "task": "opencode/kimi-k3",
    "vision": "openai/gpt-4.1",
    "advisor": "anthropic/claude-haiku-4-5"
  },
  "prewalk": "auto",
  "prewalk_into": "smol",
  "advisor": {"enabled": true, "role": "advisor"}
}
```

In this example the main route is `codex/gpt-6.1-sol` because the example selects it explicitly. A role route with another provider never changes the main route or borrows the main route's credentials.

## Verification

`internal/harness/config_rules_test.go` covers parsing, fixed validation errors, fallback chains, config-file precedence, and the explicit default override. `cmd/spore-server/launch_test.go` covers help text, each CLI flag, fixed errors, and startup with valid role configuration. Inventory coverage is in `internal/harness/settings_inventory_test.go`.
