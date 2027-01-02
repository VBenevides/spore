# Verification

Run the checks from the repository root with the required build and test tools installed.

## Build and primary checks

```sh
make test-go
make build
```

`make test-go` runs static analysis and the unit and integration suites with the race detector.
The race detector requires a C compiler. Product builds use static binaries and do not require one.

## Script and browser-helper tests

```sh
pytest -q tests scripts/test_generate_greeting.py benchmarks/pig_spore/tests benchmarks/tests
npm --prefix extensions/compuser-use/helper test
```

The script suites cover release packaging, installation, version embedding, fixtures, and benchmark runners.
The browser-helper suite checks request policy, redirects, private downloads, screenshot paths, and process responses.

## Acceptance checks

Build the product binaries before you run these checks:

```sh
python3 -B tests/acceptance.py --backend none
python3 -B tests/acceptance.py --backend bubblewrap
```

The acceptance suite uses scripted replies and temporary projects.
It checks edits, test execution, restart and resume, cancellation, disconnect cleanup, and terminal input.
Bubblewrap checks require `bwrap` and Linux namespace support.
See [Docker setup and tests](containers.md) for container acceptance checks.

## Coverage and quality checks

```sh
make coverage-python
ouro quality --root "$PWD" --stage complete --json
```

The coverage target checks a 70 percent minimum and writes `coverage.xml`.
Ouro provides the quality gate through a separate installation.
Read its structured status and per-check results. A skipped or blocked check is not a pass.

## Dependency checks

Keep the managed advisory database current.

Record the scan result and the version of the advisory database.

## Test coverage map

| Area | Test source | Checked behavior |
| --- | --- | --- |
| Coding loop and sessions | [`tests/acceptance.py`](../tests/acceptance.py) | Edit, test, restart, resume, cancellation, and disconnect cleanup |
| Sandbox confinement | [`backend_test.go`](../internal/sandbox/backend_test.go), [`mounts_test.go`](../internal/sandbox/mounts_test.go) | File access, secret masks, workspace writes, and container cleanup |
| Resource quotas | [`limits_cases_test.go`](../internal/sandbox/limits_cases_test.go) | Admission bounds, unsupported quota refusal, and container limit arguments |
| Settings persistence | [`settings_durability_test.go`](../internal/harness/settings_durability_test.go) | Failed writes, private directory creation, cleanup, and revision stability |
| Release installation | [`test_release_installer.py`](../tests/test_release_installer.py) | Archive checksums, installation, and publication workflow with local fixtures |
| Browser helper | [`browser-helper.test.mjs`](../extensions/compuser-use/helper/browser-helper.test.mjs) | Request policy, redirects, private files, and process responses |

## Settings durability

`TestSettingsDirectoryFailurePreservesDurableRevision` replaces a temporary state directory with a regular file.
The next update must report an error and preserve the earlier durable revision.
The test also checks temporary-file cleanup and a later successful update.
Related tests check private directory creation and revision stability after a rejected update.
All settings durability tests use temporary state directories.
