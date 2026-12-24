# Backend Architecture and Quality Review Reference

Use these as **candidate patterns**, not prescriptive requirements. A system can combine multiple patterns (e.g., modular monolith + vertical slices + hexagonal adapters). Record only those relevant to the code inspected.

## Architecture catalog

| Pattern / style | What it looks like | Best fit / trade-off | What to verify |
| --- | --- | --- | --- |
| Simple / layered (N-tier) | Controllers/routes -> services -> repositories/data | Clear and cheap for straightforward business apps; may become tightly coupled | Route handlers remain thin, rules are centralized, service-to-data dependencies are deliberate, no layers bypassed without justification |
| MVC / conventional web application | Model, View, Controller concerns | Framework-native web apps | Domain logic not buried in controllers/views, model boundaries clear |
| Clean / Onion | Business core independent of framework/data-access details | Complex, testable domain logic; abstractions have cost | Dependency direction points inward; core has no ORM/http/vendor imports; ports exist where useful; composition root wires implementations |
| Hexagonal (Ports and Adapters) | Domain/application core with inbound/outbound ports and adapters | Multiple external integrations or changing infrastructure | Ports express business needs; adapter details do not leak inward; contracts/test seams are useful, not boilerplate |
| Vertical Slice / feature-first | Endpoint + use-case + validation + persistence grouped per feature | Fast iteration and feature ownership | Slices have clear ownership, avoid shared “misc” dumping grounds and duplicating key business rules |
| Modular monolith | One deployment, explicit bounded modules and interfaces | Often an effective scale/complexity compromise | Data ownership, cross-module dependency constraints, module APIs, avoidance of cyclic imports and direct cross-module table writes |
| Microservices | Independently deployed services with owned data/operations | Independent scaling, ownership, release needs | True service boundaries, avoid distributed monolith, handle failure, latency, contracts, retries, observability, consistency, costly operations |
| Event-driven / message-based | Events, queues/topics, async consumers | Decoupled workflows and background processing | At-least-once delivery, idempotency, retries, dead-letter queue, event evolution, monitoring, ordering assumptions |
| CQRS | Separate command and query models/paths | Divergent read/write needs at meaningful scale | Clear benefit; sync/consistency semantics, no needless complexity |
| Event sourcing | Event log as primary source of truth | Auditable complex domains with replay needs | Event versioning, snapshots, replays, migrations, projections, operational cost |
| Serverless / functions | Independent request/event-triggered functions | Spiky demand, managed operations | Cold starts, connection pooling, timeout limits, idempotency, shared state assumptions, observability |
| DDD tactical patterns | Aggregates, value objects, domain services, bounded contexts | High domain complexity | Invariants enforced, transaction boundaries aligned, domain concepts coherent, no cargo-cult layers |

Do not call an app “Clean Architecture” merely because folders are named `domain`, `application`, and `infrastructure`. Trace imports and runtime dependencies to verify. Do not assume feature folders guarantee strong module boundaries.

## Backend assessment checklist

### A. Contracts, correctness, APIs
- [ ] Validation at trust boundaries; request/response schemas and consistent error formats; status codes and content types correct.
- [ ] Authentication and **server-side** authorization enforce resource- and tenant-level access for every relevant operation; IDOR/BOLA scenarios.
- [ ] Pagination, filtering, sorting, limits, idempotency and stable API versioning appropriate to clients.
- [ ] Request timeouts, upstream deadlines and cancellation propagation; retry-safe operations; avoid retry storms.
- [ ] Validation rules and business invariants stay consistent across API, background jobs, and storage.
- [ ] Error handling neither swallows failures nor exposes internals; expected vs unexpected failures distinguished.
- [ ] API documentation/contract tests where cross-team/FE-BE integration warrants them.

### B. Data access and transactions
- [ ] Query shape, ORM eager/lazy loading and potential N+1 paths; inspect actual call loop and data access, don't infer by file count.
- [ ] Index candidates justified by predicates, sort, cardinality, and query plan; don't claim missing indexes without schema/plan evidence.
- [ ] Prevent `SELECT *`, unnecessary large result sets, unbounded list scans, excessive round trips, oversized payloads where demonstrably relevant.
- [ ] Explicit transaction scope; atomicity across related writes; optimistic locking or conflict strategy for concurrent updates.
- [ ] Connection pool sizing/lifecycle, limits, timeout handling, migrations, cleanup.
- [ ] Tenant isolation, soft-delete consistency, sensitive data handling, retention, backup/recovery assumptions.

### C. Runtime performance and scalability
- [ ] Sync blocking calls in async/event-loop request handlers; expensive CPU work on request thread; inappropriate concurrency patterns.
- [ ] Background work properly offloaded for long jobs, with worker limits and bounded queues.
- [ ] Streaming/chunking for large files or results; bounded memory and request sizes; O(n^2) algorithms on realistic inputs.
- [ ] Avoid repeated expensive serialization, remote calls, DB fetches, and unnecessary network hops.
- [ ] Caching justified with measured access patterns; key design, TTL, invalidation, stampede controls, privacy/tenant scope.
- [ ] Batch operations where meaningful; connection reuse; avoid excessive parallelism/resource exhaustion.
- [ ] Graceful shutdown and draining; configuration allows safe horizontal scaling if required.

### D. Reliability and distributed systems
- [ ] Explicit timeouts/deadlines and retries with backoff/jitter on safe operations; circuit breakers only where justified.
- [ ] Idempotent queue consumers, deduplication, poison-message strategy, DLQs, visibility-timeout behavior.
- [ ] Clear consistency model for external side effects; transactional outbox or equivalent only when the use case needs guaranteed delivery.
- [ ] Failure isolation and graceful degradation; fallback behavior avoids hiding persistent failures.
- [ ] Health/readiness/liveness semantics, deployment rollback, migrations safe for deploy ordering.

### E. Security and supply chain
- [ ] No SQL/command/template injection; safe file-path handling, SSRF safeguards, authentication, authorization, CSRF as applicable.
- [ ] Credentials and secrets outside source and logs; least privilege; safe cryptographic primitives and correct cookie/session handling.
- [ ] Rate limits, request/body size limits, upload validation, log redaction, data exposure controls.
- [ ] Dependency/update hygiene, pinned/reproducible builds, trusted external inputs, no untrusted shell scripts.
- [ ] Reference OWASP ASVS/secure code review guidelines for applicable threat models rather than asserting completeness.

### F. Structure, quality, operability
- [ ] Clear ownership of business rules; dependency direction, module cohesion, avoidance of cycles and highly coupled shared utilities.
- [ ] Interfaces abstract changing/external behavior rather than wrapping every class; avoid elaborate ceremony for simple code.
- [ ] Observability: structured logs, request/trace correlation, meaningful metrics, error reporting, privacy-safe diagnostics.
- [ ] Critical-path tests, unit/integration/contract boundaries, deterministic tests, failure and concurrency cases.
- [ ] Config validation, fail-fast startup, documented deployment, meaningful CI checks, no secret-dependent tests.

## How to verify architectural violations

1. Pick representative routes, async handlers, queue consumers and scheduled jobs.
2. Follow calls/imports from transport through business logic to persistence and external clients.
3. Record concrete `path:line` evidence for the dependency edge and its impact.
4. Trace ownership across features/modules, including database writes and shared schemas.
5. Distinguish preferred design from a defect; propose the smallest change that fixes an actual problem.
6. For performance claims, identify a representative workload and the exact metric/profiler/query plan needed to verify.

## Review pitfalls to avoid

- Calling all synchronous code slow or all async code fast.
- Treating microservices, CQRS, DDD, dependency injection, interfaces or caching as universal upgrades.
- Assuming N+1 queries or bad indexes without inspecting access patterns.
- Conflating deployment boundaries (microservices vs monolith) with code organization (layered vs vertical slices).
- Asserting horizontal scalability while ignoring session state and shared mutable state.
