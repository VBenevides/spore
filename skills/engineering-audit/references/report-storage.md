# Report storage

## Location and filename

Use `<project root>/.agent-work/enginnering-audit/` for every report.
Keep the directory spelling exactly. App-scoped audits still use the project root.
Use actual UTC completion time with this filename pattern:

```text
YYYY-mm-dd-XXh-yym-ENGINEERING-AUDIT-REPORT.md
2026-12-01-09h-05m-ENGINEERING-AUDIT-REPORT.md
```

Obtain the timestamp with `date -u +%Y-%m-%d-%Hh-%Mm` or an equivalent trusted clock.
Record full UTC start and completion times inside the report.
If the clock is unavailable, report the blocker. Do not invent a timestamp.
Each completed audit creates one new immutable report. There is no replaceable current report or numbered archive.
Preserve existing reports, including reports from the former review skills. Do not migrate or delete them automatically.

## Auxiliary files

Keep timestamped final reports at the `.agent-work/enginnering-audit/` root.
Put intermediate and auxiliary files in subfolders of that root:

| Subfolder | Contents |
| --- | --- |
| `inventory/` | File inventories, flow maps, coverage ledgers, checklist matrices, and scope snapshots. |
| `checkpoints/` | Compact pass checkpoints and resume notes. |
| `results/` | Logs, raw tool output, test results, measurements, scan output, reproduction sources, and generated evidence. |
| `history/` | Superseded auxiliary files that must remain. |

Do not place auxiliary files beside the final reports. Create each subfolder only when needed.
Auxiliary writes use the same path safety rules as report publication.

## Publication procedure

1. Resolve the project root as described in the skill.
2. Inspect `.agent-work`, the output directory, and their path components before creating report files.
3. Reject symlinks and unexpected file types. Stop if the resolved destination escapes the project root.
4. Prepare the complete report before publication. Remove placeholders and sanitize evidence.
5. Obtain the actual UTC completion timestamp and construct the exact filename.
6. Check that the destination does not exist, including a dangling symlink.
7. If the name already exists, stop publication and report a same-minute collision. Keep the existing report unchanged.
8. Use an authorized create-without-overwrite mechanism. A preliminary existence check alone does not prevent concurrent replacement.
9. If the available tools cannot guarantee no replacement, report the limitation. Do not silently use an overwriting writer.
10. If another writer wins the race, stop and preserve its report. Do not invent a future timestamp or add an undocumented suffix.
11. Read back the saved report. Verify its complete content, metadata, evidence, and destination.
12. Return the verified report path with a short summary. If publication or verification fails, state the failure directly.

A later retry can use a newly observed UTC minute. Do not busy-wait or repeatedly replay a failed write.
Never bypass a refused edit or write with another tool. Report publication grants no application or Git mutation authority.
Do not overwrite a partial file after interrupted publication. Report it as incomplete and preserve it for inspection.

## Expected cases

| Case | Result |
| --- | --- |
| First audit | Create a new timestamped report. |
| Later audit in a different UTC minute | Create another report and preserve earlier files. |
| Same-minute name collision or concurrent writer | Stop without overwrite and report the collision. |
| Symlink, nonregular destination, or escaped path | Stop before publication. |
| Missing clock, denied write, or unavailable exclusive creation | Report the blocker without claiming publication. |
| Read-back mismatch or interrupted publication | Preserve evidence and report incomplete or unverified publication. |
| Root outside Git | Use the selected project directory and record unavailable Git metadata. |
