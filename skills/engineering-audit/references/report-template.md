# Engineering audit report template

Use the [storage rules](report-storage.md) for the exact timestamped destination.
Fill fields with observed facts or an unavailable reason. Remove instructional placeholders before publication.
Keep quick reports brief. Do not repeat each finding across multiple tables and narratives.
Include every selected focus in coverage, even when it has no confirmed findings.
Mark unselected sections out of scope, not PASS. Record deferred checks separately.

```markdown
# Engineering Audit Report

## Metadata
- Project root and inspected paths:
- Focus, scope, and depth:
- Started (UTC):
- Completed (UTC):
- Report path: .agent-work/enginnering-audit/YYYY-mm-dd-XXh-yym-ENGINEERING-AUDIT-REPORT.md
- Full commit:
- Branch or Detached HEAD:
- Working tree and relevant uncommitted changes:
- Revision drift during review:
- Connectivity and advisory freshness:

## Executive summary
State the point-in-time assessment, top risks, and highest-value next action.
Separate confirmed problems from hypotheses. Include grounded strengths when available.
Give counts by checklist status within the inspected sample, not a repository-wide quality score.

## Coverage and component map
Describe components, ownership, trust boundaries, entry points, and representative flows.
Record sample selection, inspected files, exclusions, and omitted paths.
List selected sections, deferred sections, and checks requiring runtime evidence.

## Architecture assessment (when selected)
| Dimension | Observed pattern / status | Evidence | Fit and tradeoff |
| --- | --- | --- | --- |

Assess deployment, dependencies, communication, data, rendering, and state separately.
Use Present, Partial, Not present, or Not applicable for patterns. Missing evidence is unknown.
Summarize backend and frontend boundaries where relevant. Do not require a preferred architectural pattern.

## Operation inventory (when relevant)
Record normal and costly paths with symbolic counts and measured/configured/assumed inputs.
Include concurrency, retries, complexity, peak memory, and dependency amplification.
Otherwise explain why a detailed inventory is not needed for this focus.

## Prioritized findings
### F-001 — Finding title
- Checklist IDs and category: defect / risk / optimization / material unknown
- Severity (P0–P3), confidence, and rationale:
- Location (path:line or exact path and symbol):
- Observed behavior and root cause:
- Evidence and applicable assumptions:
- Preconditions, reach, frequency, and impact:
- Smallest sound recommendation and tradeoffs:
- Verification plan and expected result:
- Effort (S/M/L) and regression risk:

## Verification results
| Check / command / inspection | Passed / Failed / Not run / Proposed | Evidence and limitation |
| --- | --- | --- |

## Checklist coverage matrix
| Section / checklist IDs | PASS / FAIL / UNKNOWN / N/A / Deferred / Out of scope | Evidence, sample, or reason |
| --- | --- | --- |

## Prioritized action plan
Separate immediate fixes, high-value improvements, optional experiments, and deferred decisions.
If remediation was separately authorized, record implemented changes and actual validation.
Distinguish remaining findings from resolved findings and retain their evidence.

## Limitations and references
Record missing workload requirements, unavailable tools, runtime gaps, and residual risks.
List code evidence and bundled guidance actually inspected.
For optional online sources, record actual UTC access dates or Not accessed (offline).
```

## Finding and measurement rules

- Create finding blocks only for actual findings. A review with no findings is valid, not proof of safety.
- Keep stable finding IDs when comparing reports. Combine duplicate causes across checklist categories.
- Explain security impact through prerequisites, affected assets, and likelihood. Do not fabricate numerical risk scores.
- Label performance claims Measured or Hypothesis — not measured. Do not infer verified speedups from source appearance.
- For measurements, record workload, input cardinality, concurrency, environment, command, baseline, repetitions, units, and variability.
- Without a safe baseline, record the limitation and a reproducible future experiment.
- Separate source inspection from executed tests. Retain failed checks and unavailable advisory-freshness limits.
- Include only sanitized evidence. Do not run exploits or risky demonstrations without authorization.
- Do not invent findings, measurements, test passes, source access dates, timestamps, or revision metadata.
