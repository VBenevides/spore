# Execution resource quotas

A quota is a limit that the selected backend enforces. A backend that cannot enforce a requested limit refuses the launch. No backend ignores a limit.

## Dimensions

`quota` is one configuration object with four optional fields.

| Field | Scope | Meaning |
| --- | --- | --- |
| `max_processes` | environment | Concurrent operations admitted for one session, including managed jobs |
| `memory_bytes` | operation | Memory limit for each concurrent operation |
| `cpu_millis` | operation | CPU time in milliseconds per second, so 1000 is one CPU |
| `tmp_bytes` | operation | Writable temporary storage for each operation |

Every field is absent by default. An absent field means that no limit is requested. The defaults are not quotas and do not limit the session.

Bounds are `max_processes` 1 through 16, `memory_bytes` 16 MiB through 16 GiB, `cpu_millis` 50 through 8000, and `tmp_bytes` 1 MiB through 4 GiB.

```json
{
  "quota": {
    "max_processes": 2,
    "memory_bytes": 268435456,
    "cpu_millis": 500,
    "tmp_bytes": 33554432
  }
}
```

## Simple sandbox limits

These settings give the common case without the quota object. They live in
Settings > Sandbox > Isolation.

| Setting | Meaning |
| --- | --- |
| `sandbox_cpu_map` (CPU map) | `first` (default), `last`, `random`, or `custom` |
| `sandbox_cpu_cores` (CPU count) | CPUs of the session for `first`, `last`, and `random`. Zero keeps every allowed CPU |
| `sandbox_cpu_list` (CPU list) | CPUs of the `custom` map, such as `0-3,8-11`. Empty keeps every allowed CPU |
| `sandbox_memory_mb` (Maximum memory in MiB) | Memory one shell command may use. Zero means no limit |
| `sandbox_scratch_mb` (Maximum scratch disk (MiB)) | Disk space the private scratch of one session may use. The default is 10240. Zero means no limit. Bubblewrap only |

The CPU limit covers the server and every process it starts, so parallel
commands share the same CPUs. The terminal client stays outside. The CPUs come
from the set that the launcher allowed. A CPU is one hardware thread. The
setting description names the CPUs that share a physical core. `random` picks
when the session starts and keeps the pick across a settings restart.

The limit is strict when the server can start itself in a systemd user scope
with `AllowedCPUs`. Otherwise it is an affinity mask that a child process can
widen, and the server says so at startup. Spore does not start a new scope when
its current cgroup has a memory or CPU quota, because the new scope would leave
that quota. Docker and Podman containers ignore the CPU limit.
The memory limit is a cgroup v2 `memory.max` on a per-command cgroup named
`spore-<pid>-<n>`; swap stays off when the host exposes `memory.swap.max`. When
the command ends, Spore asks the kernel to kill whatever stayed in the cgroup
and removes it.

The scratch limit covers the private `/tmp` and the output directory of one
session. Project files and ignored build directories such as `target/` are not
counted. The host measures the allocated blocks every two seconds while a
command runs. A sparse file counts by its allocated blocks. A hard link counts
once. A file that a process deleted and still holds open is not counted, so a
command can hide data from the measurement in that way. The limit guards a
runaway command and is not a hard ceiling. A fast writer passes it before the
next check: a test wrote 1500 MiB against a 64 MiB limit. When the total passes
the limit, the command ends with an error that names the setting and the
directory, and the files stay for diagnosis until the session ends. The `none`
backend shows the setting greyed out.

A host without a writable delegated cgroup refuses the command with a message
that names the limit. The core limit has no such prerequisite, so it works on
any Linux host.

The two settings differ from the `quota` object in scope. A limit applies to
each command, not to the whole environment, and it needs no container backend.
The `quota` object still owns `max_processes`, and the container backends keep
their own memory, CPU, and temporary-storage flags.

## Enforcement by backend

| Backend | `max_processes` | `memory_bytes` | `cpu_millis` | `tmp_bytes` |
| --- | --- | --- | --- | --- |
| `none` | yes | no | no | no |
| `bubblewrap` | yes | no | no | no |
| `docker` | yes | yes | yes | yes |
| `podman` | yes | yes | yes | yes |

The `none` and `bubblewrap` backends share the host kernel. This host does not delegate cgroups to the worker. A memory, CPU, or temporary-storage limit on these backends therefore fails at launch with an error that names the field. Select `docker` or `podman` with an explicit local image to enforce those limits.

## Aggregate accounting

`max_processes` is aggregate. The policy layer counts admitted operations in one ledger for the environment. An operation that would exceed the count is denied before any command starts. A permit is released when the operation ends, fails, or is cancelled.

`memory_bytes`, `cpu_millis`, and `tmp_bytes` apply to each concurrent operation. Because the count is also bounded, the worst-case total memory is `max_processes` multiplied by `memory_bytes`. The environment reports that product as `aggregate_memory_bytes` only when both bounds are enforced.

Container flags carry the limits. `memory_bytes` replaces the default 1 GiB `--memory` value, `cpu_millis` sets `--cpus`, and `tmp_bytes` sizes the `/tmp` mount. The private HOME mount stays at 16 MiB.

## Visibility

The session snapshot reports the enforced bounds in `resource_quota`. The report lists the backend, the request, the aggregate process bound, the per-operation bounds, and the aggregate memory product. An empty report means that the environment enforces no limit.

## Failures

- A limit outside the allowed range stops the launch.
- A limit that the backend cannot enforce stops the launch.
- An operation over the aggregate process bound is denied with `execution quota reached` and never starts.
- A permit is not reused. A denied operation does not consume capacity.

## Limits of this contract

- Per-operation container limits are not a billing control and not a security boundary against a hostile kernel exploit.
- The aggregate count covers operations that this environment started. It does not count unrelated host processes.
- Podman behavior is not verified on this host because Podman is not installed.
