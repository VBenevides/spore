# Runtime model discovery

Model discovery lists the identities that a provider route reports. A discovered identity is data. It is not authority to change a route or a billing mode.

## Supported routes

| Route | Model list | Endpoint |
| --- | --- | --- |
| `openai` | yes | `https://api.openai.com/v1/models` |
| `anthropic` | yes | `https://api.anthropic.com/v1/models` |
| `codex` | no | subscription route |
| `claude` | no | subscription route |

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

Discovered identities do not carry context-window metadata. Known bundled catalog models use their recorded limits; unknown routes use a conservative 128k fallback. OpenCode Go discovery currently returns only identities, so reviewed fallbacks cover models with a larger window: `deepseek-v4.1-flash` uses 1,000,000 context tokens. The footer reads the resolved limit from the provider model metadata.

## Cache

The cache file is `model-discovery.json` in the private state directory. It has owner-only permissions. It holds the route, the fetch time, and the identities. It never holds a credential.

A cache entry is fresh for 86400 seconds. A fresh entry serves later calls without a network request. `--refresh` contacts the provider regardless of age. A corrupt, oversized, or unknown-version file is ignored. It is never trusted.

The cache is bounded to 16 routes. No route can read another route's list.

## Selection

`select` accepts an identity only when it matches a discovered identity exactly. Comparison is case sensitive. A near match, a different case, or an empty value is refused. This prevents an unchecked provider string from becoming a request model.

## Current gaps

- The TUI model list is static. Discovery appears in the `spore-server models` command only.
- The discovery command does not write the configured model. Pass the accepted identity to `--model` or the `model` setting explicitly.
- Discovery does not verify that the provider accepts the model for a request. A later request can still be rejected.
