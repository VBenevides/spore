# Verification record

This page separates what has real evidence from what has not. A PTY capture is not a visual check. A fixture server is not a real language server. A fixture account is not a live login. Counts are dated results from the stated command and environment; they are not line-coverage claims. The current-tree result is final for the settled tree at its stated date, while older counts remain distinct historical baselines.

Run the offline matrix with:

```text
python -B tests/verification.py
```

The script runs the harness checks and the acceptance suite for each installed backend. It prints every unavailable check with the environment that the check needs.

The dated reference results below are historical. They do not establish the status of the current harness.

## Release preparation checks

The release preparation checks used local tools and fixtures. They did not install dependencies or call live providers.

| Check | Result |
| --- | --- |
| Tagged `go vet ./...` through `make test-go` | Passed |
| Tagged race suite through `make test-go` | All packages passed, with the sandbox package verified by a focused rerun after a fixture-path fix |
| `make build` | Passed, both Linux x86-64 product binaries are statically linked and report version `0.1.5` |
| `pytest -q tests scripts/test_generate_greeting.py benchmarks/pig_spore/tests benchmarks/tests` | 206 tests and 62 subtests passed |
| Browser-helper `npm test` | 7 tests passed |
| `golangci-lint run --build-tags=grammar_subset,grammar_subset_bash --timeout=10m` | Passed with 0 issues |
| `python3 -B tests/acceptance.py --backend none` | 7 tests passed |
| `python3 -B tests/acceptance.py --backend bubblewrap` | 7 tests passed |

The initial race run failed three advanced language-server tests because one shared helper still used the removed fixture path.
After the correction, `CGO_ENABLED=1 go test -tags grammar_subset,grammar_subset_bash -race ./internal/sandbox` passed.
Only the affected package reran. The other packages passed in the initial run.

The system interpreter lacked the `pytest` module. The installed `pytest` executable ran the suite without a dependency download.
The complete Ouro profile, Sonar, and CodeQL did not rerun during release preparation.
External oracle helpers, live services, graphical checks, and other platform checks remain outside this verification.

## Prior recorded harness quality run

Ouro complete-stage run `346-quality` checked the harness before release preparation.
All 34 executed checks passed. The full profile remained `BLOCKED`, with 44 required blocks and 28 advisory warnings.
Reference-tree and mutation checks were not run. The user accepted completion for the executed scope, not a full-profile pass.

The Sonar report recorded 0 bugs, 0 vulnerabilities, and 0 security hotspots. It reported 748 nonblocking code smells.
The scanner confirmed report upload, `ANALYSIS SUCCESSFUL`, and `EXECUTION SUCCESS`.

Local evidence remains in `.ouro/runs/346-quality/`: `result.json`, `quality-report.json`, and `sonarqube-report.md`.
These reports describe the source state of that run. They do not verify later changes or this documentation update.

## Historical implementation validation

Final whole-workspace validation passed on 2026-11-21 on the settled tree:

- `cargo fmt --all -- --check`: pass.
- `cargo clippy --workspace --all-targets --all-features --locked --offline -- -D warnings`: pass with 0 warnings.
- `cargo test --workspace --all-features --locked --offline --no-fail-fast`: pass with 580 passed, 0 failed, 1 ignored across 181 suites (exit 0). Log: `/tmp/opencode/spore-user-tests-final.log`.
- `cargo build --workspace --all-features --locked --offline`: pass.

The one ignored test is the manual `spore-tools` performance benchmark. The earlier 444-test baseline, the intermediate provisional 470-test run, the earlier 481-test settled run, and the 580-test record are historical counts; none is the current-tree result. A later recorded result was **1210 passed, 0 failed, 1 ignored across 215 suites**, with fmt, clippy, and build clean.

Focused checks on the settled tree: MCP HTTP 10/10 `mcp::http` unit tests and 3/3 `tests/mcp.rs` integration tests; skill resources 10/10; web fallback 24/24; tool-output 12/12; context recovery 7/7; discovery 3/3; questions 5/5; server branching 3/3; provider quota 14/14; skill sections 7/7; harness accounts 2/2. User-test-focused suites: `completion` 42, `usage` 13, `skills` 10, `trailing_commands` 8, `settings_checks` 6, `model_add` 5, `fallback` 4, `interaction_render` 4, `commands` 28, `footer` 27, `prompt` 11, `state` 9, `model_catalog` 7, `resources` 27. These are narrow slices of the whole-workspace total, not additional tests. NET-01, NET-02, EXT-01, and TOOL-10 remain partial for the reasons below.

Bounded MCP Streamable HTTP is implemented and tested offline. It passes whole-workspace validation, but no live external endpoint or OAuth-style lifecycle has been verified, and deliberately unsupported elements remain. NET-01 remains partial. This record does not claim live integration coverage or a complete whole-SPEC implementation.

Provider quota windows are implemented for Codex, Claude, and OpenCode Go with fixed HTTPS endpoints, redirects disabled, a five-second timeout, and a 64 KiB response cap. Offline fixtures cover each response shape and failure mode. A local live check against the stored Codex and OpenCode Go accounts returned real windows without printing credentials; Claude remains fixture-verified only. An expired OAuth token or an endpoint that rejects the stored credential degrades that account to `-` rather than inventing a value.

## Ouro advisory gate (2026-12-18)

Ouro 0.2.0 prepared the managed advisory database with `cargo audit ... fetch`. Cargo-audit 0.23 removed that subcommand. Ouro also ran each crate audit in its component directory without `--file`, so the audit could not find the workspace `Cargo.lock`.

The local Ouro build now uses `cargo audit ... update-db` and adds the nearest `Cargo.lock` with `--file`. A fresh archive of commit `decf6e88d61c982d671fed89bd980b71e193d60f` passed the complete reference-tree dependency audit with the patched binary:

```text
OURO_BIN=/home/wdtg/Projects/ouro/dist/ouro
$OURO_BIN quality --root "$PWD" --stage complete --item rust-dependency-audit --json
status=PASS, advisory warnings=0
```

The patch lives in the local Ouro checkout and is not part of this repository. A machine that uses an unpatched Ouro 0.2.0 binary must apply the same two changes before it can run this gate without a manual advisory database.

## Mutation testing policy (2026-12-18)

Mutation testing is optional. The repository does not install `cargo-mutants` or `mutmut`. Ouro keeps the mutation gates enabled as advisory checks, so they report `not_applicable` and do not run. This is not a local exclusion and it does not mark the gates as passed.

Use these rules before the project makes any mutation gate required:

1. Install the tool in the Ouro tool cache or on `PATH`.
2. Select a bounded target, starting with `spore-policy` guard tests.
3. Measure wall time, CPU, and peak memory for three runs.
4. Set the timeout above the measured p95 with headroom.
5. Require a clean test run before each mutation run.
6. Keep the gate required only after it is stable across ten runs.

A surviving mutant must fail the gate and name the mutant. A timeout must stop the run and report the limit. The run must not leave source changes.

## User-test remediation (2026-11-21-15h00)

Source: `.agent-work/user-tests/2026-11-21-15h00_user_tests.md`. Final run:
580 passed, 0 failed, 1 ignored across 181 suites (exit 0), log
`/tmp/opencode/spore-user-tests-final.log`. The ignored test is the manual
`spore-tools` performance benchmark.

| # | Report item | Result |
| --- | --- | --- |
| 1 | Icon disappears on resize or fullscreen toggle | implemented and tested |
| 2 | Greeter should appear at the start of page 1 | implemented and tested |
| 3 | Mouse-interactable menus and UI | PARTIAL: picker click-to-select and wheel implemented/tested; completion, header, composer, questions, and agent-panel clicks remain pending |
| 4 | Settings menu closer to Oh My Pi with Spore theming | implemented and tested |
| 5 | Composer green line stays at line start on resize | implemented and tested |
| 6 | Input follows all pig-plugins commands, skills, and keybinds | PARTIAL: command surface, help, hotkeys, session/mode status, and usage are implemented; skills integration and full keybind parity are pending |
| 7 | EDIT/WRITE on existing zero-byte files | implemented and tested (`empty_file` 8) |
| 8 | Tool performance with SIMD and caching | implemented with measured uncached optimization; SIMD not adopted. Manual benchmark is the one ignored test |
| 9 | View and modify the default prompt | implemented and tested (`prompt` 9, `prompt_cli` 7) |
| 10 | Default Linux folder `~/.spore` | implemented and tested (`state` 9, `state_dir` 6) |
| 11 | Command autofill expands like opencode v2 | implemented and tested (`completion` 9) |
| 12 | Provider/model selection closer to pi | PARTIAL: selection is implemented and tested; advanced provider details and filtering are pending |
| 13 | Include usage | implemented and tested; usage and footer rows are covered |

Do not claim all 13 items complete. Item 3 is PARTIAL: picker click-to-select and wheel implemented/tested; completion, header, composer, questions, and agent-panel clicks remain pending, and item 6
and item 12 retain the explicit gaps above.

## Targeted review fixes (2026-11-21)

| Area | Fix | Focused evidence |
| --- | --- | --- |
| MCP HTTP cleanup and admission | Cleanup `DELETE` targets the final admitted same-origin redirect endpoint with redirects disabled. Endpoint admission rejects userinfo, a query, or a fragment. Session identity changes fail closed and clean up the original session; errors and cancellation still attempt bounded cleanup. | `cleanup_delete_targets_final_same_origin_redirect_endpoint`, `url_admission_rejects_private_credentialed_and_cross_origin_redirects`, `session_identity_change_fails_closed_and_terminates_original_session` |
| Web failure classification | Recoverable transport, protocol, and content-type failures fall through; policy, credential, and cancellation failures stop the chain. | `recoverable_content_type_failure_falls_through_but_policy_and_cancel_stop`, `policy_denial_is_terminal_even_after_provider_failure`, `cancellation_stops_without_trying_the_next_provider` |
| Web hosted session cleanup | Bounded best-effort `DELETE` against the fixed same-origin endpoint, never a server-supplied URL, without changing the search result. | `hosted_mcp_honors_initialize_session_notification_call_and_cleanup` |
| Web protocol strictness | JSON-RPC `jsonrpc` must be exactly `"2.0"`. `isError` must be absent or boolean; a non-boolean value fails closed instead of being treated as success. | `jsonrpc_version_must_be_exactly_two_point_zero`, `non_boolean_is_error_is_rejected_instead_of_failing_open` |
| Search credentials | Only `PARALLEL_API_KEY` (Parallel) and `EXA_API_KEY` (Exa) are consulted, and both are optional. Hosted providers are anonymous by default and always tried in the fixed order; keys add auth headers and may raise limits. Empty or whitespace-only keys are treated as absent, while non-empty invalid keys fail closed. Model/account credentials are never reused. | `anonymous_hosted_providers_are_tried_in_order_and_can_fall_through`, `configured_hosted_providers_keep_the_fixed_order`, `empty_search_credentials_are_treated_as_absent`, `credentials_use_service_specific_headers_without_debug_exposure` |
| Skill resources | Tests cover symlinked roots, children, and `SKILL.md` files, non-UTF-8 child names, and root/candidate/catalog limits. Sorting is documented as relative path within a root, then name for the final catalog. | `symlinked_skill_roots_fail_closed_even_when_trusted`, `symlinked_children_and_skill_files_are_skipped_even_when_trusted`, `non_utf8_child_names_are_never_discovered`, `root_scan_and_candidate_limits_fail_closed`, `skill_root_and_total_catalog_limits_fail_closed` |

## Verified with evidence

| Check | Method | Evidence |
| --- | --- | --- |
| Reference settled-tree tests | `cargo test --workspace --all-features --locked --offline --no-fail-fast` | 580 passed, 0 failed, 1 ignored across 181 suites (exit 0). Final settled-tree run: 2026-11-21, `/tmp/opencode/spore-user-tests-final.log`. The ignored test is the manual `spore-tools` performance benchmark. This is a test count, not line coverage. |
| Reference historical baseline tests | `cargo test --workspace --all-features --locked --offline` | 444 tests pass with no ignored tests. Dated baseline: 2026-11-21, `/tmp/opencode/spore-baseline-tests.log`. Distinct historical count, not a current-tree guarantee. |
| Reference intermediate provisional tests | `cargo test --workspace --all-features --locked --offline --no-fail-fast` | 470 passed. Provisional count from the same date, superseded first by the 481-test settled run and now by the 580-test run. Not a current-tree claim. |
| Reference earlier settled run | `cargo test --workspace --all-features --locked --offline --no-fail-fast` | 481 passed, 0 failed, 0 ignored across 169 suites. Historical settled-tree count, superseded by the current 580-test run. |
| Focused MCP HTTP checks | `cargo test -p spore-harness mcp::http` and `cargo test -p spore-harness --test mcp` | 10/10 unit tests and 3/3 integration tests pass. Offline loopback fixtures only; no live endpoint. |
| Focused skill-resource checks | `cargo test -p spore-harness --test resources` | 10/10 tests pass, including symlink, non-UTF-8, and limit cases. |
| Focused web-fallback checks | `cargo test -p spore-harness --lib web:: --offline` | 24/24 tests pass. No live egress; loopback fixtures only. |
| Focused tool-output checks | `cargo test -p spore-tools --all-features --locked --offline` | 12/12 focused `spore-tools` tests pass, including 4 output integration tests and 4 reduction unit tests. Cargo stdout reduction only. |
| Strict lints | `cargo clippy --workspace --all-targets --all-features --locked --offline -- -D warnings` | 0 warnings in the 2026-11-21 final run |
| Python coverage baseline | `make coverage-python` | 73.0% (3753/5142 lines) against the 70% threshold on 2026-12-18. The report is `coverage.xml`. Reference-tree coverage is not included. |
| Formatting | `cargo fmt --all -- --check` | clean in the 2026-11-21 final run |
| Build | `cargo build --workspace --all-features --locked --offline` | clean in the 2026-11-21 final run |
| Direct backend acceptance | `python -B tests/acceptance.py --backend none` | 7 tests pass |
| Bubblewrap backend acceptance | `python -B tests/acceptance.py --backend bubblewrap` | 7 tests pass on Bubblewrap 0.13.1 |
| Docker backend acceptance | `python -B tests/acceptance.py --backend docker --container-image python:3.14-slim` | 7 tests pass on Docker 29.9.2 |
| Settings durability failures | `cargo test -p spore-harness --test durability_failures` | forced directory-write failure keeps the prior revision |
| TUI rendering and input | PTY byte checks in `tests/*.py` and crate tests | byte-level only, not a visual check |
| Greeting graphics | `tests/greeting_assets.py` and `tests/kitty_greeting.py` | asset and protocol bytes only |

## Unavailable, with the exact requirement

| Check | Needed environment | Current status |
| --- | --- | --- |
| Real terminal images in kitty or ghostty | a visible graphical terminal with the kitty graphics protocol | unverified. PTY captures confirm bytes only |
| Real tmux control mode wrapping | tmux 3.4 or later in control mode | unverified |
| Authenticated SSH remote session | an SSH host, a pre-provisioned key, and a known host key | unverified. Argument construction and hostile-input rejection are tested |
| Podman backend | podman with a reviewed local image | unverified, podman is not installed |
| Native macOS isolation | a supported macOS host | blocked, no host |
| Native Windows isolation | a supported Windows host | blocked, no host |
| Live subscription login | explicit authorization for a real account | unverified. OAuth callback handling uses fixtures |
| Real language server behavior | a reviewed language server binary and a real project | unverified. `tests/fixtures/lsp_server.py` covers the protocol |
| Real MCP server behavior (stdio) | a reviewed stdio MCP server | unverified. `tests/fixtures/mcp_server.py` covers the protocol |
| Live public MCP Streamable HTTP | a reviewed public HTTPS MCP endpoint | unverified. Local loopback fixtures cover JSON/SSE, admission, redirects, bounds, and cleanup; no live endpoint is tested |
| Live provider model lists | an authorized API account | unverified. Listed as a gap in the model discovery guide |
| Live provider quota rejection | an authorized account near its quota | unverified. Covered with a scripted provider response |

## Controlled OAuth checks

A real-account login needs separate authorization. The controlled sequence is:

1. Run `python -B tests/oauth_callbacks.py`. It checks the callback parsing, state binding, and rejection paths with fixtures.
2. Confirm the fixture checks pass.
3. Ask for explicit authorization before any real login.
4. Use a dedicated account. Do not reuse a personal account.
5. Record the route, the date, and the visible result in this table.

## Forced failure coverage

[`internal/harness/settings_durability_test.go`](../internal/harness/settings_durability_test.go) retains the directory-failure checks from the legacy workspace.
`TestSettingsDirectoryFailurePreservesDurableRevision` replaces a temporary state directory with a regular file.
The next settings update fails. The test confirms four properties:

1. The write reports an error.
2. The earlier durable revision stays on disk.
3. No temporary file remains.
4. A later write continues from the next revision.

These tests use only temporary state directories. They never touch a user session or a user state directory.
The suite also checks private directory creation, temporary-file cleanup, and revision stability after a rejected update.
