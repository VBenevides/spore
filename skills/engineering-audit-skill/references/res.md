# Resource Management

- [ ] **RES-01** — CPU, memory, disk, network, connections, file descriptors and worker budgets are explicit where material.
- [ ] **RES-02** — Resources have clear ownership and deterministic cleanup or runtime-appropriate lifecycle management.
- [ ] **RES-03** — Resource acquisition and release are safe on exceptions, cancellation and partial initialization.
- [ ] **RES-04** — Pool sizes and queue capacities are coordinated across components and deployment replicas.
- [ ] **RES-05** — Long-lived timers, subscriptions, goroutines, tasks and listeners are cleaned up when no longer needed.
- [ ] **RES-06** — Temporary files, logs, caches and artifacts have appropriate quotas and retention.
- [ ] **RES-07** — Expensive initialization is reused when safe rather than repeated per request.
- [ ] **RES-08** — Resource limits prevent a single request, tenant or job from monopolizing shared capacity.
- [ ] **RES-09** — Cleanup, maintenance and compaction jobs are scheduled and bounded appropriately.
- [ ] **RES-10** — Container or process limits are aligned with runtime heap, thread and native allocation behavior.
- [ ] **RES-11** — Disk-full, descriptor exhaustion, memory pressure and saturation produce controlled behavior.
- [ ] **RES-12** — Resource utilization and saturation metrics are observable at the relevant granularity.
