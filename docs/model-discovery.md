# Runtime model discovery

Model discovery lists the identities that a provider route reports. A discovered identity is data. It is not authority to change a route or a billing mode.

## Supported routes

| Route | Model list | Endpoint |
| --- | --- | --- |
| `openai` | yes | `https://api.openai.com/v1/models` |
| `openai-compatible` | yes | the configured endpoint, with `models` appended |
| `anthropic` | yes | `https://api.anthropic.com/v1/models` |
| `opencode` | yes | `https://opencode.ai/inference/v1/models` |
| `opencode-go` | yes | `https://opencode.ai/inference/go/v1/models` |
| `codex` | no | subscription route |
| `claude` | no | subscription route |
| `commandcode` | no | no model-list request |
| `commandcode-sub` | no | subscription route |

A subscription route refuses the request. It does not fall back to an API route.

A configured `endpoint` changes the list endpoint. The code removes a trailing `completions`, `responses`, or `messages` segment and appends `models`. The same transport rule applies. The endpoint must use HTTPS, or HTTP on an explicit loopback host. Credentials and query parameters are refused.

## Command

```text
spore-server models openai
spore-server models anthropic --refresh
```

The command prints one JSON object with the route name, a cache flag, the fetch time, and the model identities. It prints no credential.

The credential comes from the matching environment variable, then the selected stored account for that route. A missing credential fails the command. It never borrows another route's credential.

## Bounds

- The response body is limited to 256 KiB.
- The list is limited to 512 identities.
- An identity is limited to 128 ASCII graphic characters. It cannot contain a space, quote, or backslash.
- Invalid and duplicate entries are dropped. A list with no usable identity is an error.
- The request has a 20 second deadline and a 10 second connect timeout. Redirects are refused.

## Context limits

Most discovered identities carry no context-window metadata. A model that the bundled catalog knows uses its recorded limits. A model that only discovery lists shows `ctx ?` and `out ?`, and a request to it uses a conservative 128k window. OpenCode Go and OpenCode discovery can report limits and reasoning levels, and the picker then shows them. Reviewed fallbacks cover models with a larger window: `deepseek-v4.1-flash` uses 1,000,000 context tokens. The footer reads the resolved limit from the provider model metadata.

The picker shows `reasoning: unknown` for a discovered model whose list entry has no limit and no reasoning field. It shows `reasoning: none` only when the bundle or the provider reports a model without reasoning.

## Cache

The cache file is `model-discovery.json` in the private state directory. It has owner-only permissions. It holds the route, the fetch time, and the identities. It never holds a credential.

A cache entry is fresh for 86400 seconds. A fresh entry serves later calls without a network request. `--refresh` contacts the provider regardless of age. An oversized or unknown-version file is ignored. A corrupt entry is skipped while other valid route entries stay usable.

The cache is bounded to 16 routes. No route can read another route's list. A configured compatible endpoint keeps its list in memory for 300 seconds and keys it by endpoint and credential token. The list is never written to the cache file. A state or settings snapshot never waits for this list. It shows the cached levels, requests a missing or old list in the background, and sends a new state when the levels change. A failed request is not repeated by reasoning lookups for 30 seconds. A thinking level change and a model request still wait for the list, so a silent endpoint can delay them up to the 20 second request timeout.

## Selection

`select` accepts an identity only when it matches a discovered identity exactly. Comparison is case sensitive. A near match, a different case, or an empty value is refused. This prevents an unchecked provider string from becoming a request model.

## Bundled and refreshed catalog

The bundle in `internal/models/data/` names the models that each route offers, with their limits, reasoning levels, and transport. It is the reviewed source of truth. Three files feed it.

| File | Source | Update |
| --- | --- | --- |
| `catalog.json` | Pi public catalogs for `codex`, `claude`, `anthropic`, and `openai` | `scripts/update_model_catalog.py` rewrites it |
| `opencode-go.json` | Reviewed by hand, with the Pi `opencode-go` catalog as a source for new models | The script adds missing models and never edits an existing one |
| `commandcode.json` | Written by hand | No public source exists |

Run `python3 scripts/update_model_catalog.py --check` to learn whether the bundle is behind. It exits nonzero and names the missing `opencode-go` models. Run it without `--check` to write both generated files, then rebuild.

A running server also checks the Pi public catalog, so a model that appears after the build still shows up. The check only adds models.

- At startup the server reads `model-catalog.json` from the state directory and adds its models. This step makes no network request.
- After the server opens, a background thread asks the Pi catalog for each source whose route has a stored account or an environment key. A quota-exhausted or cooling-down account still counts, because the request sends no credential. Startup never waits for it. A source is asked at most once every four hours, and a stored ETag turns an unchanged list into a request with no body.
- The request carries no credential. Only model facts are read from the answer, so it cannot name an endpoint.
- A model that the bundle already has is never replaced. A model that the provider later drops stays in the store. Removal happens only when a reviewed bundle regeneration removes it, so a pinned session keeps its limits.
- The store holds at most 1,024 models. A source that would exceed the limit keeps its earlier list.

The sources are `openai-codex`, `anthropic`, `openai`, and `opencode-go`. Command Code has no public catalog. A new Command Code model needs a bundle update or an entry in `<workspace>/.spore/models.json`.

Each entry must pass the same checks that the generator applies.

- The identity has at most 128 ASCII graphic characters and no space, quote, or backslash.
- The name has no control character and at most 128 bytes.
- The route and transport must match. A route never gains a transport that the bundle lacks. Every OpenCode Go entry is stored as Chat Completions, whatever transport Pi lists.
- The context window is between 1,024 and 10,000,000 tokens. The output limit is at least one and at most the context window.
- The level map has at most eight known level names and short values.

An entry that fails one check is dropped alone. A list with no usable chat model is an error, and an error never changes the store. The response is limited to 2 MiB and 512 entries, with a ten second deadline and a four second connect timeout. Redirects must use HTTPS. The store file is private and bounded to 2 MiB. A corrupt file or one with another version is ignored.

### Controls

```text
spore-server catalog
spore-server catalog --refresh
```

`catalog` prints the models that the store added, as JSON. `--refresh` asks each configured source now and ignores the four hour interval. A read-only host refuses `--refresh`.

| Variable | Effect |
| --- | --- |
| `SPORE_MODEL_CATALOG_REFRESH` | `0`, `off`, `false`, or `no` stops the automatic request. Stored models still apply. |
| `SPORE_MODEL_CATALOG_URL` | Replaces the catalog base address. The same HTTPS rule applies, and plain HTTP is allowed only for loopback. |

The automatic request also stays off for a `--script` fixture and for a read-only host.

## Current gaps

- The discovery command does not write the configured model. Pass the accepted identity to `--model` or the `model` setting explicitly.
- Discovery does not verify that the provider accepts the model for a request. A later request can still be rejected.
- A model that the refresh adds appears in the picker only after the next model list request. A session that already resolved its limits keeps them.
