# Architecture Review for Pi and PiG

This manual-only skill reviews backend and frontend architecture. It reports evidence, risks, practical fixes, and design choices worth keeping. It does not change application code or run tests without permission.

## Reports

Every review saves `<project root>/.agent-work/architecture-review/ARCHITECTURE_REVIEW.md`. Older reports use `ARCHITECTURE_REVIEW-X.md` with positive integer suffixes. Chat contains a short summary and the report path.

The [report storage rules](references/report-storage.md) define archive numbering, verification, and recovery after interrupted publication. The [report template](references/report-template.md) defines metadata and report sections. Quick reviews use brief sections and at most five findings.

## Installation

pig-plugins bundles this skill under `skills/architecture-review/`. From the repository root, run `make install` to install the complete skill under `~/.pig/agent/skills/architecture-review/`.

For a manual installation:

1. Choose one skill location from the table below.
2. Before replacement, inspect any existing copy.
3. Preserve a backup outside skill discovery directories.
4. Copy the complete `architecture-review/` directory to the chosen location.
5. Reload or restart the host.

| Scope | Parent directory |
| --- | --- |
| PiG user | `~/.pig/agent/skills/` |
| Pi user | `~/.pi/agent/skills/` |
| Shared user | `~/.agents/skills/` |
| Trusted project | `.agents/skills/` |

Install one copy to avoid duplicate skill names.

## Invocation

```text
/skill:architecture-review
/skill:architecture-review scope=backend depth=deep
/skill:architecture-review scope=frontend focus=performance
/skill:architecture-review depth=quick path=apps/web
```

`disable-model-invocation: true` keeps this skill out of automatic selection. [SKILL.md](SKILL.md) defines the arguments and review procedure. Legacy `output=chat` and `output=file` arguments do not change the required report location.

The bundled references work offline. The external links below are optional background.

## References

- PiG skills: https://pi-in-go.dev/docs/latest/skills/
- Pi skills: https://pi-agent-docs.pages.dev/skills
- Microsoft common web app architectures: https://learn.microsoft.com/en-us/dotnet/architecture/modern-web-apps-azure/common-web-application-architectures
- AWS Hexagonal architecture: https://docs.aws.amazon.com/prescriptive-guidance/latest/hexagonal-architectures/introduction.html
- OWASP secure code review: https://cheatsheetseries.owasp.org/cheatsheets/Secure_Code_Review_Cheat_Sheet.html
- OWASP ASVS: https://asvs.owasp.org/
- Web Vitals: https://web.dev/articles/vitals
- React state structure: https://react.dev/learn/choosing-the-state-structure
