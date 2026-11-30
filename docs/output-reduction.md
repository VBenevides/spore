# Recoverable command output

The bash tool accepts optional `reduce_output: true`. The default is false. Reduction is eligible only for one simple cargo invocation: `cargo`, an optional `+toolchain` token, then `test`, `build`, `check`, or `clippy`, followed by whitespace-separated argument tokens. Every token must be non-empty ASCII alphanumeric text or one of `-_.:/=+,@`. Pipelines, redirections, separators, substitutions, quotes, globs, comments, environment prefixes, extra whitespace, tabs, and newlines make the command ineligible. Ineligible commands remain byte-for-byte unchanged. Reduction never changes execution, arguments, exit status, authorization, or the command grammar.

Reduction runs only after a successful, complete result of at most 60,000 bytes combined stdout and stderr. It also requires at least one recognized line and must save more than 256 bytes of stdout; smaller savings leave the result unchanged to avoid losing context for no benefit.

For a `test` command, the reducer removes only exact `test NAME ... ok` lines with a conservative ASCII test-name grammar, including the rustdoc form `test src/lib.rs - example (line 4) ... ok`. For all supported commands it removes exact cargo status lines indented by two to four spaces that begin with `Adding`, `Blocking`, `Checking`, `Compiling`, `Documenting`, `Downloaded`, `Downloading`, `Fresh`, `Locking`, `Removing`, `Updating`, or `Waiting`.

Only stdout is rewritten. All stderr is preserved, including cargo progress that cargo itself writes to stderr, so a build may show no reduction even when this option is enabled. Summaries, `Finished` and `Running` lines, warnings, errors, failed test lines, source snippets, unknown or ambiguous lines, and every non-matching stdout line are also preserved. Failed or truncated results remain unchanged.

Before replacing visible stdout, the server saves the original bounded result as JSON in an owner-only temporary directory. The capture has mode 0600 and its directory has mode 0700. The reduced result contains the absolute host recovery path. Read that JSON file on the server host to inspect the original stdout, stderr, and exit status. The path is not workspace access or model execution authority.

Captures can contain sensitive command output. They are retained until removed on the host; they are not cleaned up automatically. Do not copy them to shared logs. Remove the capture directory when it is no longer required. A removed capture is unavailable and cannot be recreated without another command execution. Do not automatically rerun a command to recover a missing capture.

If capture creation fails, the tool keeps the original result and adds an observable reduction warning. It does not turn a successful command into a retryable command failure. On platforms without verified Unix capture permissions, reduction fails closed and raw output remains visible.
