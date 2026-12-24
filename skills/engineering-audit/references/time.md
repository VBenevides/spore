# Time Complexity & CPU Efficiency

- [ ] **TIME-01** — Time complexity of critical functions is expressed in terms of actual input dimensions and cardinalities.
- [ ] **TIME-02** — Worst-case and expected complexity are distinguished for workload-sensitive algorithms.
- [ ] **TIME-03** — Quadratic or worse algorithms on potentially large inputs are justified or replaced with suitable alternatives.
- [ ] **TIME-04** — Nested loops, repeated scans and repeated lookups do not create avoidable multiplicative work.
- [ ] **TIME-05** — Data structures suit operation patterns (lookup, insertion, ordering, iteration, range queries).
- [ ] **TIME-06** — Repeated sorting, filtering, parsing, hashing or serialization of unchanged data is avoided when beneficial.
- [ ] **TIME-07** — Expensive computation is not repeated per request, row or loop iteration unnecessarily.
- [ ] **TIME-08** — Search, matching and deduplication use appropriate algorithms instead of repeated linear membership scans.
- [ ] **TIME-09** — Regular expressions and parsers avoid pathological worst-case behavior on untrusted input.
- [ ] **TIME-10** — Recursion is bounded and does not risk excessive depth or redundant recomputation.
- [ ] **TIME-11** — Loops terminate correctly and support cancellation for expensive work where needed.
- [ ] **TIME-12** — Early exit, lazy evaluation and short-circuiting avoid unnecessary work where semantically safe.
- [ ] **TIME-13** — Bulk or vectorized operations are considered when profiling shows per-item overhead dominates.
- [ ] **TIME-14** — CPU-heavy work is not placed on latency-sensitive event loops or request threads without justification.
- [ ] **TIME-15** — Hot paths are profiled under representative workloads before complex micro-optimizations are recommended.
