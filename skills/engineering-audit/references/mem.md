# Space & Memory Complexity

- [ ] **MEM-01** — Peak auxiliary and total memory complexity are understood for critical operations.
- [ ] **MEM-02** — Large datasets are streamed, paginated or processed in bounded chunks where appropriate.
- [ ] **MEM-03** — Collections, caches, queues, buffers and maps have appropriate size or lifecycle limits.
- [ ] **MEM-04** — Memory consumption scales safely with input size, concurrency and fan-out.
- [ ] **MEM-05** — Unnecessary full copies, deep clones, intermediate collections and repeated materialization are avoided.
- [ ] **MEM-06** — Serialization and decompression do not create unexpectedly large temporary allocations.
- [ ] **MEM-07** — Long-lived references, closures, listeners and caches do not retain objects indefinitely.
- [ ] **MEM-08** — File or response contents are not read fully into memory without an appropriate size bound.
- [ ] **MEM-09** — Resource ownership and object lifetimes are clear; cycles or manual allocations are handled safely for the runtime.
- [ ] **MEM-10** — Buffer and object reuse is justified by profiling and does not cause aliasing or data leakage.
- [ ] **MEM-11** — Memory-mapped files, native allocations and GPU allocations are included in memory budgets if applicable.
- [ ] **MEM-12** — Recursion, stack allocations and task-local state cannot exceed reasonable limits under supported inputs.
- [ ] **MEM-13** — Memory growth under repeated requests, jobs or sessions is tested or observable.
- [ ] **MEM-14** — GC pressure, allocation rates, fragmentation and high-water marks are investigated when relevant.
- [ ] **MEM-15** — Memory limits, overload handling and recovery behavior are defined for out-of-memory scenarios.
