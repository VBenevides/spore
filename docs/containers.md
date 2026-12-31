# Linux Docker and Podman backends

Bubblewrap remains the default. Docker and Podman are explicit optional Linux backends. No missing-runtime, missing-image, permission, or confinement failure falls back to another backend.

## Setup

1. Install and configure a trusted local container engine. Docker uses `/usr/bin/docker` with the local `/var/run/docker.sock`. Podman uses `/usr/bin/podman` with the current user's rootless runtime. Remote daemon contexts are not a supported deployment.
2. Provision a trusted compatible local Linux image outside Spore. Spore never pulls an image. The image must support the worker's dynamic loader and host `/usr` layout. Offline tests use an already available `python:3.14-slim` image on this Linux host.
3. Select the runtime and local image explicitly:

   ```text
   spore-server --backend docker --container-image LOCAL_IMAGE --workspace /absolute/project
   ```

   Use `--backend podman` for Podman. In host JSON, set `backend` and `container_image`. The initial probe resolves and pins the local image ID for the environment lifetime.

## Isolation

The adapter reuses the existing bounded sandbox path translation, secret scan and masks, read-only reference mounts, worker protocol, output checks, cancellation, and filesystem confinement. Worker paths use `/workspace` and `/references/N` as with Bubblewrap.

Each operation uses a fresh container with no network, a read-only root filesystem, no capabilities, no new privileges, the host user's UID/GID, and private temporary filesystems. Podman also requests `--userns=keep-id`. Host `/usr` is mounted read-only for the reviewed worker/tool runtime. The selected workspace and bounded output directory are writable. Other host state, model credentials, and container-engine sockets are not mounted.

Default per-container limits are 128 PIDs, 1 GiB memory, one CPU, 64 MiB temporary storage, and 16 MiB temporary HOME storage. A configured [quota](quotas.md) replaces the memory, CPU, and temporary-storage values, and bounds the count of concurrent operations for the environment. The default limits alone are per-operation limits and do not form an aggregate session quota.

## Lifecycle and failures

Normal completion and cancellation force container removal and verify absence. If removal cannot be verified, the operation fails visibly instead of reporting success. A dropped execution future starts bounded best-effort cleanup. A complete server/process or daemon crash can prevent that cleanup. Inspect engine-owned `spore-` containers after such a crash. Do not infer that effects did not happen and do not automatically replay them.

The container engine and local daemon are trusted host components. Docker socket access gives the server substantial host authority. Never pass an untrusted image, expose the engine socket to a worker, disable engine security controls, or silently downgrade confinement.

## Checks and limits of evidence

```text
SPORE_TEST_IMAGE=ubuntu:24.04 go test -tags grammar_subset,grammar_subset_bash ./internal/sandbox
python -B tests/acceptance.py --backend docker --container-image LOCAL_IMAGE
```

The Docker regression uses the real local daemon and confirms workspace writes, masked secrets, denied outside writes, cancellation after a worker starts, and no remaining worker container. Unit checks reject invalid runtime and image arguments. The normal worker and application suites still apply.

Podman execution was not tested because Podman is not installed on this host. Run the same acceptance workflow with `--backend podman` on a provisioned Linux host before claiming rootless Podman validation. Native macOS and Windows confinement are separate plan items and are not provided by this adapter.
