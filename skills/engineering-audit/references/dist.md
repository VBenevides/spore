# Distributed Systems & Consistency

- [ ] **DIST-01** — Consistency requirements are defined per business operation; eventual consistency is not used for invariants that require atomicity.
- [ ] **DIST-02** — Failure behavior is explicit for network partitions, leader changes, replica lag and unavailable dependencies.
- [ ] **DIST-03** — Idempotency keys have appropriate scope, payload binding, atomic persistence and retention windows.
- [ ] **DIST-04** — Duplicate events and out-of-order updates cannot corrupt authoritative state.
- [ ] **DIST-05** — Cross-system writes have suitable atomic handoff, reconciliation, compensation or recovery semantics.
- [ ] **DIST-06** — Outbox/inbox, saga or other patterns are used only where their guarantees solve a concrete problem.
- [ ] **DIST-07** — Exactly-once claims are scoped to the actual boundary; end-to-end side effects are independently considered.
- [ ] **DIST-08** — Distributed locks and leases have correct ownership, expiration, renewal and fencing where needed.
- [ ] **DIST-09** — Clock skew and wall-clock changes do not break correctness; monotonic time is used for elapsed deadlines where available.
- [ ] **DIST-10** — Version conflicts, stale writes and optimistic concurrency failures have explicit handling.
- [ ] **DIST-11** — Partial failure, split brain and uncertain commit outcomes are accounted for.
- [ ] **DIST-12** — Routing and partitioning preserve required locality while avoiding avoidable hotspots.
- [ ] **DIST-13** — Cross-shard operations and rebalancing have defined consistency and availability implications.
- [ ] **DIST-14** — Reconciliation detects and repairs divergent state without duplicate or unsafe side effects.
- [ ] **DIST-15** — Multi-tenant isolation covers data, capacity, keys and coordination state.
