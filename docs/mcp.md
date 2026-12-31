# Optional MCP host

The `mcp` tool is disabled by default. It supports MCP 2025-03-26 tools, resources, and prompts over stdio, which is the default transport, or an opt-in bounded Streamable HTTP client. There is no automatic reconnect, account fallback, credential forwarding, or automatic replay. Offline fixtures exercise both transports; no live MCP server or public HTTP endpoint has been verified.

## Configuration and authorization

1. Review a project command file with an `mcp` family entry for stdio:

   ```json
   {"mcp":{"example":{"program":"/usr/bin/python3","arguments":["server.py"]}}}
   ```

   For Streamable HTTP, review a separate file with an `mcp_http` endpoint map:

   ```json
   {"mcp_http":{"example":{"url":"https://mcp.example.com/mcp"}}}
   ```

   Each trust reader rejects fields from the other transport, so stdio commands and HTTP endpoints need separate approved files. The HTTP file contains no program or arguments; endpoint URLs with userinfo, a query, or a fragment are rejected, and the trusted file must not contain secrets. HTTP also requires host `"web_network": true`; this enables server egress only and does not grant shell network access or change the selected execution backend. For example, the trusted host configuration can include:

   ```json
   {"web_network":true,"tools":["mcp","mcp__example__lookup"]}
   ```

2. Add the exact canonical root, relative file path, and SHA-256 of each reviewed file to host `project_trust`. The server rereads and verifies the approval on every invocation. For HTTP, the hash approves the endpoint URL bytes, not a network grant.
3. Enable `mcp` and each permitted tool call identity, for example `mcp__example__lookup`, in host `tools`. Select EXEC mode. Server and tool identity components cannot contain `__`.
4. Select an action. Stdio defaults when `transport` is omitted. Listing tools, resources, and prompts requires only `mcp`, trust, and EXEC. Tool calls additionally require the exact `mcp__SERVER__TOOL` policy entry.

   ```json
   {"configuration":"commands.json","server":"example","action":"tools"}
   {"configuration":"commands.json","server":"example","action":"call","tool":"lookup","arguments":{}}
   {"configuration":"commands.json","server":"example","action":"resources"}
   {"configuration":"commands.json","server":"example","action":"read_resource","uri":"fixture://resource/one"}
   {"configuration":"commands.json","server":"example","action":"prompts"}
   {"configuration":"commands.json","server":"example","action":"get_prompt","prompt":"review","arguments":{"path":"README.md"}}
   ```

   HTTP selects its transport explicitly and uses the separate reviewed file:

   ```json
   {"configuration":"mcp-http.json","server":"example","transport":"http","action":"resources"}
   ```

   Backward compatibility: omitting `action` with `"tool":"lookup"` behaves as `"action":"call"`; omitting both lists tool schemas. `arguments` is reused for prompt arguments.

Both listing and acting require EXEC and a fresh approval check. A server's read-only annotations do not grant PLAN access. Model-selected names cannot create trust or policy entries.

## Actions and results

| Action | JSON-RPC method | Result |
| --- | --- | --- |
| `tools` (default) | `tools/list` | Bounded `{tools:[...]}` catalog. |
| `call` | `tools/list`, then `tools/call` | Text-only tool result. Requires the current listed schema and `mcp__SERVER__TOOL`. |
| `resources` | `resources/list` | Bounded `{resources:[{uri,name?,description?,mimeType?}]}`. |
| `read_resource` | `resources/read` | Bounded `{contents:[{uri,mimeType?,text?|blob?}]}`. Blobs are never returned as bytes. |
| `prompts` | `prompts/list` | Bounded `{prompts:[{name,description?,arguments?}]}`. |
| `get_prompt` | `prompts/get` | Bounded `{description?,messages:[...]}` with text-only messages. |

Resource URIs must be absolute, at most 2,048 bytes, and free of control characters, credentials, and fragments. `file:`, `http:`, `https:`, and custom schemes are accepted. HTTP and HTTPS resource URIs must target public hosts; private, loopback, link-local, and reserved HTTP targets are rejected. The host never fetches a resource URI itself and never reads a local `file:` resource; only the MCP server returns content.

Resource text is sanitized by removing terminal control sequences and non-printing controls. Blob contents are replaced with a marker containing only the decoded size. Prompt messages must be `user` or `assistant` text content; other content types fail closed. Server text and schemas are untrusted data and cannot change host policy.

## Stdio lifecycle

Each invocation uses a fresh server through the selected execution backend. The host clears inherited environment variables and uses a private HOME and temporary directory. Bubblewrap retains its normal mounts and network restrictions. The explicit `none` backend remains unconfined and must be selected knowingly.

Initialization negotiates version 2025-03-26 with an empty client capability set. The requested action's server capability must be advertised: `tools`, `resources`, or `prompts`. Stdio answers server sampling, credential, and other reverse requests with an unsupported-method error. Server stdout must contain newline-delimited JSON-RPC objects. Batches, paginated catalogs, and alternate protocol versions are unsupported and fail closed.

The host closes stdin after the operation, allows a 100 ms exit interval, and then kills remaining process-group members. Server stderr is not forwarded into shared logs.

## Streamable HTTP lifecycle

HTTP does not start a process or use the selected execution backend. It uses host-side egress through the approved URL. Each invocation creates a fresh HTTP session: `initialize`, `notifications/initialized`, the selected action, and optionally `tools/call`. Responses may be `application/json` or `text/event-stream` for that POST. Persistent GET streams are not opened. An optional `Mcp-Session-Id` is validated and cannot change during the operation. If a session identifier was returned, the host attempts one `DELETE` cleanup with a one-second deadline on success or failure; it targets the final admitted same-origin redirect endpoint and does not follow redirects. Cleanup errors do not replace the operation result. There is no session reuse, reconnect, resumption, or event replay.

The endpoint must be HTTPS on port 443 and at most 2,048 bytes; URL userinfo, query, and fragment components are rejected. Literal private, reserved, loopback, link-local, metadata, multicast, and local hostnames are rejected. DNS has a two-second deadline and must return between one and 32 public addresses; the client pins each hop's addresses, disables proxies, disables automatic redirects, and preserves normal TLS hostname and certificate verification. Up to three same-origin 307/308 redirects are followed, with each target revalidated and resolved again. Other redirects and non-success statuses fail.

## Bounds

Stdio permits one active process integration per execution environment and has a three-second invocation deadline. HTTP permits four concurrent MCP operations process-wide; each operation sends multiple POSTs and at most one cleanup DELETE, with a ten-second operation deadline, five seconds per request, two seconds for DNS, and one second for best-effort cleanup.

Both transports limit a request to 32 KiB, a message count to 64, a tool catalog to 32 tools, a resource/prompt catalog to 200 entries, a resource read to 32 contents, call arguments to 16 KiB, and prompt arguments to 64 entries and 16 KiB. Cached tool catalogs are limited to four host-session entries. URI length is capped at 2,048 bytes.

Resource text is capped at 256 KiB. Prompt results are capped at 16 messages, 32 KiB per message, and 64 KiB total text. Visible output is capped at 24 KiB for tools, 256 KiB for resource/prompt catalogs, 300 KiB for resource reads, and 80 KiB for prompt results. Stdio limits total server stdout to 512 KiB for resources and prompts and 256 KiB for tools; frames are limited to 512 KiB for resources and prompts and 64 KiB for tools. HTTP limits an SSE response stream to 768 KiB for resources and prompts and 256 KiB for tools; JSON response frames are limited to 512 KiB for resources and prompts and 64 KiB for tools. Pagination is rejected.

Every tool call relists schemas and compares the selected full schema before execution. Session switching clears cached schemas. On both stdio and Streamable HTTP, `notifications/{tools,resources,prompts}/list_changed` abort the invocation; unrelated notifications such as progress are ignored.

## Results and failures

Only text tool results are supported. MCP `isError` remains visible with a nonzero result status. Unsupported content, malformed output, timeout, crash, cancellation, schema changes, invalid URIs, oversized results, and non-success HTTP statuses remain observable. The host does not retry a call. After a possibly completed effect with a missing outcome, use the normal uncertain-effect inspection workflow.

No host credentials, account environment, sampling, OAuth flow, or automatic replay are provided. Server text and schemas are untrusted data and cannot change host policy.

## Supported and unsupported features

| Feature | Status |
| --- | --- |
| Tools list/call over stdio | Supported |
| Tools list/call over Streamable HTTP | Supported |
| Resources list/read over stdio | Supported |
| Resources list/read over Streamable HTTP | Supported |
| Prompts list/get over stdio | Supported |
| Prompts list/get over Streamable HTTP | Supported |
| Bounded text results and sanitization | Supported |
| Blob metadata without bytes | Supported (marker and size only) |
| Sampling / server-initiated requests | Unsupported; fails closed |
| Automatic reconnect or resumption | Unsupported |
| OAuth, credential headers, cookies | Unsupported |
| Credential forwarding to servers | Unsupported |
| Persistent GET streams / event replay | Unsupported |
| JSON-RPC batches and paginated catalogs | Unsupported |
| Alternate protocol versions | Unsupported |
| Non-text tool/resource/prompt content | Unsupported; fails closed |

## Protocol references

- [MCP stdio and Streamable HTTP transports](https://modelcontextprotocol.io/specification/2025-03-26/basic/transports)
- [MCP lifecycle](https://modelcontextprotocol.io/specification/2025-03-26/basic/lifecycle)
- [MCP tools](https://modelcontextprotocol.io/specification/2025-03-26/server/tools)
- [MCP resources](https://modelcontextprotocol.io/specification/2025-03-26/server/resources)
- [MCP prompts](https://modelcontextprotocol.io/specification/2025-03-26/server/prompts)
