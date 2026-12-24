# Reliability & Resilience

- [ ] **REL-01** — All dependency calls have bounded deadlines that fit the end-to-end latency budget.
- [ ] **REL-02** — Retries are restricted to suitable failures and safe operations; exponential backoff, jitter and maximum attempts are enforced.
- [ ] **REL-03** — Retry budgets include nested client, proxy, queue and service retry layers.
- [ ] **REL-04** — Circuit breakers or equivalent load-shedding mechanisms are considered for persistent dependency failures.
- [ ] **REL-05** — Bulkheads and concurrency caps prevent one dependency or workload from exhausting shared resources.
- [ ] **REL-06** — Overload returns controlled errors or applies admission control rather than allowing unbounded degradation.
- [ ] **REL-07** — Fallbacks are correct, observable and do not silently violate business invariants.
- [ ] **REL-08** — Single points of failure are identified and evaluated against availability and recovery objectives.
- [ ] **REL-09** — Graceful degradation preserves essential functionality where possible.
- [ ] **REL-10** — Error paths clean up resources and retain enough context for diagnosis.
- [ ] **REL-11** — Shutdown, cancellation, restart and crash recovery preserve required state and invariants.
- [ ] **REL-12** — Health checks distinguish liveness, readiness and dependency health appropriately.
- [ ] **REL-13** — Backup, restoration, failover and recovery procedures are exercised to the required RPO/RTO.
- [ ] **REL-14** — Timeout-after-commit and ambiguous outcomes have safe recovery semantics.
- [ ] **REL-15** — Failure injection or equivalent tests cover critical dependency outages and resource exhaustion where appropriate.
