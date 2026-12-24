# API Design & Contracts

- [ ] **API-01** — Endpoints and operations have clear contracts, ownership and error semantics.
- [ ] **API-02** — Request and response schemas are validated; invalid input produces predictable errors.
- [ ] **API-03** — Pagination, filtering, sorting and bulk operations have appropriate bounds.
- [ ] **API-04** — API designs avoid unnecessary client/server round trips and chatty interactions.
- [ ] **API-05** — Over-fetching, under-fetching and response field exposure are minimized where material.
- [ ] **API-06** — Mutating operations have suitable idempotency and duplicate-submission behavior.
- [ ] **API-07** — HTTP methods, status codes, caching and conditional request semantics are used correctly where applicable.
- [ ] **API-08** — Breaking changes are managed through compatible evolution or explicit versioning.
- [ ] **API-09** — API limits cover body size, query complexity, nesting, batch size and concurrency as appropriate.
- [ ] **API-10** — Rate limits and quotas account for identity, tenant, cost and expensive operations where needed.
- [ ] **API-11** — Authorization is checked for each protected object/action rather than only at route entry.
- [ ] **API-12** — Long-running operations use synchronous or asynchronous contracts appropriate to the expected latency.
- [ ] **API-13** — Error responses expose safe actionable information and stable machine-readable codes where needed.
- [ ] **API-14** — Cancellation, deadlines, streaming, partial success and resumability are defined when relevant.
- [ ] **API-15** — Client retry and timeout behavior is documented alongside server guarantees.
