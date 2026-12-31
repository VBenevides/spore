# Tool and resource discovery

Optional built-in tool schemas are deferred by default. The provider initially receives the enabled minimal schemas: `read`, `search`, `write`, `edit`, `bash`, `jobs`, and `service`. Jobs and services are independent selections. `discover_resources` stays eager when enabled. Policy and mode filter the actual advertisement. Set `defer_optional_tools: false` to advertise every enabled tool schema eagerly instead.

`deferred_tools` adds up to 32 explicit names to the catalog. The default is empty. Deferred tools can come from selected optional modules. Disabled or unknown tools cannot enter the catalog. Minimal tools and `discover_resources` are never deferred; every other enabled tool, including `ask_user_question`, is deferred. When `delegation_enabled` is true, `delegate` is deferred automatically like any other enabled tool.

With the default `defer_optional_tools: true`, every enabled tool outside the minimal profile `read`, `search`, `write`, `edit`, `bash`, `jobs`, and `service` is deferred, except `discover_resources`: `ast_search`, `lsp`, `debugger`, `browser_use`, `computer_use`, `code_worker`, `delegate`, `checks`, `ask_user_question`, `todo`, `mcp`, and `web_search`. MCP call names (`mcp__server__tool`) stay eager because they are call policy entries, not advertised schemas. Explicit `deferred_tools` entries stay first, and each tool appears once. Only `defer_optional_tools: false` restores eager schemas; explicit `deferred_tools` entries remain deferred even then.

The Tools menu omits `todo`, `delegate`, and `checks`. Existing trusted `tools` entries for `todo` and `checks` remain supported. The `checks` tool still requires `jobs` and `bash`. The sub-agent setting controls `delegate`, including when a legacy `tools` list contains its name.

`discover_resources` is added automatically to the effective host policy whenever any deferred tool exists, so forgetting the entry cannot silently strand deferred schemas. An explicit `tools` entry is harmless and deduplicated. Keep each deferred tool in that policy list if execution should be permitted. Neither discovery nor schema loading grants execution permission.

Individual remote MCP tools (`mcp__SERVER__TOOL`) are discovered at runtime from the `mcp` catalog and cannot be listed in `deferred_tools`; defer the single `mcp` tool instead. MCP per-call policy names (`mcp__...`) are never added to the deferred catalog automatically.

The provider initially receives no schema for deferred tools. Discovery does not list eager tools already advertised in the request.
Loaded deferred tools remain in the discovery catalog.

1. Call `discover_resources` with `{"type":"Tool","query":""}` for up to 20 deferred names and bounded descriptions.
2. Search one substring, such as `{"type":"Tool","query":"browser"}`, to narrow the results.
3. Load a returned name with `{"type":"Tool","load":"exact_tool_name"}` before calling that tool.

Use `type: "Resource"` to find skills, prompt templates, and reference content instead of tool schemas:

```json
{"type":"Resource","query":"review"}
{"type":"Resource","load":"exact_resource_name"}
```

The required `type` accepts only `Tool` or `Resource`. Supply exactly one non-null `query` or `load`. Omit the other field or set it to null. An empty query lists entries. Missing selectors, two null selectors, two active selectors, and unknown fields are rejected.

Resource loading uses the existing verified loader. Templates remain literal text. Required skill references arrive with the skill. Load another permitted reference with `{"type":"Resource","load":"skill-name/relative/path"}`. Manual `/skill:` activation remains independent of this tool.

The Default profile enables `discover_resources`. Slim tool implementations keep their four-tool subset without discovery. Tool queries never scan resource roots. Each resource query or load retains the current trust, visibility, and content checks.

Search uses a case-insensitive literal substring of the name or description. It does not combine words as search terms.
For example, `{"query":"start stop list"}` only matches that exact substring.
An empty query can omit entries beyond the 20-result limit. There is no pagination, so use narrower queries for omitted entries.
An empty result means no deferred schema matched, not that the session has no native tools.

Tool schema loading returns at most 16,000 bytes. Resource loads retain their 24,000-byte encoded output limit. Queries accept at most 128 bytes. Tool load names accept at most 128 bytes, and resource load identities accept at most 2,048 bytes. Both operations check cancellation.
Searching returns metadata without loading schemas or executing tools.

Tools also have their own listing operations. `jobs` and `service` accept `{"action":"list"}` for their records.
`delegate` lists children with `{"action":"status"}`, not a list action.
MCP uses `action: "tools"` with a reviewed `configuration` and `server` to list remote schemas.
`todo` reads its session board with `{}` rather than a list action. These operations do not list all native tool schemas.

The next provider request advertises loaded schemas. A direct call before loading fails observably. Normal tool policy, execution backend, and cancellation still apply after loading.

Catalogs snapshot schemas at startup. Changed schemas invalidate execution and require a rebuilt session catalog. Conflicting names, duplicate selections, oversized schemas, and unknown selections fail closed. Session switching resets loaded visibility. Restart also starts with no loaded schemas. Model selection alone does not grant new visibility or authority.

This is bounded local discovery, not remote code loading. Tool metadata is descriptive data, not a host-policy grant.

## Saved configuration migration

Legacy `tools` entries for `discover_tools` and `resources` merge into `discover_resources`. The old call names are no longer registered. Update scripted tool calls to supply the new name and `type` selector. An old deferred `resources` entry is removed because the merged interface stays eager.

Migration records the old resource-loading choice in the host-only `resource_loading_enabled` field. A legacy tool list without `resources` keeps content loading disabled after migration, settings changes, and saves. Explicit false values remain false. New configurations with `discover_resources` allow both types unless that field is false. Disabling content loading does not disable manual `/skill:` activation.
