#!/usr/bin/env bash
# Measure idle CPU and memory after the TUI opens a repository and settles.
#
# Usage: benchmarks/benchmark-idle.sh [REPO] [-- extra spore-tui args]
# Env:   SPORE_BIN   TUI binary (default target/release/spore-tui)
#        SECONDS     idle sampling window (default 30)
#        TIMEOUT     startup limit in seconds (default 20)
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
window=${SECONDS:-30}
timeout=${TIMEOUT:-20}

if [[ ! -x $bin ]]; then
  echo "missing $bin; run: cargo build --release --locked -p spore-tui" >&2
  exit 1
fi
if [[ ! -d $repo ]]; then
  echo "not a directory: $repo" >&2
  exit 1
fi

python3 - "$bin" "$repo" "$window" "$timeout" "${extra[@]}" <<'PY'
import fcntl, os, pty, select, signal, struct, subprocess, sys, termios, time

bin, repo, window, timeout = sys.argv[1], os.path.abspath(sys.argv[2]), float(sys.argv[3]), float(sys.argv[4])
extra = sys.argv[5:]
MARKER = b"/settings"
READY = b"Ready"
HZ = os.sysconf("SC_CLK_TCK")
env = dict(os.environ, TERM="xterm-256color", COLUMNS="120", LINES="30")

def children(pid):
    try:
        with open(f"/proc/{pid}/task/{pid}/children") as handle:
            return [int(part) for part in handle.read().split()]
    except OSError:
        return []

def cmdline(pid):
    try:
        with open(f"/proc/{pid}/cmdline", "rb") as handle:
            return handle.read().replace(b"\0", b" ").decode("utf-8", "replace")
    except OSError:
        return ""

def ticks(pid):
    try:
        with open(f"/proc/{pid}/stat") as handle:
            fields = handle.read().rsplit(")", 1)[1].split()
        return int(fields[11]) + int(fields[12])
    except (OSError, IndexError):
        return None

def rss_kib(pid):
    try:
        with open(f"/proc/{pid}/status") as handle:
            for line in handle:
                if line.startswith("VmRSS:"):
                    return int(line.split()[1])
    except OSError:
        pass
    return None

master, slave = pty.openpty()
fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 30, 120, 0, 0))
started = time.perf_counter()
proc = subprocess.Popen(
    [bin, "--workspace", repo, *extra],
    stdin=slave, stdout=slave, stderr=slave, start_new_session=True, env=env,
)
os.close(slave)
try:
    seen = b""
    ready = None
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
    if ready is None:
        import re
        detail = re.sub(r"\x1b\[[0-9;?]*[a-zA-Z]", "", seen.decode("utf-8", "replace")[-600:]).strip()
        print(f"startup failed (exit {proc.returncode})", file=sys.stderr)
        if detail:
            print(f"last output: {detail}", file=sys.stderr)
        sys.exit(1)
    print(f"startup: {ready * 1000:.0f} ms")
    time.sleep(2)

    server = next((pid for pid in children(proc.pid) if "spore-server" in cmdline(pid)), None)
    targets = {"tui": proc.pid}
    if server is not None:
        targets["server"] = server
    else:
        print("warning: server process not found; reporting the TUI only", file=sys.stderr)

    previous = {name: ticks(pid) for name, pid in targets.items()}
    last = {name: 0 for name in targets}
    peak_cpu = {name: 0.0 for name in targets}
    peak_rss = {name: 0 for name in targets}
    sampled = {name: 0.0 for name in targets}
    elapsed_total = 0.0
    deadline = time.perf_counter() + window
    tick = time.perf_counter()
    while time.perf_counter() < deadline:
        time.sleep(1)
        elapsed = max(time.perf_counter() - tick, 1e-6)
        tick = time.perf_counter()
        elapsed_total += elapsed
        for name, pid in targets.items():
            now = ticks(pid)
            if now is not None and previous[name] is not None:
                cpu = max(0.0, (now - previous[name]) / HZ / elapsed * 100)
                sampled[name] += cpu
                peak_cpu[name] = max(peak_cpu[name], cpu)
            previous[name] = now
            rss = rss_kib(pid)
            if rss is not None:
                last[name] = rss
                peak_rss[name] = max(peak_rss[name], rss)

    for name in targets:
        avg = sampled[name] / elapsed_total if elapsed_total else 0.0
        print(f"{name}: cpu avg {avg:.2f}%  peak {peak_cpu[name]:.2f}%   rss {last[name] / 1024:.1f} MiB  peak {peak_rss[name] / 1024:.1f} MiB")
    if len(targets) == 2:
        total = last["tui"] + last["server"]
        print(f"total rss: {total / 1024:.1f} MiB")
finally:
    try:
        os.write(master, b"\x04")
    except OSError:
        pass
    try:
        proc.wait(timeout=5)
    except subprocess.TimeoutExpired:
        os.killpg(proc.pid, signal.SIGKILL)
        proc.wait()
    os.close(master)
PY
