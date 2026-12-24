# Deferred tool schemas

Optional built-in tool schemas are deferred by default. The provider initially receives the enabled minimal schemas: `read`, `search`, `write`, `edit`, `bash`, `jobs`, and `service`. Jobs and services are independent selections. `discover_tools` stays eager when enabled. Policy and mode filter the actual advertisement. Set `defer_optional_tools: false` to advertise every enabled tool schema eagerly instead.

`deferred_tools` adds up to 32 explicit names to the catalog. The default is empty. Deferred tools can come from selected optional modules. Disabled or unknown tools cannot enter the catalog. Minimal tools and `discover_tools` are never deferred; every other enabled tool, including `ask_user_question`, is deferred. When `delegation_enabled` is true, `delegate` is deferred automatically like any other enabled tool.

With the default `defer_optional_tools: true`, every enabled tool outside the minimal profile `read`, `search`, `write`, `edit`, `bash`, `jobs`, and `service` is deferred, except `discover_tools`: `ast_search`, `lsp`, `debugger`, `browser`, `code_worker`, `delegate`, `checks`, `ask_user_question`, `todo`, `runtime_contract`, `mcp`, `web_search`, `url_context`, and `resources`. MCP call names (`mcp__server__tool`) stay eager because they are call policy entries, not advertised schemas. Explicit `deferred_tools` entries stay first, and each tool appears once. Only `defer_optional_tools: false` restores eager schemas; explicit `deferred_tools` entries remain deferred even then.

`discover_tools` is added automatically to the effective host policy whenever any deferred tool exists, so forgetting the entry cannot silently strand deferred schemas. An explicit `tools` entry is harmless and deduplicated. Keep each deferred tool in that policy list if execution should be permitted. Neither discovery nor schema loading grants execution permission.

Individual remote MCP tools (`mcp__SERVER__TOOL`) are discovered at runtime from the `mcp` catalog and cannot be listed in `deferred_tools`; defer the single `mcp` tool instead. MCP per-call policy names (`mcp__...`) are never added to the deferred catalog automatically.

The provider initially receives no schema for deferred tools. Discovery does not list eager tools already advertised in the request.
Loaded deferred tools remain in the discovery catalog.

1. Call `discover_tools` with `{"query":""}` for up to 20 deferred names and bounded descriptions.
2. Search one name or substring, such as `{"query":"service"}`, to narrow the results.
3. Load a returned name with `{"load":"exact_tool_name"}` before calling that tool.

Search uses a case-insensitive literal substring of the name or description. It does not combine words as search terms.
For example, `{"query":"start stop list"}` only matches that exact substring.
An empty query can omit entries beyond the 20-result limit. There is no pagination, so use narrower queries for omitted entries.
An empty result means no deferred schema matched, not that the session has no native tools.

Loading returns at most 16,000 bytes. Both operations accept exactly one field and check cancellation.
Searching returns metadata without loading schemas or executing tools.

Tools also have their own listing operations. `jobs`, `service`, and `resources` accept `{"action":"list"}` for their records.
`delegate` lists children with `{"action":"status"}`, not a list action.
MCP uses `action: "tools"` with a reviewed `configuration` and `server` to list remote schemas.
`todo` reads its session board with `{}` rather than a list action. These operations do not list all native tool schemas.

The next provider request advertises loaded schemas. A direct call before loading fails observably. Normal tool policy, execution backend, and cancellation still apply after loading.

Catalogs snapshot schemas at startup. Changed schemas invalidate execution and require a rebuilt session catalog. Conflicting names, duplicate selections, oversized schemas, and unknown selections fail closed. Session switching resets loaded visibility. Restart also starts with no loaded schemas. Model selection alone does not grant new visibility or authority.

This is bounded local discovery, not remote code loading. The normal provider inventory and RPC protocol remain unchanged. Tool metadata is descriptive data, not a host-policy grant.
