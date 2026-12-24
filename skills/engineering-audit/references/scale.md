# Scalability & Capacity

- [ ] **SCALE-01** — Traffic, data volume, growth, burstiness and workload distributions are measured or explicitly assumed.
- [ ] **SCALE-02** — Capacity estimates distinguish average, peak, sustained throughput and concurrent work.
- [ ] **SCALE-03** — Scaling bottlenecks are identified end to end, not only at the application tier.
- [ ] **SCALE-04** — Horizontal scaling does not rely on unsafe per-process state or singleton assumptions.
- [ ] **SCALE-05** — Autoscaling signals reflect the actual bottleneck and account for startup delay and downstream limits.
- [ ] **SCALE-06** — Database, queue, cache, API and external dependency capacities are evaluated jointly.
- [ ] **SCALE-07** — Fan-out and retry amplification are included in load and capacity estimates.
- [ ] **SCALE-08** — Hot tenants, keys, partitions and uneven request distributions are considered.
- [ ] **SCALE-09** — Bounded concurrency, fairness and admission control protect shared capacity under spikes.
- [ ] **SCALE-10** — Batch sizes and processing windows meet throughput, latency and recovery objectives.
- [ ] **SCALE-11** — Sharding, replication and partitioning are justified rather than introduced prematurely.
- [ ] **SCALE-12** — Scale-in drains work and preserves ownership and availability requirements.
- [ ] **SCALE-13** — Load tests include representative data sizes, skew, bursts, cold starts and prolonged load where relevant.
- [ ] **SCALE-14** — Capacity headroom and bottleneck migration are tracked; adding replicas is not assumed to improve every workload.
