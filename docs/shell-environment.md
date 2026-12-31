# Shell environment

Under the `none` backend, shell commands start from the environment of the shell that launched Spore. For example, variables exported in your zsh are visible to commands. Spore preserves `HOME` and `TMPDIR` unless `--shell-home` overrides them. If either is absent, it uses a private fallback for that variable. Spore leaves out `PWD`, `OLDPWD`, `SHLVL`, `_`, every `SPORE_*` variable, and the provider keys `OPENAI_API_KEY`, `OPENAI_COMPATIBLE_API_KEY`, `ANTHROPIC_API_KEY`, `OPENCODE_API_KEY`, `OPENCODE_GO_API_KEY`, `PARALLEL_API_KEY` and `EXA_API_KEY`. Other variables, including tokens such as `GITHUB_TOKEN`, are passed on. Start Spore with `--clean-env` to get a cleared environment instead. Settings > Sandbox > Clean shell environment (`clean_environment`) saves the same choice, and the flag wins over a saved off value. Entries in `shell_environment` always win. Sandbox backends never inherit.

With inheritance off, shell tools run with a cleared environment, so provider keys, session tokens, and unrelated host variables never reach a child shell by accident. Trusted host configuration can add a small allowlisted set of build and toolchain variables and can select a stable home directory for shell commands.

These settings apply only to the explicit `none` backend. Bubblewrap, Docker, and Podman keep a private home and their own non-inherited environment. A sandbox failure never downgrades to `none`.

## Optional sandbox SSH agent

Normal Bubblewrap sessions have network access by default (`sandbox_network: true`) but do not receive the host SSH agent. Network access alone does not grant SSH authentication.

Enable **Settings → Sandbox → Sandbox SSH agent**, confirm the warning, and apply. Spore automatically restarts the server and its sandbox with the same session when the current operation finishes. Disabling the setting also restarts the environment. The saved setting is `sandbox_ssh_agent`, default `false`. Launch flags `--sandbox-ssh-agent` and `--no-sandbox-ssh-agent` override the saved value at startup. A later Settings change replaces that launch choice during the automatic restart.

Start Spore from a terminal with a working SSH agent:

```sh
ssh-add -l
spore --sandbox-ssh-agent
```

Spore validates the launching process's `SSH_AUTH_SOCK` as an absolute Unix socket owned by the current user outside shared project and reference roots. It mounts only that socket at `/run/spore-ssh-agent.sock` and sets the sandbox variable to that path. An enabled setting with a missing or invalid socket refuses sandbox creation. Spore never falls back to unsandboxed execution.

The `.ssh` directory, private keys, and SSH configuration remain hidden. If the host has a valid public `~/.ssh/known_hosts` file, Spore creates a read-only snapshot of its host-key entries as the sandbox's system host-key list. Comments are omitted. This shares hostnames and public host keys, not private keys or a live host-file mount. Missing host-key trust must be configured and verified by the user. Spore does not scan and automatically trust new host keys or disable host-key verification.

For a repository with an SSH remote, an authorized `git fetch` can then use the loaded agent keys. This does not configure commit identity, grant repository access, or change command approval rules. Custom SSH host aliases and `IdentityFile` settings are not copied. Use the real SSH hostname, such as `github.com`, and a key already loaded in the agent.

**Security:** sandbox commands can ask the agent to authenticate or sign with any loaded key wherever it is accepted. The access is not limited to GitHub and can be abused by untrusted code. Use a dedicated agent with only the required key, preferably with confirmation or a limited lifetime. Stop or replace the agent to revoke its credentials immediately. If its socket changes, restart Spore to capture the new path.

This forwarding option supports the local Bubblewrap backend. Docker and Podman forwarding are not supported. Remote Spore servers use the remote host's agent, not automatic forwarding of the local machine's agent. The `none` backend retains its existing host environment behavior. Read-only host inspection disables forwarding.

## Agent-visible environment file

Spore loads `<state_dir>/environment.env` at startup. The default path is `~/.spore/environment.env`.
A missing file is created with an empty, commented template and owner-only permissions (`0600`). Existing files are not overwritten.

Values in this file are deliberately visible to agents and their commands, including ordinary shells and managed jobs.
This applies to `none` and `bubblewrap`, even with `--clean-env` or Make Home Visible disabled.
Do not put a value here unless you accept that the agent can print, copy, or transmit it.
The file does not grant extra filesystem or network permissions.

For Sonar, edit the file yourself:

```dotenv
SONAR_TOKEN=your-token
```

Restart Spore after changes. Ouro and SonarScanner then receive `SONAR_TOKEN` when run through shell tools.
This does not install the scanner or change the command search path.

Use one `KEY=value` entry per line. Blank lines and full-line `#` comments are accepted.
Keys use ASCII letters, digits, and underscores, and cannot start with a digit.
Values can contain `=` and `#`. Matching single or double outer quotes are removed.
No variable substitution, escape processing, command substitution, or shell execution occurs.
Use absolute paths rather than `$HOME` or `~` in path values.
Duplicate keys and malformed entries stop startup with a line number, without printing the value.
The limits are 64 keys, 4096 bytes per value, and 320 KiB per file. NUL bytes and symlinked files are rejected.

These explicit values override inherited variables, shell configuration, and toolchain defaults for child shells.
They are not copied into `config.yml` and do not configure the model provider process.
The existing `--shell-env` allowlist remains unchanged.

## Configuration

Set `shell_environment` and `shell_home` in an explicitly selected YAML or JSON configuration file. `~/.spore/config.yml` is the normal host file; `--config FILE` supplants it for a launch.

```yaml
shell_environment:
  PATH: /usr/local/go/bin:/usr/local/bin:/usr/bin:/bin
  GOPATH: /home/dev/go
  GOMODCACHE: /home/dev/go/pkg/mod
  GOCACHE: /home/dev/.cache/go-build
  GOTMPDIR: /home/dev/.cache/go-tmp
  GOROOT: /usr/local/go
shell_home: /home/dev/.spore/shell
```

Use absolute host paths. Spore does not expand `~`, run a shell startup file, or consult a login shell to resolve these values. Environment values are at most 4096 bytes and cannot contain NUL. `shell_environment` accepts at most 64 entries, and `shell_home` is at most 4096 bytes.

`PATH` is useful when the toolchain is outside the built-in shell path (`/usr/local/bin:/usr/bin:/bin`). The other keys above keep modules, build artifacts, temporary files, the build workspace, and the toolchain root at stable locations.

## Command line

`--shell-env KEY=VALUE` adds one explicit variable and may be repeated. Values may contain `=`. Repeating the same key on the command line is rejected rather than silently taking the last value. `--shell-home PATH` selects the stable absolute HOME and TMPDIR.

```bash
spore --backend none --no-delegate \
  --shell-env PATH=/usr/local/go/bin:/usr/local/bin:/usr/bin:/bin \
  --shell-env GOPATH=/home/dev/go \
  --shell-env GOMODCACHE=/home/dev/go/pkg/mod \
  --shell-env GOCACHE=/home/dev/.cache/go-build \
  --shell-env GOTMPDIR=/home/dev/.cache/go-tmp \
  --shell-env GOROOT=/usr/local/go \
  --shell-home /home/dev/.spore/shell
```

Precedence is:

1. An explicit command-line value.
2. A value in the selected configuration file (`config.yml` or `--config FILE`).
3. The launching environment, including HOME and TMPDIR, when inheritance is enabled.
4. With `--clean-env`, the state-owned default `<state_dir>/shell` for HOME and TMPDIR.

Command-line environment entries are merged over configuration entries; a command-line value replaces the configured value for the same key, while other configured keys remain. Inherited variables remain available unless `--clean-env` is selected.

## Stable home and trial isolation

Under `none`, HOME and TMPDIR normally retain the launching environment's values, so tools find the user's existing toolchains and configuration. An explicit `shell_home` overrides both. With `--clean-env`, the default is `<state_dir>/shell`, created owner-only (`0700`) when missing. An existing directory is preserved, including its contents.

A trial using `--clean-env` that starts with a fresh state directory therefore also gets a fresh default shell home. Separate trials do not share writable caches by default: each trial's shell home, module cache, and build cache live below its own state directory. Point cache variables at explicit absolute host directories, or select one explicit `--shell-home`, when reuse across trials is intended.

## Allowlist

With `--clean-env`, the child environment is cleared before the command starts. Spore then sets HOME, TMPDIR, the baseline PATH, and the explicit entries. Only these keys are accepted as explicit entries:

```text
PATH, LANG, LC_ALL, LC_CTYPE, TERM, TZ,
CARGO_HOME, RUSTUP_HOME, CARGO_TARGET_DIR,
GOPATH, GOCACHE, GOMODCACHE, GOTMPDIR, GOROOT,
PYTHONPYCACHEPREFIX, PIP_CACHE_DIR, npm_config_cache,
CC, CXX, PKG_CONFIG_PATH, LD_LIBRARY_PATH
```

Spore also sets `NO_COLOR=1` for shell children by default so color control sequences are not produced; this default is not a configurable allowlist entry and is always applied unless the execution profile already sets `NO_COLOR` or `FORCE_COLOR`.

Keys are matched exactly and are case-sensitive. Unknown keys, empty keys, values over 4096 bytes, and values containing NUL are rejected. The command line also rejects credential-like names containing `API_KEY`, `TOKEN`, `SECRET`, or `PASSWORD` before the allowlist is applied. Credential names such as `OPENAI_API_KEY`, `OPENCODE_GO_API_KEY`, and other non-allowlisted host variables are never accepted through configuration either. Provider credentials and Spore variables are excluded from inheritance.

The allowlist limits accidental exposure; it is not a sandbox. Under `none`, an allowed shell command still runs with host-user privileges and can read host files that the user can read. Do not put credentials in shell configuration, and do not treat an allowed variable name as a security boundary.

## Backends

| Backend | Shell environment | HOME and TMPDIR |
|---|---|---|
| `none` | Filtered inherited environment plus explicit entries; `--clean-env` disables inheritance | Inherited by default; explicit `shell_home` overrides both; clean default `<state_dir>/shell` |
| `bubblewrap` | Automatically detected read-only toolchains with private cache defaults; no inherited credentials | Private `/output/home`, TMPDIR `/output`; `shell_home` ignored |
| `docker`, `podman` | Private container policy; host values ignored | Private container home; `shell_home` ignored |

Selecting `--shell-env` or `--shell-home` does not select or weaken the backend. These overrides are ignored by sandbox backends. Bubblewrap independently discovers supported tool installations from the launching process's PATH and standard rustup settings; it does not copy the host shell environment or mount the whole home. See [execution](execution.md) for supported tools, private caches, and limits.

## Module and build caches

The `go` executable derives defaults from HOME when the cache variables are unset. `GOPATH` defaults to `$HOME/go`, `GOMODCACHE` to `$GOPATH/pkg/mod`, `GOCACHE` to the user cache directory below `$HOME`, and temporary build files to `TMPDIR`. A per-call temporary home changes all of those paths on every invocation. Module downloads and compiled packages are then never reused, repeated calls can download the same modules again, offline builds fail after the first call, and concurrent calls cannot coordinate through a shared module cache.

The stable home fixes the defaults within a trial. Set explicit cache paths for predictable builds. Create the directories before use:

- `PATH` must contain the `go` executable or an absolute toolchain path.
- `GOROOT` must name the installed toolchain root that matches that executable.
- `GOPATH` is the workspace root for the module cache unless `GOMODCACHE` overrides it.
- `GOMODCACHE` holds downloaded modules. Sharing it across trials reuses downloads but also shares writable state.
- `GOCACHE` holds compiled build artifacts. Sharing it speeds repeated builds but must tolerate concurrent use.
- `GOTMPDIR` keeps temporary build files under the same stable tree instead of an unrelated system directory.

Per-trial cache paths keep trials independent. Shared absolute cache paths are a deliberate host choice and should be owner-only and writable by the same user.

## Trusted host path

`--shell-home` is trusted host configuration, not a sandbox mount and not a security boundary. The path must be absolute; a missing directory is created owner-only, while an existing symlink or non-directory is rejected. Spore never deletes, clears, or migrates the selected directory. If it contains files, Spore leaves them in place; delete or relocate it yourself when it is no longer needed.

The clean-environment default `<state_dir>/shell` is also not deleted automatically. Removing that directory is part of removing the state directory; a custom `--shell-home` outside the state directory survives state cleanup.

See [execution environments](execution.md), [headless server](server.md), and [state directory](state.md).

## File tool paths

Under the `none` backend, `read`, `write`, `edit` and the search tools accept any host path, not only the workspace and `--read-only` roots. Shell commands there already run unconfined, so the file tools match them. Approval policy still applies: `lax` asks before writes outside the workspace and `strict` also asks for reads outside it. Sandbox backends and `--read-only-host` keep the workspace and read-only root limit.
