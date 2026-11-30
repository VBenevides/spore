# Architecture Review

## Usage

/skill:architecture-review [scope=all|backend|frontend] [depth=quick|standard|deep] [focus=architecture|performance|security|reliability|maintainability|all] [path=<relative-path>]

Example: /skill:architecture-review scope=frontend depth=quick path=apps/web

## Arguments and inputs

- Defaults: scope=all, depth=standard, focus=all, current repository.
- Optional input: requirements, concerns, representative flows, and review limits.
- The path argument limits source coverage, not the report location.
- Tests, application execution, and network checks require separate permission.

## Expected outputs

- Current report: .agent-work/architecture-review/ARCHITECTURE_REVIEW.md under the reviewed project root.
- Older reports: ARCHITECTURE_REVIEW-X.md in the same directory.
- The report includes evidence, priorities, recommendations, UTC/Git metadata, checks, and limitations.
- Quick reviews have at most five findings.
- Application code stays unchanged. Chat contains a short summary and the report path.
