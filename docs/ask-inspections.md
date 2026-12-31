# Conservative PLAN command inspections

PLAN mode still requires tool enablement. It now admits only these exact bash-tool command strings as read-only inspections:

- `pwd`
- `git status --short`
- `git diff --stat`

The tool lowers each string to a fixed absolute executable and fixed arguments through the selected execution backend. It does not run these forms through a shell. `pwd` uses physical-directory output. Git status omits untracked files and submodules. Git diff reports statistics only.

Whitespace variants, extra arguments, quoting, substitutions, redirections, pipelines, compound commands, environment assignments, interpreters, build systems, package managers, aliases, and unknown forms remain denied in PLAN. The classifier does not attempt to prove arbitrary shell text safe. EXEC retains normal enabled-shell behavior for unknown forms.

Git inspections disable pagers, fsmonitor, hooks, external diff, textconv, submodule traversal, global/system configuration, and optional index locks. They use a cleared environment and private HOME. Host environment overrides are not forwarded. Output and execution retain the existing process supervisor, cancellation, process-group cleanup, and a ten-second maximum inspection deadline.

This does not grant access to another workspace, enable network, change the sandbox, or authorize a disabled tool. It is not a replacement for per-call approvals or a general command safety parser. Additional forms require explicit implementation, review, and regression tests.
