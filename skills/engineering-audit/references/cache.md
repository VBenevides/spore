# Caching

- [ ] **CACHE-01** — Caching is justified by measured or expected reuse, latency, throughput or cost benefits.
- [ ] **CACHE-02** — Cache keys include all relevant parameters, identity/tenant boundaries and version context.
- [ ] **CACHE-03** — TTL, invalidation and staleness semantics match the underlying data's correctness requirements.
- [ ] **CACHE-04** — Cache capacity and eviction policies are bounded and appropriate for the working set.
- [ ] **CACHE-05** — Cache hits, misses, evictions, latency and memory are observable.
- [ ] **CACHE-06** — Cache-aside, write-through, write-around or write-back behavior is explicitly chosen when relevant.
- [ ] **CACHE-07** — Cache stampedes are mitigated with appropriate coalescing, jitter, refresh or admission strategies.
- [ ] **CACHE-08** — Hot keys and uneven load do not overload individual cache partitions or application instances.
- [ ] **CACHE-09** — Negative caching is safe and bounded; transient failures are not cached as permanent absence.
- [ ] **CACHE-10** — Serialization, compression and cache value size do not cost more than the avoided work.
- [ ] **CACHE-11** — Cache failures degrade safely without turning into an uncontrolled origin or database traffic surge.
- [ ] **CACHE-12** — Stale data is served only where the domain permits it; sensitive or permission-dependent data is isolated.
- [ ] **CACHE-13** — Local and distributed cache coherence requirements are defined; caches are not assumed to be authoritative unless explicitly designed so.
- [ ] **CACHE-14** — Cold starts, invalidation storms and cache warming behavior are considered.
