# Architecture & Design

- [ ] **ARCH-01** — Component boundaries reflect cohesive responsibilities and actual business domains.
- [ ] **ARCH-02** — Dependency direction is intentional; domain logic does not depend unnecessarily on transport or infrastructure details.
- [ ] **ARCH-03** — There are no harmful circular dependencies between modules, services or packages.
- [ ] **ARCH-04** — Components expose explicit contracts rather than relying on hidden shared state or implementation details.
- [ ] **ARCH-05** — Abstractions and design patterns solve real problems rather than introducing unnecessary layers.
- [ ] **ARCH-06** — Service boundaries do not create excessive synchronous calls, distributed joins or a distributed monolith.
- [ ] **ARCH-07** — Data ownership, write authority and sources of truth are clear.
- [ ] **ARCH-08** — Changes to one component do not require unnecessary changes or synchronized deployments elsewhere.
- [ ] **ARCH-09** — Business invariants are enforced at the appropriate authoritative boundary, not duplicated inconsistently.
- [ ] **ARCH-10** — Cross-cutting concerns (auth, validation, telemetry) are implemented consistently without unnecessary duplication.
- [ ] **ARCH-11** — Failure domains and blast radius are understood; noncritical dependencies are not unnecessarily on critical paths.
- [ ] **ARCH-12** — Architecture is appropriate for current and anticipated scale; simpler alternatives have been considered.
- [ ] **ARCH-13** — Irreversible architectural decisions have documented rationale, constraints and tradeoffs.
- [ ] **ARCH-14** — Module and plugin extension points are explicit, versioned where needed and testable.
- [ ] **ARCH-15** — Interfaces are neither excessively broad nor fragmented into needless indirection.
