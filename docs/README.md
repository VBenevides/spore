# Spore documentation

Spore is an AI coding harness for the terminal. It connects model providers to coding tools, execution policy, and durable sessions.
The terminal client handles interaction. The headless server owns credentials, model requests, tools, and state.

Start with the [project README](../README.md) for installation, first use, configuration, and development commands.

## Setup and operation

| Guide | Scope |
| --- | --- |
| [Releases](releases.md) | Install, upgrade, package, and publish releases |
| [Terminal client](tui.md) | Input, commands, settings, and session navigation |
| [Headless server](server.md) | Launch options, maintenance, and server operation |
| [Authentication](authentication.md) | Provider accounts and credential ownership |
| [OpenCode providers](opencode.md) | Route selection, device login, and billing boundaries |
| [Model discovery](model-discovery.md) | Provider lists and the model catalog |
| [Default model routes](model-fallback.md) | Session selection and quota fallback |
| [Reasoning effort](reasoning.md) | Supported reasoning levels and explicit overrides |
| [Model roles](roles.md) | Delegation, planning, vision, and advisor routes |
| [Remote use](remote.md) | SSH stdio clients and remote ownership |
| [Shell environment](shell-environment.md) | Inheritance, explicit variables, homes, and caches |
| [Containers](containers.md) | Optional local container backends |

## Architecture, policy, and state

| Guide | Scope |
| --- | --- |
| [Architecture](architecture.md) | System context, server components, resource map, and coding-turn flow |
| [Protocol](protocol.md) | Versioned JSON-RPC commands and events |
| [API proxy](api-proxy.md) | Authenticated loopback model requests without agent tools |
| [Execution environments](execution.md) | Backend boundaries and tool execution |
| [Permissions](permissions.md) | Approval policy, PLAN/EXEC, and confinement |
| [Approval prompts](approvals.md) | Approval requests and grants |
| [PLAN inspections](ask-inspections.md) | Conservative read-only command inspection |
| [Secret redaction](secrets.md) | Deterministic filtering and its limits |
| [Resource quotas](quotas.md) | CPU, memory, and process limits |
| [State storage](state.md) | Private resources, retention, and cleanup |
| [Memory use](memory.md) | Journal memory, resident sizes, and unavailable counters |
| [Context management](context.md) | Pruning, reserve, compaction, and recovery |
| [Answer continuation](continuation.md) | Bounded continuation after an output limit |
| [Recovery](recovery.md) | Inspect and reconcile uncertain tool effects |
| [Branching](branching.md) | Branch, rewind, and session trees |
| [Goals](goals.md) | Durable objectives, budgets, and completion markers |
| [Backend composition](native-backends.md) | Experimental agent-component selection |

## Tools and extensions

| Guide | Scope |
| --- | --- |
| [Shared tool interface](tool-interface.md) | Core calls, aliases, validation, and extensions |
| [Verified edits](verified-edits.md) | Read receipts and exact edits |
| [Output reduction](output-reduction.md) | Bounded previews and raw-output recovery |
| [Document reads](document-read.md) | PDF, office documents, and parser boundaries |
| [Multimodal input](multimodal.md) | Image attachments and request identity |
| [Web tools](web.md) | Server-owned retrieval and network admission |
| [Browser and desktop control](browser.md) | Optional automation and consent boundaries |
| [Code workers](code-workers.md) | Persistent runtimes inside the selected backend |
| [Debugger](debugger.md) | Reviewed Debug Adapter Protocol sessions |
| [Delegation](delegation.md) | Optional child agents and inherited policy |
| [Isolated subagents](subagents.md) | Private workspace copies, review, and apply |
| [Parallel workspaces](parallel-workspaces.md) | Bounded workspace preparation |
| [Tasks](tasks.md) | Durable task metadata |
| [Questions](questions.md) | Structured user choices |
| [Modules](modules.md) | Trusted compiled host interfaces |
| [Discovery](discovery.md) | Deferred tools and resource metadata |
| [MCP](mcp.md) | Optional stdio and bounded HTTP integration |
| [Skills and resources](resources.md) | Resource catalog, skill ownership, and lifecycle |
| [Default skills](../skills/README.md) | Built-in workflows and invocation rules |
| [Project instructions](instructions.md) | Reviewed instruction files and trust |
| [Prompt customization](prompt.md) | System-prompt overrides and composition |
| [Computer Use core](../extensions/compuser-use/README.md) | Independent contract library and remaining integration gates |

## Measurement and historical evidence

| Guide | Scope |
| --- | --- |
| [Benchmarks](../benchmarks/README.md) | Local probes and authorized harness comparisons |
| [Pilot comparison](../benchmarks/pig_spore/README.md) | External-runner prerequisites, cost controls, and reports |
| [Offline contract benchmark](benchmarks.md) | Fixed harness fixtures without provider access |
| [Performance workflow](performance.md) | Accuracy, cost, and controlled comparisons |
| [Request overhead](request-overhead.md) | Offline request-byte measurements |
| [Progress events](progress-events.md) | Command-output and subscriber bounds |
| [Upgrade results](oppi-upgrade-results.md) | Recorded changes, measurements, and exclusions |
| [Verification guide](verification.md) | Build, test, acceptance, and coverage commands |
| [Migration notes](go-migration.md) | Projection identity, safety differences, and component-check limits |
| [Session settings](session-settings-audit.md) | Tested settings updates, persistence, and session behavior |
| [Upstream attribution](pi-native-NOTICE.md) | Embedded contract origin and license notice |

Historical measurements do not establish current performance or coverage. A fixture does not verify a live service.
Provider names, commands, source paths, and manifest identifiers retain their literal spellings.

## Maintain these guides

1. Compare changed claims with source definitions and their callers.
2. Update the resource map and diagrams when component relationships change.
3. Check relative links, heading anchors, and Markdown fences offline.
4. Review Mermaid source and use an installed local renderer when available.
5. Document tested behavior. Keep local execution reports and unverified proposals out of public guides.

Keep editable Mermaid diagrams in the [architecture guide](architecture.md) and the relevant operation guides.
No dedicated documentation checker or diagram renderer is configured in this repository.
The [contribution guide](../CONTRIBUTING.md) describes change and commit expectations.
