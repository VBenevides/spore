# Architecture Review Report Template

Follow the [report storage rules](report-storage.md) for the output path and numbered archives.

Keep the metadata fields and heading order below. Omit sections that do not apply to the scope. Replace placeholders with evidence or a specific unavailable reason.

For quick reviews, use brief sections and at most five findings. Do not repeat each finding in multiple tables or narratives. Keep evidence, impact, action, validation, and limitations.

# Architecture Review — <repository / scoped app>

**Scope:** <backend|frontend|all> · **Depth:** <quick|standard|deep> · **Focus:** <...>
**Project root:** <resolved repository root, or scoped directory outside Git>
**Review started (UTC):** <YYYY-MM-DDTHH:MM:SSZ>
**Review completed (UTC):** <YYYY-MM-DDTHH:MM:SSZ>
**Commit:** <full hash, or unavailable with reason>
**Branch:** <name, Detached HEAD, or unavailable with reason>
**Working tree:** <clean/dirty, relevant changes, and whether uncommitted files were included>
**Checkout changes during review:** <None, or changed metadata and affected conclusions>
**Report:** `.agent-work/architecture-review/ARCHITECTURE_REVIEW.md`
**Previous reports:** <relative links to preserved ARCHITECTURE_REVIEW-X.md files, or None>
**Coverage:** <modules/routes inspected, sample selection, excluded folders>
**Verification:** <inspection only | tools actually run | tests specifically authorized and run>

## 1. Executive summary

- **Overall:** <fit for purpose / workable with material issues / high-risk, with one caveat>
- **Top risks:** <up to 3 concrete outcomes>
- **Highest-value next action:** <the smallest useful action>
- **What is working well:** <at least one grounded positive if evidence exists>

## 2. Architecture assessment

| Dimension | Observed pattern | Evidence (`path:line`) | Fit | Correctly applied? | Recommendation |
| --- | --- | --- | --- | --- | --- |
| Deployment topology | ... | ... | ... | ... | ... |
| Backend organization / dependencies | ... | ... | ... | ... | ... |
| Frontend organization / rendering / state | ... | ... | ... | ... | ... |
| Communication / data | ... | ... | ... | ... | ... |

Describe only relevant patterns and alternatives. For each pattern, record `Present`, `Partial`, `Not present`, or `Not applicable`. If evidence is missing, report `unknown`. Do not list the entire architecture catalog.

### Important architecture boundaries

Trace a representative request or UI flow. Identify useful boundaries and dependencies that cause problems.

## 3. Backend assessment (if applicable)

Summarize architecture fit, data access, APIs, runtime risks, security, tests, and operations. Keep detailed issues in the findings section.

## 4. Frontend assessment (if applicable)

Summarize architecture fit, components, state, data flow, performance, security, accessibility, and tests. Keep detailed issues in the findings section.

## 5. Prioritized findings

| ID | Priority | Confidence | Area | Finding | Evidence (`path:line`) | Impact | Effort |
| --- | --- | --- | --- | --- | --- | --- | --- |
| F-01 | P1 | Confirmed/Likely/Needs measurement | BE/FE/Cross | ... | ... | ... | S/M/L |

Use the table as an index when the report has several findings. Otherwise, use only the entries below.

**F-01 — <short title>**
- **Priority / confidence:** <P0–P3, Confirmed/Likely/Needs measurement>
- **Evidence:** `path/to/file.ext:42-58` and the related code path.
- **Behavior / root cause:** <observed behavior and cause, not a style preference>
- **Impact:** <consequence, affected conditions, and known magnitude>
- **Recommendation:** <smallest practical fix and any important trade-off>
- **Validation:** <a test or measurement that can confirm the defect and fix>
- **Effort / risk:** <S/M/L, regression risk, migration needs>

## 6. Recommended roadmap

| Horizon | Actions | Why now / dependencies |
| --- | --- | --- |
| Quick wins | ... | ... |
| Near-term | ... | ... |
| Strategic / optional | ... or `No major refactor recommended` | ... |

## 7. Strengths to preserve

Identify design choices that already work. Cite inspected code that supports each claim.

## 8. Unverified areas and caveats

- Assumptions and missing requirements.
- Paths or services outside the review coverage.
- Performance hypotheses that need measurements.
- Security areas that need a separate audit.

## 9. Checks performed

Record file searches, source inspections, and authorized commands that actually ran. Use `Performed`, `Failed`, `Not run`, or `Proposed` for each check. Explain unavailable checks and sources you did not access.

---

**Review quality bar:** If no material findings remain, say so. Do not invent changes to fill the report.
