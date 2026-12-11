# Asynchronous Processing & Messaging

- [ ] **ASYNC-01** — Queue or background processing is justified by latency, durability or decoupling requirements.
- [ ] **ASYNC-02** — Queues and in-process channels have bounded capacity or explicit durable-backlog policies.
- [ ] **ASYNC-03** — Producer flow control and consumer backpressure prevent unbounded memory or downstream overload.
- [ ] **ASYNC-04** — Worker concurrency and prefetch limits are configurable and aligned with dependency capacity.
- [ ] **ASYNC-05** — Delivery guarantees are explicit; consumers tolerate duplicate delivery where applicable.
- [ ] **ASYNC-06** — Acknowledgment or offset commits occur only after the required processing state is durably established.
- [ ] **ASYNC-07** — Retries use bounded attempts, backoff, jitter and correct failure classification.
- [ ] **ASYNC-08** — Poison messages have a controlled quarantine or dead-letter workflow with alerting and safe replay.
- [ ] **ASYNC-09** — Visibility timeouts, leases and heartbeats match processing duration and ownership semantics.
- [ ] **ASYNC-10** — Ordering is enforced only where required, using appropriate partitioning or sequencing.
- [ ] **ASYNC-11** — Message schemas support compatibility, versioning and size limits.
- [ ] **ASYNC-12** — Queue lag, oldest-message age, processing rate, failure rate and backlog growth are monitored.
- [ ] **ASYNC-13** — Graceful shutdown stops intake and safely drains, cancels or requeues in-flight work.
- [ ] **ASYNC-14** — Scheduled jobs handle overlap, missed executions, clock/time-zone issues and multi-instance duplication.
- [ ] **ASYNC-15** — Batch consumers balance throughput, fairness, partial failure and recovery complexity.
- [ ] **ASYNC-16** — Durable handoff between database state and emitted events is ensured where the business invariant requires it.
