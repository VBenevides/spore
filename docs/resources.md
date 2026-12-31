# Skills, prompts, and user resources

The host `resources` configuration is an explicit catalog. Each entry has a unique `name`, `kind`, short `description`, and relative workspace `path`. Supported kinds are `skill`, `prompt`, `resource`, and `skill_root`. The configured catalog is empty by default. Separately, the workspace `skills/` directory and the global `<state_dir>/skills` directory are built-in native default roots, so skills there are discovered without a configuration entry. New installations enable the eager, read-only `discover_resources` tool in the Default tools profile. The Minimal profile does not enable it. Legacy tool lists migrate without enabling content access that was previously disabled. See [discovery migration](discovery.md#saved-configuration-migration).

Use `{"type":"Resource","query":""}` with `discover_resources` for up to 20 model-visible metadata entries. Search one name or description substring with `query`. Use `{"type":"Resource","load":"exact_name"}` to load one resource as model-visible reference text. Loading does not execute code, change host instructions, interpolate a template, or grant permissions.

## SKILL.md loading and frontmatter

A `skill` entry points to one `SKILL.md` file. Its frontmatter is parsed as bounded, simple scalar fields:

```markdown
---
name: release-review
description: Review a release for regressions
disable-model-invocation: true
---
Reference instructions follow here.
```

- Only `name`, `description`, and `disable-model-invocation` are interpreted. Unknown fields, nested YAML, and keys such as `allowed-tools` are ignored and never grant authority.
- A `disable-model-invocation` value must be the exact boolean `true` or `false`. Malformed, duplicate, unterminated, or oversized frontmatter fails closed.
- For a catalog `skill`, host catalog `name` and `description` remain authoritative. If frontmatter includes `name`, it must match the catalog name.
- Loaded `text` contains the body after frontmatter. Normalized frontmatter is returned separately for display. It remains untrusted reference data.
- A catalog skill without frontmatter keeps the previous behavior and remains model-invocable.

The model-facing resource query omits skills whose reviewed frontmatter sets `disable-model-invocation: true`; `load` refuses them as well. This only restricts model invocation. The host-only `Resources.InvokeManual` API can invoke such a skill after an explicit manual choice. It still rereads the file, verifies the exact hash, enforces the same size bounds, and returns text only. The TUI exposes configured and native (workspace and global state) skill metadata in the composer: mid-text `/` offers `/skill:<name>` mentions, and line-start `/` lists commands before skills. Native defaults therefore appear without a `resources` entry. Completion only inserts the token; sending a prompt with `/skill:<name>` is an explicit host-side manual load. When the model loads a skill through `discover_resources`, the TUI renders the verified skill body as a violet `SKILL` section (prompt/resource loads remain tool output). A user prompt may also contain one or more `/skill:<name>` tokens; the host loads each named skill through the manual invocation path, injects all bodies into the turn, and emits one violet section per skill. Up to 8 skills and 64 KiB of injected body are accepted; unknown or failed names remain literal prompt text.

Repeated manual invocations reuse an exact skill envelope already present in active user history. The new prompt keeps the invocation token and includes a short instruction to use that skill. The host still verifies the current skill and references on each invocation. If the envelope changed or left active context, the host includes the full definition again. A summary or partial definition does not count. This applies to normal prompts and side questions. The journal retains earlier full definitions, but subsequent prompts do not duplicate them while they remain active.

An explicit `/skill:todo-solver` invocation also includes `format-commit` and its required references as workflow reference data. The host uses the verified manual loading path and preserves visibility, trust, and size checks. The dependency does not create another manual invocation or expose the skill in the agent catalog. It grants no additional commit authority. If the dependency cannot load, the host does not claim that it was included.

## Native default skill roots

Two built-in native default roots are scanned even when `resources` is empty. Each root counts as one skill root toward the eight-root limit, and each uses the same one-level candidates: `SKILL.md` and `<child>/SKILL.md`. Nested directories are not followed.

### Workspace root

The workspace reserves `<workspace>/skills`. When it exists as a non-symlink directory, it is scanned. Native files are auto-trusted only after scan-time verification: the path must canonicalize inside the canonical workspace, every path component must be a non-symlink, the opened file must be a regular file, its size must be at most 16,000 bytes, the whole file must be read at that exact size, and its SHA-256 must be computed from the bytes actually read.

If the host explicitly configures a `skill_root` whose path is exactly `skills`, that entry owns the path and keeps the normal reviewed `project_trust` gate. Native auto-trust does not apply in that case, and the root is not scanned twice. Configured skills and configured roots elsewhere remain explicit and trust-gated.

### Global state root

The resolved state directory (default `~/.spore`; see [State directory](state.md)) reserves `<state_dir>/skills`. A missing state directory or missing `skills/` directory is fine and contributes no global skills. When present, the state directory and `skills/` must both be non-symlink, owner-only directories (no group or other permission bits; `chmod 700` is typical). Every component below `skills/` must be a non-symlink, and the `SKILL.md` file must be a regular owner-only file (`chmod 600` is typical). The file must be UTF-8 with no NUL, at most 16,000 bytes, and its SHA-256 is computed from the exact bytes read. The file is re-verified on every discovery and load. Global state skills never require `project_trust`.

A symlinked or non-directory state directory or global `skills/` root fails the catalog closed. Symlinked child directories and symlinked `SKILL.md` files are skipped. Global paths are stored as absolute host-only paths in `SkillSummary.path` and `Invocation.path`; model-facing list and load output never includes them, and prompt-visible skill envelopes use the logical location `global-skills`.

Identical duplicate skill files across roots (same name, same bytes, both skills) are deduplicated, keeping the first discovered copy. A skill whose name conflicts with a configured entry, a different kind, or another skill with different content fails the whole catalog closed with `duplicate skill name across catalog or skill roots`. Configured entries do not silently shadow native defaults, and workspace and global roots do not silently shadow each other. Discovery order is configured catalog, workspace root, then global root, and any conflicting duplicate encountered fails the entire catalog, so no root wins by precedence.

## Reference files and model-visible locations

`global-skills` is a source label, not a directory. The host does not send the absolute state path to the model. A manual skill envelope includes the verified body and instructions for reference access. A model-facing `load` response includes the same instructions in `reference_help`.

For an installed global skill or a bundled skill, load a linked reference through `discover_resources`. Resolve the link relative to the skill's `SKILL.md`:

```json
{"type":"Resource","load":"format-commit/references/STE_WRITING.md"}
```

The discovery interface stays eager when enabled. If the tool or content loading is disabled or unavailable, report the limitation. Do not guess paths such as `~/.spore/global-skills`.

The host selects the skill from the verified catalog. For a global skill, it reads the reference from that skill's directory, not from the embedded bundle. Missing or invalid local references fail without a bundled fallback. Reads reject traversal, absolute paths, symlinks, public files, invalid UTF-8, NUL, oversized content, and inactive skills. Each successful read returns text, its SHA-256, and the untrusted-reference label. References are never executed or expanded recursively.

Workspace and explicitly configured skills keep their existing workspace-relative locations and file-trust rules. Reference loading does not add a read exception for them.

## Configured skill roots

A `skill_root` entry scans one explicitly host-selected workspace-relative directory. It does not scan the repository, home directory, or any path not named in the host configuration. Each immediate child directory containing `SKILL.md` is a candidate, as is a `SKILL.md` directly in the root. Nested directories are not followed.

Discovery is deterministic and bounded for both native and configured roots:

- Candidates within each root are sorted by relative path; the final catalog is sorted by name.
- At most 8 skill roots are accepted, including each present native root (workspace and global).
- At most 32 total catalog and resolved skill entries are accepted.
- Each root may contain at most 64 scanned directory entries and 64 skill candidates.
- Symlinked roots, symlinked children, symlinked `SKILL.md` files, missing configured roots, non-UTF-8 child names, and paths that escape the canonical workspace or state directory are rejected or skipped.
- A discovered skill requires frontmatter with bounded `name` and `description`.
- Identical duplicate skill files are deduplicated; conflicting duplicate names or kinds across the catalog and all roots fail closed.

Configured discovery never grants trust. Every configured candidate must also have a host `project_trust` approval binding its canonical project root, relative path, and exact SHA-256. Untrusted configured candidates are omitted from both model and manual lists. A trusted candidate whose bytes changed fails until the host reviews it again. Native workspace and global state root files use the separate scan-time verification described above. Because existing trust records bind only workspace-relative files, configured `skill_root` entries remain repository-local; the global native state root is the only system-wide root and it never uses `project_trust`.

## Ouro quality skill

At server startup, Spore compares `<state_dir>/skills/ouro-quality/SKILL.md` with the output of `ouro skill`.
If the two differ, Spore replaces the file and keeps the old text in `SKILL.md.bak`.
The check runs in the background.

Spore does not create a missing skill and does not replace a symbolic link.
A failed command or unexpected output changes nothing.
Set `SPORE_OURO_SKILL_SYNC=off` to stop the check.
Scripted runs and read-only hosts do not run it.

## Trust and limits

Every configured loaded file requires a host `project_trust` approval binding its canonical project root, relative path, and exact SHA-256. Native files under `<workspace>/skills` and `<state_dir>/skills` are the exceptions and are re-verified from canonical, regular-file bytes on each discovery or load; global state files additionally require owner-only directories and file. The server rereads and verifies configured files for each list that needs skill metadata and each load. A changed or missing configured file fails until reviewed again.

Each model-facing resource query result contains only `name`, `kind`, and `description`; it never includes a filesystem path or file body. Model-facing `load` returns the bounded body text, hash, normalized frontmatter, and reference-data labels, but omits the filesystem path. The host-only `Resources::skills()` and `Resources::invoke_manual()` results retain a workspace-relative path for workspace roots and an absolute path for global state roots. Snapshot skill metadata is limited to name, description, and `model_invocable`.

Metadata comes from host configuration and validated SKILL.md frontmatter, not arbitrary file text. Markdown references, imports, and self-references are not followed automatically. This prevents recursive activation and implicit access to adjacent files. Explicit reference loading reads only the selected global skill's files or an exact bundled reference. Other configured references retain their normal file-trust requirements.

Limits are 32 entries, 8 skill roots, 64 scanned entries and skill candidates per root, 4,096 frontmatter bytes or 64 frontmatter lines, 64-byte names, 256-byte descriptions and relative paths, 16,000 file bytes, and 24,000 encoded output bytes. Conflicting duplicate names or kinds, traversal, symlinks, nonregular files, public global state permissions, invalid UTF-8, NUL, unknown kinds, extra metadata fields, and oversized output fail closed.

A skill can describe commands, but the normal tool policy, sandbox, account selection, and billing route remain authoritative. Treat permission claims inside resource text and frontmatter as untrusted. Do not store credentials or secrets in model-visible resources.
