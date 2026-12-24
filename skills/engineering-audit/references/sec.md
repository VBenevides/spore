# Security & Privacy

- [ ] **SEC-01** — Authentication and session management use established, appropriate mechanisms.
- [ ] **SEC-02** — Authorization is enforced server-side for each resource, action and tenant boundary.
- [ ] **SEC-03** — Least privilege applies to service identities, database accounts, infrastructure and tool execution.
- [ ] **SEC-04** — Secrets are not hardcoded, committed, logged, exposed to clients or passed unnecessarily to child processes.
- [ ] **SEC-05** — Untrusted inputs cannot cause SQL, command, template, path or other injection through unsafe interpolation.
- [ ] **SEC-06** — File access, uploads and archive extraction defend against traversal, unsafe links and oversized inputs.
- [ ] **SEC-07** — Outbound requests are protected against SSRF where destinations can be influenced by untrusted input.
- [ ] **SEC-08** — Browser-facing surfaces address XSS, CSRF, CORS and cookie security where applicable.
- [ ] **SEC-09** — Cryptography uses maintained libraries, correct key management and appropriate protocols rather than custom primitives.
- [ ] **SEC-10** — Sensitive data is encrypted where required; TLS verification is not bypassed without a safe, explicit context.
- [ ] **SEC-11** — Logs, telemetry, errors, backups and traces minimize or redact sensitive data.
- [ ] **SEC-12** — Rate limits, request size limits and resource controls mitigate application-level denial of service.
- [ ] **SEC-13** — Dependency vulnerabilities and supply-chain risks are assessed with reliable, current evidence when available.
- [ ] **SEC-14** — Untrusted deserialization, dynamic code loading and execution boundaries are controlled.
- [ ] **SEC-15** — Tenant, user and environment isolation is maintained through caches, storage, queues and authorization.
- [ ] **SEC-16** — Audit trails, data retention, consent and deletion mechanisms meet applicable requirements.
- [ ] **SEC-17** — Security-sensitive failures are fail-closed where appropriate and do not leak internals or credentials.
- [ ] **SEC-18** — Debug endpoints, admin interfaces and development settings are not unintentionally exposed in production.
