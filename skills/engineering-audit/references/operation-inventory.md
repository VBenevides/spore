# Operation inventory

Use this inventory for selected critical or costly paths in performance and capacity reviews.
For other focuses, state why detailed counting is unnecessary. List omitted entry points instead of generalizing silently.

| Entry point / path | Calls per operation | DB statements (R/W) | DB transactions | DB round trips | Cache R/W | External calls | Queue ops | Disk I/O | CPU complexity | Peak memory | Concurrency / fan-out |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Illustrative GET /items?limit=N | workload-dependent | 1+N / 0 | ORM-dependent | usually 1+N or more | 0 / 0 | 0 | 0 | unknown | O(N) plus serialization | O(N) | sequential |

The example is illustrative, not a finding about the reviewed code.
Count statements, transactions, and network round trips separately. Include transaction-control commands where material.
Pipelining and batching can change round trips without changing statement counts.
Express counts using input dimensions N, M, batch size B, replicas R, and concurrency C.
Include normal, retry, error, cold-cache, and high-cardinality cases where relevant.

Evaluate duplicate removal, combined reads, prefetching, bounded writes, deferred work, safe parallelism, and smaller payloads.
Consider atomicity, isolation, lock duration, cardinality, request size, and partial failures before grouping operations.
Do not group independent operations into a transaction merely to reduce transaction count.

## Useful estimates

Label inputs measured, configured, or assumed. Keep estimates separate from measurements.

- Peak dependency demand ≈ peak ingress rate × calls per operation × expected attempts. Include downstream path probability when applicable.
- Potential DB connections ≈ sum of maximum instances × processes per instance × per-process pool ceiling, including overflow, plus reserved/admin connections.
- Approximate in-flight work = arrival rate × mean time in system for a stable system. Little's Law is not a peak guarantee.
- Batch count = ceil(N/B). Include nested fan-out and retries when estimating maximum dependency demand.
- Peak memory includes live objects, buffers, serialization copies, caches, native allocations, and concurrent in-flight work.
- Backlog drain time ≈ backlog / (processing rate − arrival rate), only when capacity exceeds arrivals and rates remain reasonably stable.

Prefer measured high-water marks where available. Explain correctness and resource tradeoffs in before/after estimates.
