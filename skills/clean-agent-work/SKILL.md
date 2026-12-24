---
name: clean-agent-work
description: "Clean and organize .agent-work. Use only after explicit user invocation. Remove obsolete scratch and archive clutter that must stay."
disable-model-invocation: true
---

# Clean Agent Work

Activation gate: Execute this skill only after an explicit user invocation of `/skill:clean-agent-work` or an expressly authorized handoff from an already-authorized workflow. Loading, mentions, recommendations, and task relevance do not authorize cleanup. The invocation authorizes deletion only inside the project `.agent-work/` directory.

## Required output writing

Apply `ste-writing` to cleanup notes, archive manifests, and summaries.
Read [references/STE_WRITING.md](references/STE_WRITING.md) before writing. The bundled rules work offline.
Use strict mode for instructions and safety text. Use STE-flavored mode for explanatory output.
Preserve paths, commands, hashes, and measured sizes unchanged.

## Scope and safety

- Operate only inside `<project root>/.agent-work/`. Resolve the project root before any deletion.
- Never follow a symlink outside `.agent-work/`. Stop on a path escape or an unexpected file type.
- Never delete, move, or edit tracked files. Check `git ls-files -- .agent-work` first. Preserve each tracked path and report it.
- Never touch source code, project documentation, installed skills, Git history, or paths outside `.agent-work/`.
- Do not print secret values. Delete clearly disposable secret scratch files without showing their contents.
- Do not use `git clean`, `git reset`, or unverified wildcards at the `.agent-work` root. Verify each exact path before removal.
- Never delete an active checkpoint, current deliverable, TODO with open items, or an artifact that active work references.
- Move an unclear item to the archive instead of deleting it.
- Never overwrite an existing path during a move.

## Directory layout

Keep final deliverables at the root of their owning skill directory, such as `.agent-work/todo-planner/TODO.md` or an audit report.
Store auxiliary artifacts under the owning skill directory in these subfolders:

| Folder | Contents |
| --- | --- |
| `inventory/` | Inventories, flow maps, coverage tables, ledgers, manifests, and source lists. |
| `checkpoints/` | Progress checkpoints, resume notes, and compact state for unfinished work. |
| `results/` | Logs, test output, measurements, scan results, raw evidence, and reproduction artifacts. |
| `history/` | Archived completed-item files and superseded plans or outputs that must remain. |

Use `.agent-work/archive/YYYY-mm-dd/` for clutter that you cannot safely delete.
Preserve the original relative path under that date folder.
If a destination exists, choose a numeric suffix instead of replacing it.
Create a subfolder only when at least one item moves into it.

## Workflow

1. **Inventory.** Measure every top-level file and directory under `.agent-work/`.
   Record size, modification date, file count, and apparent owner.
   Read manifests, README files, checkpoints, and active plans only as needed.
   Identify current deliverables, open work, and paths referenced by active documents or scripts.
2. **Classify.** Assign each candidate to keep, delete, organize, or archive.
   Keep current deliverables, current checkpoints, coverage ledgers, generators, and curate reference summaries.
   Delete items only when they are clearly disposable and unreferenced.
   Delete generated binaries, build output, old logs, caches such as `__pycache__` and `.pyc`, stale lock files, temporary probe directories, staged snapshots, duplicated downloaded source trees, superseded chunk caches, and empty directories.
   Do not delete historical reports or open TODOs merely because they are old.
3. **Delete safely.** Remove exact verified paths with ordinary file operations.
   Resolve each path and confirm that it remains inside `.agent-work/`.
   Skip tracked paths, symlinks that escape the root, and referenced active artifacts.
   Do not run a broad recursive removal on a directory that contains kept files.
4. **Organize.** Move misfiled auxiliaries into the matching subfolder of their owning skill.
   Put inventories and coverage files in `inventory/`, progress notes in `checkpoints/`, raw output in `results/`, and archives in `history/`.
   For `todo-planner`, move legacy `TODO-X.md` archives beside the active TODO file into `history/`. Update links in the active TODO only after each move succeeds.
   If ownership or value is unclear, move the item to `.agent-work/archive/YYYY-mm-dd/` with its relative path intact.
5. **Verify.** Measure `.agent-work/` again and calculate the space reclaimed.
   Confirm that `git status --short` shows no tracked changes.
   Confirm that kept deliverables, open items, and referenced paths remain readable.
   Check active TODO links after an archive move.
6. **Report.** State the size before and after cleanup.
   List deleted categories, moved paths, archived paths, and important kept files.
   Name skipped tracked paths and unresolved choices that need the user.

## Final check

- Confirm that every deleted path was inside `.agent-work/` and was not tracked.
- Confirm that no active deliverable, open TODO, current checkpoint, or referenced artifact was lost.
- Confirm that auxiliary files use the standard subfolders or the dated archive.
- Confirm that the response reports space reclaimed and all material moves.
