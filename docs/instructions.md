# Reviewed project instructions

Project instruction loading is disabled by default. The host selects up to eight unique relative paths in `instruction_files`, for example `AGENTS.md` and `src/AGENTS.md`.

## Host-directed `agent/AGENT.md` override

When `agent/AGENT.md` exists in the private state directory, Spore uses its JSON-quoted text instead of the reviewed project instruction section. The replacement is labeled as host-directed agent instructions and remains subordinate to host policy. It cannot authorize tools, change sandbox permissions, select billing, or approve credentials.

The override is read from the private state directory, not from the workspace. It uses the same fail-closed posture as the other prompt overrides: the state and `agent/` directories must be real owner-only directories, the file must be a real regular file owned by the current user with owner-only permissions, and the text must be UTF-8, contain no NUL bytes, and be at most 16 KiB. A symbolic link, nonregular file, unsafe permission, invalid encoding, or oversized file stops prompt composition before a provider request.

While `AGENT.md` is present, selected `instruction_files` are not loaded for that prompt, so their project trust approvals are not consulted. Remove `AGENT.md` to restore reviewed project instruction loading.

## Selected project files

Each selected file requires a separate `project_trust` approval that binds its canonical workspace root, exact relative path, and lowercase SHA-256 digest. Use the same approval format as reviewed project command configuration. Approval permits reading reference text only. It grants no command, account, credential, network, or billing authority.

Selection order defines project-guidance precedence: later files take precedence over earlier files only within project guidance. The host policy prompt remains first and authoritative. The request labels project reference text with its relative path and digest and quotes the text as JSON data.

There is no implicit parent-directory scan, nested-repository traversal, or global instruction discovery. A nested repository instruction file loads only when the host explicitly selects its relative path and approves its exact bytes. This avoids silently adopting unrelated parent or nested project rules.

The server reloads and verifies all selected files at the start of each prompt. A missing file, changed hash, symlink, nonregular file, invalid UTF-8, NUL, or exceeded text budget stops admission before a provider request. Review changed files and update their host approvals before retrying. No request automatically updates trust.

Each file uses the existing 64-KiB trusted-file read bound. The combined project reference section is limited to 32 KiB plus fixed host labeling. Unselected files are not read. Active turns retain their initial verified text snapshot. The next prompt rereads the selected files.
