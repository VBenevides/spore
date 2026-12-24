# Concurrency & Parallelism

- [ ] **CONC-01** — Shared mutable state is thread-safe or confined to an appropriate execution context.
- [ ] **CONC-02** — Check-then-act and read-modify-write operations are atomic where required.
- [ ] **CONC-03** — Race conditions, lost updates, duplicate execution and stale reads are investigated on critical paths.
- [ ] **CONC-04** — Locks have appropriate granularity, consistent ordering, ownership and release semantics.
- [ ] **CONC-05** — Deadlock, livelock, starvation and priority inversion risks are addressed where relevant.
- [ ] **CONC-06** — Thread, task, goroutine and process creation is bounded by workload and resource limits.
- [ ] **CONC-07** — Concurrency limits reflect downstream capacity rather than only available CPU.
- [ ] **CONC-08** — Independent work can execute concurrently when latency benefits justify the additional load.
- [ ] **CONC-09** — CPU-bound parallelism matches runtime behavior, cores, memory bandwidth and workload characteristics.
- [ ] **CONC-10** — Blocking operations do not unintentionally block event loops or cooperative schedulers.
- [ ] **CONC-11** — Cancellation and deadlines propagate through child tasks; abandoned work does not keep consuming resources.
- [ ] **CONC-12** — Task failures are observed; exceptions are not lost in detached tasks or futures.
- [ ] **CONC-13** — Concurrent access to the same resource preserves ordering, fairness and consistency requirements.
- [ ] **CONC-14** — Duplicate concurrent work is coalesced when appropriate without cross-user leakage or incorrect cancellation.
- [ ] **CONC-15** — Concurrency tests exercise interleavings, saturation, failure and shutdown behavior.
