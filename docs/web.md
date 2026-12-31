# Optional server-owned web context

Web network is on by default, so `web_search` can reach public servers when it is in the host `tools` list and the session is in EXEC mode. Edit **Web network** (`web_network`) in `/settings` under AI Capabilities → Tools, or set `web_network: false` in `~/.spore/config.yml`, to turn server egress off. A change applies on the restart that Apply performs. `web_network` controls only server-owned web tool traffic; it does not enable shell network access or change the selected execution sandbox. `sandbox_network` is a separate setting that shares the host network with Bubblewrap shell commands; it defaults on for Bubblewrap and can be disabled explicitly. It does not enable web tools. Every search stage and URL fetch is subject to these same gates. The `minimal`, `review`, and `benchmark` profiles turn `web_network` off unless an explicit launch value sets it, and a forced read-only host inspection session always turns it off.

## Search terms or fetch a page

`web_search` accepts one `query` field in either mode:

- Search terms use the existing fallback chain and a 512-byte limit.
- One complete public HTTPS URL fetches that page directly, with a 2,048-byte input limit and a ten-second deadline.

```json
{"query":"https://github.com/owner/repository"}
```

A URL returns `source_url`, `content_type`, `text`, `truncated`, and `untrusted_remote_data`.
The host uses native HTTP, not `curl`. It makes no search-provider call and saves no download.
HTML remains bounded source text. Scripts, subresources, repository clones, and binary attachments are not loaded.
A bare website name such as `github.com` remains search terms. Use a complete HTTPS URL for direct fetch.
Malformed URLs, several separate URLs, and mixed URL-plus-instruction input fail before network access.
A denied or failed fetch does not fall back to term search, a shell, another network path, or an automatic retry.
The separate `url_context` tool is removed. Use `web_search` with a URL in `query` instead. Old configuration entries are ignored and do not enable `web_search`. Tool availability, EXEC mode, and web egress controls still apply.

For term searches, both hosted providers remain anonymous by default.
An optional matching host-process key adds an auth header and may raise provider limits.
No stage is skipped for lack of a key. The chain keeps this order:

1. **Parallel hosted MCP** at the fixed `https://search.parallel.ai/mcp` endpoint, calling `web_search` with `{"objective": ..., "search_queries": [...]}`. One search query is valid; Parallel recommends two or three, and Spore sends the user query as the single entry. The endpoint works anonymously. When `PARALLEL_API_KEY` is set in the host process environment, it is sent as `Authorization: Bearer ...`.
2. **Provider-native search diagnostic.** This build does not expose a provider search primitive, so this stage performs no network request and reports a bounded fallback reason. It never invents an endpoint or spends provider billing.
3. **Exa hosted MCP** at the fixed `https://mcp.exa.ai/mcp` endpoint, calling `web_search_exa`. Exa's current schema requires both `query` and `objective`; Spore sends the user query for both fields. The endpoint works anonymously. When `EXA_API_KEY` is set in the host process environment, it is sent as `x-api-key`.
4. **English Wikipedia API**, keyless, returning at most five article titles, source URLs, and snippets. This is encyclopedia search, not a general web-search index.

With no keys, the chain is Parallel → provider-native diagnostic → Exa → English Wikipedia. Keys do not change the stage order; they only add authentication headers and may raise provider limits.

Only the two search-specific process variables are consulted. Model account credentials, the worker environment, and any other host credentials are never used. Empty or whitespace-only variables are treated as unset, so an exported empty key keeps the anonymous path. Non-empty invalid, non-UTF-8, or oversized keys fail closed with a provider-specific message that does not echo the value. Hosted endpoints are fixed; callers cannot supply a server URL.

The hosted MCP client implements only a small JSON-RPC 2.0 subset: `initialize`, `notifications/initialized` after the negotiated protocol version and optional `mcp-session-id` are returned, then `tools/call`. Every matching response must declare `"jsonrpc":"2.0"` exactly. Responses may be `application/json` or `text/event-stream`; SSE parsing is event-bounded, and JSON-RPC ids, errors, result envelopes, content counts, and result fields are checked. The tool result `isError` field must be a boolean when present: `true` reports a provider failure, and any non-boolean value is rejected rather than treated as success. After a session is established, the client makes one best-effort `DELETE` to the same fixed endpoint with the session and negotiated protocol headers under a one-second deadline. Cleanup never follows redirects, uses no server-supplied URL, and cannot change the search result. Requests are capped at 16 KiB and each provider stage has a six-second deadline. A successful stage stops the chain and reports earlier failures in an ordered `attempts` array. Transport, protocol, content-type mismatch, HTTP, and other provider failures may fall through; policy or SSRF denials, credential failures, and cancellation stop the chain immediately. If every stage fails, the error reports each provider reason in order.

Search output is returned as remote data with `untrusted_remote_data: true`, a bounded text summary, and at most five source-linked entries. Hosted text is limited to 12,000 Unicode characters; entries are limited to 512-character titles and 2,000-character snippets. If an optional key appears in returned hosted text, titles, snippets, or result URLs, it is redacted; URLs containing the key are discarded and their source falls back to the fixed provider endpoint. Error messages never echo credentials, redirect locations, raw response bodies, or credential-bearing URLs.

## Network policy

Only HTTPS on port 443 is allowed. URLs cannot contain credentials. Private, loopback, reserved, multicast, link-local, metadata-service, local-hostname, and selected transition ranges are denied. Every DNS result must pass public-address checks. DNS answers are pinned into a per-hop client while preserving normal TLS hostname and certificate verification. Proxies and inherited proxy settings are disabled.

Automatic redirect handling is disabled. Direct HTTPS lookup follows at most three redirects manually, revalidating each target and resolving it into a fresh pinned client. HTTPS-to-HTTP redirects and private redirect targets fail. Hosted MCP redirects are not followed at all and are reported without echoing the location or response body. No cookies, authorization headers, account credentials, uploads, or arbitrary methods are supported beyond the optional hosted-search key headers. Failure messages omit URLs so credential-like query strings do not enter transport diagnostics.

Limits are a ten-second total direct-fetch deadline, a fifteen-second total search deadline, six seconds per search stage, a five-second transport timeout, a two-second DNS deadline per hop, 32 DNS addresses, 256 KiB response bytes, 12,000 visible Unicode characters, 2,048 URL bytes, 512 search-query bytes, five search results, 64 SSE events, 16 KiB per MCP request, and a one-second best-effort session-cleanup deadline. Four server-owned web requests may run concurrently. Unknown content types, invalid UTF-8, oversized bodies, unsupported search envelopes, HTTP failures, and cancellation remain observable. Requests are not retried automatically.

Remote text, titles, and snippets are labeled untrusted. They cannot approve commands, change the sandbox, access credentials, select billing, or grant tool authority. Queries, search terms, and URL parameters are transmitted to the selected public server. Do not submit secrets.

Offline tests cover address admission, pinned public DNS policy, redirect revalidation and refusal, ordered fallback for recoverable provider failures and terminal policy denial or cancellation, hosted MCP initialize/initialized/tools-call/cleanup over JSON and SSE, bounded parsing, exact JSON-RPC version checks, boolean `isError` validation, provider argument schemas (`objective` plus `search_queries` for Parallel, `query` plus `objective` for Exa), optional service-specific credential headers, empty keys treated as absent, credential redaction, source citations, remote-data labels, body types and limits, Wikipedia envelopes, disabled egress, and keyless anonymous search that reaches every stage in order. Local HTTP is used only to test parsers and protocol fixtures. Production admission still requires HTTPS. No live provider or account test is implied; NET02 remains partial because live egress is not verified and provider-native search is unavailable in this build.
