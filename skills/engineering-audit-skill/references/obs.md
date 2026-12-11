# Observability

- [ ] **OBS-01** — Structured logs capture useful context, severity and stable event identifiers.
- [ ] **OBS-02** — Request, trace, job and message correlation IDs propagate across relevant boundaries.
- [ ] **OBS-03** — Metrics cover request rate, errors, latency distributions and resource saturation.
- [ ] **OBS-04** — Database, queue, cache and external dependency health and latency are observable.
- [ ] **OBS-05** — Business-level success and failure metrics expose silent correctness problems.
- [ ] **OBS-06** — Histograms and percentiles are aggregated correctly; averages do not hide tail latency.
- [ ] **OBS-07** — Metric labels and trace attributes avoid unbounded cardinality and sensitive data.
- [ ] **OBS-08** — Log verbosity, sampling and retention are bounded and do not dominate application performance.
- [ ] **OBS-09** — Errors retain stack traces or cause chains where useful and safe.
- [ ] **OBS-10** — Distributed tracing identifies critical paths, fan-out, retries and dependency delays where appropriate.
- [ ] **OBS-11** — Alerts correspond to user impact or actionable saturation and avoid excessive noise.
- [ ] **OBS-12** — Telemetry pipeline failures do not block critical application work unnecessarily.
- [ ] **OBS-13** — SLOs, SLIs and error budgets are defined where required by operational goals.
- [ ] **OBS-14** — Audit events are distinct from ordinary debugging logs when integrity or compliance requires it.
