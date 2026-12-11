# Data Processing & Pipelines

- [ ] **PIPE-01** — Data ingestion, transformation and output schemas are explicit and validated.
- [ ] **PIPE-02** — Large inputs are streamed or chunked with bounded memory and intermediate storage.
- [ ] **PIPE-03** — Batch sizes balance throughput, latency, memory, lock duration and failure recovery.
- [ ] **PIPE-04** — Partitioning and parallelism account for skew, hotspots and workload distribution.
- [ ] **PIPE-05** — Data extraction avoids repeated full scans and unnecessary transfers where incremental processing is correct.
- [ ] **PIPE-06** — Checkpoints, offsets and watermarks are durable and advance only after required state is committed.
- [ ] **PIPE-07** — Reprocessing and backfills are idempotent or otherwise preserve correct output semantics.
- [ ] **PIPE-08** — Late, missing, duplicate and out-of-order records are handled according to business rules.
- [ ] **PIPE-09** — Data quality checks detect unexpected nulls, duplicates, schema drift and reconciliation failures.
- [ ] **PIPE-10** — Partial batch failures have safe recovery, isolation and replay behavior.
- [ ] **PIPE-11** — Intermediate files and datasets have clear ownership, retention and cleanup policies.
- [ ] **PIPE-12** — Pipeline stages apply backpressure and bounded concurrency rather than accumulating unlimited work.
- [ ] **PIPE-13** — Data lineage and provenance are available where required for auditing and repair.
- [ ] **PIPE-14** — Throughput, freshness, lag, processing errors and per-stage resource use are observable.
- [ ] **PIPE-15** — Expensive joins, shuffles, sorts and serialization are profiled using representative cardinalities.
