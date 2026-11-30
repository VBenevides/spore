#!/usr/bin/env bash
# Measure TUI startup in a repository: launch, wait for the first ready frame, exit.
#
# Usage: benchmarks/benchmark-startup.sh [REPO] [-- extra spore-tui args]
# Env:   SPORE_BIN   TUI binary (default target/release/spore-tui)
#        RUNS        number of launches (default 5)
#        TIMEOUT     seconds per launch (default 20)
set -euo pipefail

repo=${1:-$PWD}
if [[ $repo == --* ]]; then
  echo "usage: $0 [REPO] [-- extra args]" >&2
  exit 2
fi
shift || true
if [[ ${1:-} == -- ]]; then
  shift
fi
extra=("$@")

root=$(cd "$(dirname "$0")/.." && pwd)
bin=${SPORE_BIN:-$root/target/release/spore-tui}
runs=${RUNS:-5}
timeout=${TIMEOUT:-20}

if [[ ! -x $bin ]]; then
  echo "missing $bin; run: cargo build --release --locked -p spore-tui" >&2
  exit 1
fi
if [[ ! -d $repo ]]; then
  echo "not a directory: $repo" >&2
  exit 1
fi

python3 - "$bin" "$repo" "$runs" "$timeout" "${extra[@]}" <<'PY'
import fcntl, os, pty, select, signal, struct, subprocess, sys, termios, time

bin, repo, runs, timeout = sys.argv[1], os.path.abspath(sys.argv[2]), int(sys.argv[3]), float(sys.argv[4])
extra = sys.argv[5:]
MARKER = b"/settings"
READY = b"Ready"
env = dict(os.environ, TERM="xterm-256color", COLUMNS="120", LINES="30")
samples = []
for run in range(runs):
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 30, 120, 0, 0))
    started = time.perf_counter()
    proc = subprocess.Popen(
        [bin, "--workspace", repo, *extra],
        stdin=slave, stdout=slave, stderr=slave, start_new_session=True, env=env,
    )
    os.close(slave)
    ready = None
    seen = b""
    try:
        while time.perf_counter() - started < timeout:
            readable, _, _ = select.select([master], [], [], 0.05)
            if readable:
                try:
                    seen += os.read(master, 65536)
                except OSError:
                    break
                if MARKER in seen and READY in seen:
                    ready = time.perf_counter() - started
                    break
            if proc.poll() is not None:
                break
        try:
            os.write(master, b"\x04")
        except OSError:
            pass
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            os.killpg(proc.pid, signal.SIGKILL)
            proc.wait()
    finally:
        os.close(master)
    if ready is None:
        detail = seen.decode("utf-8", "replace")[-600:]
        import re
        detail = re.sub(r"\x1b\[[0-9;?]*[a-zA-Z]", "", detail).strip()
        print(f"run {run + 1}: startup failed (exit {proc.returncode})", file=sys.stderr)
        if detail:
            print(f"last output: {detail}", file=sys.stderr)
        sys.exit(1)
    samples.append(ready)
    print(f"run {run + 1}: {ready * 1000:.0f} ms")

samples.sort()
median = samples[len(samples) // 2]
mean = sum(samples) / len(samples)
print(f"median: {median * 1000:.0f} ms  mean: {mean * 1000:.0f} ms  min: {samples[0] * 1000:.0f} ms  max: {samples[-1] * 1000:.0f} ms")
PY
