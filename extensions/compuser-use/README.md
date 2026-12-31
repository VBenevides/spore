# Computer Use core

This directory defines the version 1 Computer Use contract for the Spore AI coding harness.
The original reference implementation is not part of this tree.
It does not operate a desktop, start a daemon, register MCP tools, or enable desktop access in Spore.
Live backend work remains behind the [Phase 0 gate](docs/compatibility.md).

The exact directory name `extensions/compuser-use` follows the accepted plan.
The harness package is `github.com/VBenevides/spore/extensions/compuser-use`
(package `computeruse`). It reuses Spore's strict protocol decoder but no harness,
provider SDK, or desktop backend. The archived reference package is `computer_use_core`.

## Interfaces

The archived reference implementation exposes these interfaces. The harness exports appear under [checks](#checks).

- `input_schema` produces JSON Schema for the three public tool argument shapes.
- `invoke_json` validates direct JSON arguments before backend access.
- `invoke` applies the same checks to typed request values.
- `wire::read_request` and `wire::invoke_rpc` define bounded private daemon framing and shared validation.
- `Backend` receives an immutable `ValidatedCall`. The backend must still authorize and revalidate every desktop operation.
- Domain records describe sessions, windows, observations, snapshots, frames, capabilities, and input leases.

Schemas describe request structure. Runtime validation also enforces byte budgets, deadlines, finite coordinates, and compatible options.
Every adapter must use the runtime validation boundary. A valid request is not trusted consent.
Backend responses remain JSON metadata at this boundary. Typed domain records support later backend and adapter implementations.
No approval secret, shell executor, TCP listener, or LLM client exists in this contract package.

The [contract decisions](docs/contracts.md) define version, ID, error, union, deadline, and wire rules.
Those decisions were recorded before implementation. Public fields use the proposed tool names, not reference-project APIs.

## Checks

Run the following commands from the repository root:

```sh
CGO_ENABLED=0 go test ./extensions/compuser-use
CGO_ENABLED=1 go test -race ./extensions/compuser-use
CGO_ENABLED=0 go vet ./extensions/compuser-use
```

The harness package exposes `InputSchema`, `InvokeJSON`, `Invoke`, `ReadRequest`, and `InvokeRPC`.
`NewRequest` constructs an immutable request from typed variants. Use `NewAction`
and `NewCondition` for union members. Schemas are embedded exports of the
reference package and are checked against it with the optional local oracle.
The harness integration adds no shell or desktop action.

Resource owners require explicit `Close` calls, normally through `defer`.
Cleanup must not depend on garbage collection.
Policy and audit callbacks must not reenter their own guard or audit sink.
The harness wire reader refuses duplicate members even inside raw arguments during
framing. The reference reader postpones that refusal until invocation.
The harness directory opener anchors every component with no-follow descriptors,
rather than checking names before opening the final directory.

The root `make test-go` target includes this package and its race checks.
Optional oracle checks require an explicitly supplied reference helper.
They do not rebuild the archived implementation.

## Dependency inspection

The following evidence describes the archived reference package, not the current dependency graph.
See the root [`go.mod`](../../go.mod) for current dependencies.

The initial contract graph contained 28 external packages and this core package. Their declared licenses provide MIT alternatives.
Privacy primitives also use `libc`, `sha2`, and development-only `tempfile`. The lockfile records their resolved dependencies.
`unicode-ident` also declares Unicode-3.0. Preserve dependency notices when distributing compiled artifacts.
The metadata inspection found no provider SDK or Spore crate. It is not a full source or legal audit.
An initial offline metadata check lacked a non-host WASI package. The later metadata check fetched that package and completed.
The package listing includes the manifest, lockfile, license, docs, source, and fixtures. It excludes the local target directory.
The reference manifest declares a minimum toolchain version of 1.89. These checks used the installed toolchain, not a separate minimum-version test run.

## Privacy primitives

The Linux `privacy` module provides owner-checked Unix sockets, bounded in-memory audit records, capture/export checks, and explicit private artifact retention.
It keeps a directory descriptor and uses Linux `/proc/self/fd` paths. It requires Linux procfs and owner-only runtime directories.
It does not expose a TCP option, persist audit payloads, or connect to the desktop.
Artifact cleanup verifies the owned inode before removal. Retention remains off unless a trusted caller explicitly enables it.
Same-user malicious processes remain outside this boundary. Trusted code must enforce session ownership after Unix peer authentication.

Audit records contain hashes, decisions, error codes, and timing, not private payloads or error text.
A full audit queue refuses new work. The emergency-stop path must not depend on queue capacity.
A successful callback has an unknown dispatch outcome until an executor supplies observed evidence. It never increments the confirmed counter automatically.
These are tested primitives, not a claim that every future backend or adapter already applies them.
CU-S03 remains incomplete until session, observation, cancellation, and adapter data flows verify the full privacy contract.

## Trusted policy primitives

The `policy` module holds read-only session scope, a disabled discovery gate, verified target evidence, and one-use exact-request approvals.
A separate non-serializable `Controller` owns permission changes. No public tool argument can construct that controller or grant approval.
Trusted startup code receives the controller. It must keep that value outside the model-facing channel.
Approvals bind owner, session, generation, payload, target, app, state digest, and expiry. Execution consumes approval before calling a backend.
The default policy refuses sensitive targets, lock screens, elevation prompts, background delivery, and unapproved foreground takeover.
A generation restart clears access and approval. A changed state or payload cannot reuse the old approval.

The current fixtures exercise policy with dispatch counters, not a live desktop.
CU-S01 remains incomplete until the separate approval helper, trusted Spore confirmation UI, and verified backend evidence use this boundary.
A controller API is not itself a trusted user interface. Do not enable real input from this library alone.

## Remaining gates

CU-01 defines contracts only. CU-02 and CU-08 own the daemon, lifecycle, CLI, and MCP adapters.
CU-S01 through CU-S03 own trusted approval, input cleanup, private IPC, capture privacy, and audit controls.
No live desktop implementation or compatibility result follows from passing contract fixtures.
