# Report Storage

## Required location

Use `<project root>/.agent-work/architecture-review/` for every report file. Resolve the root as described in `SKILL.md`. An app-scoped review still uses the project root, not the app or skill directory.

```text
ARCHITECTURE_REVIEW.md      # Current report
ARCHITECTURE_REVIEW-1.md    # First preserved report
ARCHITECTURE_REVIEW-2.md    # Next preserved report
```

Use positive integer suffixes like `TODO-X.md`. Preserve each complete previous report, not selected findings. Never delete archives automatically.

## Safety checks

1. Check the output directory, its path components, the current report, and existing archives.
2. If a path is a symlink or an unexpected file type, stop.
3. If a report or archive resolves outside the output directory, stop.
4. Use authorized file tools for publication.
5. If an edit fails or a safety check blocks publication, report the blocker.

Never bypass a refused edit with another tool. Never overwrite an archive. A publication failure must leave the previous current report and verified archives intact.

## Publication procedure

1. Prepare the complete new report before publication.
2. If no current report exists, create it without an archive.
3. Otherwise, capture the complete current report before any change.
4. Choose one more than the highest existing archive number, starting at 1.
5. After an interrupted publication, reuse the verified archive that matches the captured report.
6. Otherwise, create the chosen archive without overwriting an existing path.
7. If a name collision occurs, rescan the archive numbers.
8. Retry archive creation at most three times.
9. If contention continues, stop without replacing the current report.
10. Read back the archive to verify its bytes against the captured report.
11. If verification fails, stop without replacing the current report.
12. Recheck the current report against the captured version.
13. If another writer changed it, stop without overwriting that writer.
14. Add links to preserved reports in the new report.
15. Publish the new current report through the authorized edit mechanism.
16. Read back the current report to verify its content, metadata, evidence, and archive links.

On a first publication, steps 3–13 do not apply. Publication does not authorize changes to application files or Git state.

## Expected cases

| Case | Required result |
| --- | --- |
| No current report | Create `ARCHITECTURE_REVIEW.md` without an archive. |
| Current report, no archives | Preserve it as `ARCHITECTURE_REVIEW-1.md` before replacement. |
| Archives 1 and 3 exist | Use `ARCHITECTURE_REVIEW-4.md`. Do not fill gaps. |
| Archive write or verification fails | Keep the current report unchanged. Report the failure. |
| Interrupted after archive verification | Reuse the matching archive. Do not create a duplicate. |
| Another writer changes the current report | Stop without replacing the changed report. |
| A genuinely new review follows a completed review | Preserve the current report under the next archive number. |
