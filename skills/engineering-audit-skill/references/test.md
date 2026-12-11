# Testing & Validation

- [ ] **TEST-01** — Tests cover core business invariants, not only happy-path implementation details.
- [ ] **TEST-02** — Unit, integration and end-to-end tests are selected according to risk and boundaries.
- [ ] **TEST-03** — Critical database queries, transaction semantics and migrations are tested against a representative engine.
- [ ] **TEST-04** — Concurrency, duplicate requests, out-of-order messages and retry behavior are tested where applicable.
- [ ] **TEST-05** — Timeouts, cancellations, partial failures and dependency outages have explicit tests.
- [ ] **TEST-06** — Boundary inputs include empty, maximum, malformed, duplicate and adversarial cases.
- [ ] **TEST-07** — Tests are isolated, reproducible and do not depend on uncontrolled wall-clock timing or shared state.
- [ ] **TEST-08** — Property-based, fuzz or model-based testing is considered for complex invariants and parsers.
- [ ] **TEST-09** — Performance benchmarks use representative sizes, distributions, warm/cold states and repeatable measurement methods.
- [ ] **TEST-10** — Regression tests measure critical query counts, allocation growth or latency budgets where stable and useful.
- [ ] **TEST-11** — Long-running or soak tests detect leaks, backlog growth and gradual degradation where relevant.
- [ ] **TEST-12** — Contract tests cover external integrations and compatibility during version changes.
- [ ] **TEST-13** — Test doubles do not hide behavior that is critical to correctness or performance.
- [ ] **TEST-14** — CI detects meaningful failures and flaky tests are investigated rather than routinely ignored.
- [ ] **TEST-15** — Coverage gaps are evaluated by risk; a high line-coverage percentage is not treated as proof of correctness.
