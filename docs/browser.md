# Browser automation

Browser automation is optional. It connects a browser to the agent through one adapter that the
host reviews first. Enable the `browser` tool, add a `browser` entry to the approved project
command file, and approve that file with its SHA-256.

## Contract

- One call is one session. The adapter starts, receives the reviewed commands in order, answers
  each one, and exits. A call cannot continue a previous session, and each call starts with a clean
  adapter profile, so one site cannot read another site's cookies.
- The adapter comes from the reviewed command family `browser`, in a trusted project command file.
  It runs inside the selected sandbox with the filtered environment. A model cannot supply a
  program, an argument, or a header of its own.
- Commands are a closed set: `navigate`, `read`, `screenshot`, `click`, `type`, `evaluate`, `wait`,
  and `close`. Upload and download are not offered. A field outside the reviewed set is refused.
- `evaluate` runs page code, so the tool is never read-only. ASK mode asks for approval and ACT mode
  runs it.

## Bounds

| Bound | Value |
| --- | --- |
| Commands per session | 1 to 16 |
| Adapter arguments | 32, each at most 1024 characters |
| URL | 2048 characters, scheme `http`, `https`, or `file` |
| Selector | 512 characters |
| Text and expression | 4096 characters |
| Wait | 10 000 milliseconds |
| Response line | 256 KiB |
| Time | 1 to 3 600 000 milliseconds |

## URL and host rules

A URL with credentials in the authority is refused. A scheme outside `http`, `https`, and `file` is
refused. A `file` URL is canonicalised, must not contain `..`, and must resolve inside the workspace
or one of the read-only reference roots. The adapter therefore cannot read a host path such as
`/etc/passwd` through a local page.

## Failure reporting

A response that is not valid JSON, a response without a status, a missing answer, an answer larger
than the bound, a deadline, and a cancellation all end the session with an error, and the adapter is
killed and reaped. A partial answer never becomes a successful result.

## Verification

`crates/spore-policy/tests/browser.rs` runs a fixture adapter through every reviewed command, and
covers a malformed answer, a silent adapter, an adapter that exits early, a cancelled session, a
local page inside the workspace, and the refusal of every unsupported command, URL, program, and
timeout. `crates/spore-harness/tests/browser.rs` covers an approved adapter, an unapproved adapter,
an unreviewed command, an unknown field, an untrusted configuration file, and an adapter that fails.

Not verified: a real browser engine. This build ships no real browser adapter, so page rendering,
real cookies, real redirects, downloads, uploads, screenshots of a live page, and a real browser
profile are unverified. A future real adapter must not add `--no-sandbox` on its own, because the
Bubblewrap namespace is the isolation boundary.

## Backend requirement

A browser adapter needs a sandbox. The `none` backend refuses `Operation::Browser` unless the
profile sets `allow_unsandboxed`. The refusal is visible and never falls back to another backend.
