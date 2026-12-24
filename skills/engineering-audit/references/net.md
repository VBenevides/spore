# Networking & I/O

- [ ] **NET-01** — Outbound clients reuse connections or sessions where appropriate instead of recreating them per operation.
- [ ] **NET-02** — Connection, TLS handshake, read, write and overall request deadlines are appropriately configured.
- [ ] **NET-03** — Connection pools, sockets and outstanding I/O are bounded.
- [ ] **NET-04** — Unnecessary sequential remote requests are batched or parallelized only when safe and beneficial.
- [ ] **NET-05** — Duplicate remote calls, redundant DNS/TLS setup and unnecessary redirects are avoided where material.
- [ ] **NET-06** — Payload size, response projection, compression and serialization costs are appropriate for the workload.
- [ ] **NET-07** — Large uploads/downloads and streaming responses use bounded buffers and backpressure.
- [ ] **NET-08** — Partial reads, writes, interrupted streams and truncated responses are handled correctly.
- [ ] **NET-09** — File descriptors, response bodies, sockets and temporary files are closed or cleaned up on failures.
- [ ] **NET-10** — Disk access patterns, fsync/durability requirements, temporary storage and seek amplification are considered.
- [ ] **NET-11** — Cross-region or cross-zone calls and network latency are understood for critical paths.
- [ ] **NET-12** — External API rate limits, quotas and throttling signals are respected.
- [ ] **NET-13** — Network failures do not produce unbounded reconnects or retry storms.
- [ ] **NET-14** — DNS, TLS verification, certificates and connection lifetime are handled correctly.
- [ ] **NET-15** — Remote calls are traced and their dependency latency and error budget contributions are measured where possible.
