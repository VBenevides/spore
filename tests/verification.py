#!/usr/bin/env python3
"""Run the offline verification matrix. Report every unavailable check."""

import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def which(program):
    return shutil.which(program)


def run(command, timeout=1800):
    try:
        return subprocess.run(
            command,
            cwd=ROOT,
            check=False,
            capture_output=True,
            text=True,
            timeout=timeout,
        )
    except subprocess.TimeoutExpired:
        return subprocess.CompletedProcess(
            command, 124, "", f"timeout after {timeout} seconds"
        )


def cargo_check(name, args):
    # Formatting has no dependency resolution, so it rejects lock flags.
    if args[0] == "fmt":
        command = list(args)
    # Lock and offline flags must come before any tool argument separator.
    elif "--" in args:
        split = args.index("--")
        command = [*args[:split], "--locked", "--offline", *args[split:]]
    else:
        command = [*args, "--locked", "--offline"]
    result = run(["cargo", *command])
    return (name, result.returncode == 0, "cargo " + " ".join(command))


CHECKS = [
    ("Rust unit and integration tests", ["test", "--workspace", "--all-features"]),
    (
        "Strict Clippy",
        [
            "clippy",
            "--workspace",
            "--all-targets",
            "--all-features",
            "--",
            "-D",
            "warnings",
        ],
    ),
    ("Formatting", ["fmt", "--all", "--", "--check"]),
    ("Workspace build", ["build", "--workspace"]),
]

UNAVAILABLE = [
    (
        "Real terminal images",
        "a kitty or ghostty terminal with a visible window",
        "PTY byte checks only",
    ),
    ("Real tmux control mode", "tmux 3.4 or later with control mode", "not exercised"),
    (
        "Authenticated SSH transport",
        "an SSH host with a pre-provisioned key",
        "argument construction tests only",
    ),
    ("Podman backend", "podman with a local image", "not installed"),
    ("Native macOS backend", "a supported macOS host", "no host"),
    ("Native Windows backend", "a supported Windows host", "no host"),
    (
        "Live account login",
        "explicit authorization for a real account",
        "fixtures only",
    ),
    (
        "Real language server",
        "a reviewed language server binary",
        "fixture server only",
    ),
]


def _cargo_checks(failures: list[str]) -> None:
    for name, args in CHECKS:
        label, ok, command = cargo_check(name, args)
        print(f"{'PASS' if ok else 'FAIL'} {label}: {command}")
        if not ok:
            failures.append(label)


def _skip_reason(backend: str) -> str | None:
    if backend == "docker" and which("docker") is None:
        return "docker is not installed"
    if backend == "bubblewrap" and which("bwrap") is None:
        return "bwrap is not installed"
    return None


def _acceptance_checks(failures: list[str]) -> None:
    for backend, extra in (
        ("none", []),
        ("bubblewrap", []),
        ("docker", ["--container-image", "python:3.14-slim"]),
    ):
        reason = _skip_reason(backend)
        if reason is not None:
            print(f"SKIP acceptance {backend}: {reason}")
            continue
        result = run(
            [sys.executable, "-B", "tests/acceptance.py", "--backend", backend, *extra]
        )
        ok = result.returncode == 0
        print(f"{'PASS' if ok else 'FAIL'} acceptance {backend}")
        if not ok:
            failures.append(f"acceptance {backend}")


def main():
    failures: list[str] = []
    _cargo_checks(failures)
    _acceptance_checks(failures)
    print("\nUnavailable checks:")
    for name, requirement, note in UNAVAILABLE:
        print(f"UNAVAILABLE {name}: needs {requirement} ({note})")
    if failures:
        print("\nFailed: " + ", ".join(failures))
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
