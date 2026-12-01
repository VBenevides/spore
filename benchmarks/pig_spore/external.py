"""Read-only integration with the external harness-benchmark checkout."""

from __future__ import annotations

import copy
import hashlib
import json
import shutil
import subprocess
import sys
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

from benchmarks.pig_spore.config import Batch, BenchmarkConfig, ConfigError

RUNTIME_NODE_PATH = "benchmark/tooling/runtime/node"

CORE_FILES = (
    "benchmark/parallel.py",
    "benchmark/pilot.py",
    "benchmark/config.py",
    "benchmark/config.json",
    "benchmark/metrics.py",
    "benchmark/trace.py",
    "benchmark/subscription_smoke.py",
    "benchmark/opencode_auth.py",
    "benchmark/provider_models.py",
)
ADAPTER_FILES = (
    "benchmark/adapters/base_cli.py",
    "benchmark/adapters/install.py",
    "benchmark/adapters/spore.py",
    "benchmark/adapters/spore_bridge.py",
    "benchmark/adapters/pig_plugins.py",
    "benchmark/adapters/pig.py",
)
SPORE_REQUIRED_FLAGS = (
    "--workspace",
    "--backend",
    "none",
    "--profile",
    "yolo",
    "--permission-mode",
    "yolo",
    "--tools-profile",
    "minimal",
    "--no-auto-resume",
    "--no-delegate",
    "--act",
)
PIG_MINIMAL_REQUIRED = (
    "PigPluginsMinimalAgent",
    "--profile",
    "minimal",
)


class ExternalError(RuntimeError):
    """The external benchmark dependency is missing or incompatible."""


@dataclass
class CheckReport:
    errors: list[str] = field(default_factory=list)
    warnings: list[str] = field(default_factory=list)
    facts: dict[str, Any] = field(default_factory=dict)

    @property
    def ready(self) -> bool:
        return not self.errors

    def error(self, message: str) -> None:
        self.errors.append(message)

    def warn(self, message: str) -> None:
        self.warnings.append(message)

    def as_dict(self) -> dict[str, Any]:
        return {
            "ready": self.ready,
            "errors": list(self.errors),
            "warnings": list(self.warnings),
            "facts": self.facts,
        }


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def _run_readonly(
    command: list[str], *, cwd: Path | None = None, timeout: float = 20
) -> subprocess.CompletedProcess[str] | None:
    try:
        return subprocess.run(
            command,
            cwd=str(cwd) if cwd else None,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=timeout,
            check=False,
        )
    except (OSError, subprocess.TimeoutExpired):
        return None


def git_info(repo: Path) -> dict[str, Any]:
    if not repo.is_dir():
        return {"available": False, "reason": "directory is missing"}
    head = _run_readonly(["git", "-C", str(repo), "rev-parse", "HEAD"])
    if head is None or head.returncode != 0:
        return {"available": False, "reason": "not a readable git checkout"}
    status = _run_readonly(["git", "-C", str(repo), "status", "--porcelain"])
    entries = []
    if status is not None and status.returncode == 0:
        entries = [line for line in status.stdout.splitlines() if line]
    return {
        "available": True,
        "commit": head.stdout.strip(),
        "dirty": bool(entries),
        "entries": entries[:200],
        "entries_truncated": len(entries) > 200,
    }


def pig_plugins_assets_digest(source: Path) -> tuple[str, int]:
    """Match the digest rule used by the external install adapter."""
    files = sorted(
        [*(source / "prompts/agent").glob("*.md"), *(source / "skills").rglob("*")]
    )
    files = [path for path in files if path.is_file()]
    digest = hashlib.sha256()
    for path in files:
        digest.update(str(path.relative_to(source)).encode() + b"\0")
        digest.update(path.read_bytes() + b"\0")
    return digest.hexdigest(), len(files)


def source_fingerprint(external_repo: Path) -> dict[str, Any]:
    """Hash the runner/adapters/assets this integration actually invokes."""
    if not external_repo.is_dir():
        raise ExternalError(f"external repo not found: {external_repo}")
    files = [*CORE_FILES, *ADAPTER_FILES]
    missing = [name for name in files if not (external_repo / name).is_file()]
    if missing:
        raise ExternalError(
            "external checkout is missing required files: " + ", ".join(missing)
        )
    hashes: dict[str, str] = {}
    combined = hashlib.sha256()
    for name in files:
        path = external_repo / name
        digest = sha256_file(path)
        hashes[name] = digest
        combined.update(name.encode() + b"\0" + digest.encode() + b"\0")

    runtime = external_repo / RUNTIME_NODE_PATH
    if runtime.is_file():
        digest = sha256_file(runtime)
        hashes[RUNTIME_NODE_PATH] = digest
        combined.update(RUNTIME_NODE_PATH.encode() + b"\0" + digest.encode() + b"\0")

    external_config = json.loads((external_repo / "benchmark/config.json").read_text())
    assets_relative = (external_config.get("versions") or {}).get(
        "pig_plugins_assets_source"
    )
    assets: dict[str, Any] = {"available": False}
    if isinstance(assets_relative, str):
        assets_source = (external_repo / assets_relative).resolve()
        if assets_source.is_dir():
            digest, count = pig_plugins_assets_digest(assets_source)
            assets = {"available": True, "digest": digest, "files": count}
            combined.update(b"pig-plugins-assets\0" + digest.encode() + b"\0")

    return {
        "fingerprint": combined.hexdigest(),
        "files": hashes,
        "assets": assets,
    }


def read_external_config(path: Path) -> dict[str, Any]:
    try:
        value = json.loads(path.read_text())
    except FileNotFoundError as error:
        raise ExternalError(f"external config not found: {path}") from error
    except json.JSONDecodeError as error:
        raise ExternalError(
            f"external config is not valid JSON: {path}: {error}"
        ) from error
    if not isinstance(value, dict):
        raise ExternalError(f"external config must be an object: {path}")
    return value


def _check_text_contains(
    path: Path, needles: tuple[str, ...], report: CheckReport
) -> None:
    try:
        text = path.read_text()
    except OSError as error:
        report.error(f"cannot read {path}: {error}")
        return
    missing = [needle for needle in needles if needle not in text]
    if missing:
        report.error(
            f"{path.name} no longer contains the expected integration markers: "
            + ", ".join(repr(item) for item in missing)
        )


def _check_auth(path: Path | None, report: CheckReport, require_auth: bool) -> None:
    if path is None:
        message = (
            "no auth file supplied; pass --auth-file or set the configured env var"
        )
        if require_auth:
            report.error(message)
        else:
            report.warn(message)
        report.facts["auth"] = {"provided": False}
        return
    if not path.is_file():
        report.error(f"auth file does not exist: {path}")
        report.facts["auth"] = {"provided": False}
        return
    mode = path.stat().st_mode & 0o777
    if mode & 0o077:
        report.warn(
            f"auth file is readable by group/other (mode {mode:o}); use chmod 600"
        )
    report.facts["auth"] = {
        "provided": True,
        "mode": f"{mode:o}",
        "path_sha256": hashlib.sha256(str(path).encode()).hexdigest(),
    }


def _check_tools(report: CheckReport, external_config: dict[str, Any]) -> None:
    versions = external_config.get("versions") or {}
    tools: dict[str, Any] = {}
    for name in ("harbor", "docker"):
        found = shutil.which(name)
        tools[name] = {"path": found}
        if not found:
            report.error(f"{name} is not on PATH")
    harbor = tools.get("harbor", {}).get("path")
    if harbor:
        result = _run_readonly([harbor, "--version"], timeout=15)
        if result is None or result.returncode != 0:
            report.warn("harbor --version failed; live execution is not verified")
        else:
            output = (result.stdout or result.stderr).strip()
            tools["harbor"]["version"] = output
            expected = versions.get("harbor")
            if expected and expected not in output:
                report.warn(
                    f"harbor version output does not contain the external config pin {expected!r}"
                )
    report.facts["tools"] = tools


def _check_spore_binary(
    versions: dict[str, Any],
    external_repo: Path,
    report: CheckReport,
    binaries: dict[str, Any],
) -> None:
    spore_value = versions.get("spore_binary")
    expected = versions.get("spore_sha256")
    if not isinstance(spore_value, str) or not isinstance(expected, str):
        report.error("external config does not pin the Spore binary and SHA-256")
        return
    spore_path = Path(spore_value).expanduser()
    if not spore_path.is_absolute():
        spore_path = external_repo / spore_path
    entry = {"path": spore_value, "exists": spore_path.is_file()}
    binaries["spore"] = entry
    if not spore_path.is_file():
        report.error(f"Spore binary not found: {spore_path}")
        return
    actual = sha256_file(spore_path)
    entry["sha256"] = actual
    if actual != expected:
        report.error("Spore binary SHA-256 does not match the external config pin")


def _check_pig_binary(
    versions: dict[str, Any], report: CheckReport, binaries: dict[str, Any]
) -> None:
    pig_path = Path.home() / ".local/bin/pig-plugins"
    expected = versions.get("pig_plugins_sha256")
    entry = {"path": "~/.local/bin/pig-plugins", "exists": pig_path.is_file()}
    binaries["pig_plugins"] = entry
    if not pig_path.is_file():
        report.error(f"pig-plugins binary not found: {pig_path}")
        return
    actual = sha256_file(pig_path)
    entry["sha256"] = actual
    if isinstance(expected, str) and actual != expected:
        report.error(
            "pig-plugins binary SHA-256 does not match the external config pin"
        )


def _check_runtime_node(
    external_repo: Path, report: CheckReport, binaries: dict[str, Any]
) -> None:
    runtime = external_repo / RUNTIME_NODE_PATH
    binaries["runtime_node"] = {
        "path": RUNTIME_NODE_PATH,
        "exists": runtime.is_file(),
        "sha256": sha256_file(runtime) if runtime.is_file() else None,
    }
    if not runtime.is_file():
        report.error(
            "external Node runtime is missing; the pig-plugins install adapter needs it"
        )


def _check_assets(
    versions: dict[str, Any],
    external_repo: Path,
    report: CheckReport,
    binaries: dict[str, Any],
) -> None:
    relative = versions.get("pig_plugins_assets_source")
    expected = versions.get("pig_plugins_assets_sha256")
    assets: dict[str, Any] = {"path": relative, "exists": False}
    binaries["pig_plugins_assets"] = assets
    if not isinstance(relative, str):
        report.error("external config does not pin the pig-plugins assets")
        return
    source = (external_repo / relative).resolve()
    if not source.is_dir():
        report.error(f"pig-plugins assets directory not found: {source}")
        return
    digest, count = pig_plugins_assets_digest(source)
    assets.update(exists=True, sha256=digest, files=count)
    if isinstance(expected, str) and digest != expected:
        report.error(
            "pig-plugins prompt/skill assets do not match the external config pin"
        )


def _check_binaries(
    external_repo: Path,
    external_config: dict[str, Any],
    report: CheckReport,
) -> None:
    versions = external_config.get("versions") or {}
    binaries: dict[str, Any] = {}
    _check_spore_binary(versions, external_repo, report, binaries)
    _check_pig_binary(versions, report, binaries)
    _check_runtime_node(external_repo, report, binaries)
    _check_assets(versions, external_repo, report, binaries)
    report.facts["binaries"] = binaries


def _check_dataset(config: BenchmarkConfig, report: CheckReport) -> None:
    dataset = config.dataset_path
    facts: dict[str, Any] = {"path": str(dataset), "exists": dataset.is_dir()}
    report.facts["dataset"] = facts
    if not dataset.is_dir():
        report.error(f"dataset path not found: {dataset}")
        return
    git = git_info(dataset)
    facts["git"] = git
    if not git.get("available"):
        report.error("dataset is not a readable git checkout")
        return
    if git["commit"] != config.dataset_revision:
        report.error(
            f"dataset revision is {git['commit']}, expected {config.dataset_revision}"
        )
    if git["dirty"]:
        report.error("dataset checkout has modified or untracked files")
    missing = []
    for task in config.tasks:
        task_dir = dataset / task
        if not (task_dir / "task.toml").is_file():
            missing.append(task)
    facts["tasks_present"] = len(config.tasks) - len(missing)
    if missing:
        report.error("tasks are not checked out: " + ", ".join(missing))


def _check_external_config(
    config: BenchmarkConfig,
    report: CheckReport,
    external_config: dict[str, Any],
) -> None:
    report.facts["external_config"] = {
        "path": str(config.external_config.relative_to(config.external_repo))
        if config.external_config.is_relative_to(config.external_repo)
        else str(config.external_config),
        "provider": external_config.get("provider"),
        "concurrency": external_config.get("concurrency"),
    }
    if external_config.get("concurrency") != 1:
        report.error("external config must keep concurrency at 1")
    allowed_providers = external_config.get("allowed_providers") or []
    if config.provider not in allowed_providers:
        report.error(f"external config does not allow provider {config.provider!r}")
    hosts = (external_config.get("allowed_agent_hosts") or {}).get(config.provider, [])
    if "opencode.ai" not in hosts:
        report.error("external config does not allow the opencode.ai agent host")


def _check_required_texts(config: BenchmarkConfig, report: CheckReport) -> None:
    _check_text_contains(
        config.external_repo / "benchmark/adapters/spore_bridge.py",
        SPORE_REQUIRED_FLAGS,
        report,
    )
    _check_text_contains(
        config.external_repo / "benchmark/adapters/pig_plugins.py",
        PIG_MINIMAL_REQUIRED,
        report,
    )
    _check_text_contains(
        config.external_repo / "benchmark/pilot.py",
        ("benchmark.adapters.spore:SporeAgent", "PigPluginsMinimalAgent"),
        report,
    )


def preflight(
    config: BenchmarkConfig,
    *,
    auth_file: Path | None = None,
    require_auth: bool = True,
    check_tools: bool = True,
) -> CheckReport:
    report = CheckReport()
    _check_auth(auth_file, report, require_auth)
    if not config.external_repo.is_dir():
        report.error(f"external repo not found: {config.external_repo}")
        return report
    if not config.external_config.is_file():
        report.error(f"external config not found: {config.external_config}")
        return report

    external_config: dict[str, Any] | None = None
    try:
        external_config = read_external_config(config.external_config)
    except ExternalError as error:
        report.error(str(error))

    git = git_info(config.external_repo)
    report.facts["external_git"] = git
    if git.get("available") and git.get("dirty"):
        report.warn(
            "external checkout has uncommitted changes; the manifest records a "
            "source fingerprint, but the checkout is not reproducible from git alone"
        )

    if external_config is not None:
        _check_external_config(config, report, external_config)

    try:
        fingerprint = source_fingerprint(config.external_repo)
        report.facts["external_source"] = fingerprint
    except (ExternalError, OSError, json.JSONDecodeError) as error:
        report.error(str(error))

    _check_required_texts(config, report)
    if external_config is not None:
        _check_binaries(config.external_repo, external_config, report)
        if check_tools:
            _check_tools(report, external_config)
    _check_dataset(config, report)
    report.facts["host"] = {
        "python": sys.version.split()[0],
        "platform": sys.platform,
    }
    return report


def stage_external_config(
    external_config: dict[str, Any],
    config: BenchmarkConfig,
    batch: Batch,
    *,
    experiment: str,
) -> dict[str, Any]:
    staged = copy.deepcopy(external_config)
    staged["provider"] = config.provider
    staged["model"] = config.model
    staged["reasoning"] = config.reasoning
    staged["harnesses"] = list(config.harnesses)
    staged["attempts"] = config.attempts
    staged["concurrency"] = 1
    staged["experiment"] = experiment
    staged.pop("auth_file", None)
    dataset = staged.setdefault("dataset", {})
    if not isinstance(dataset, dict):
        raise ExternalError("external config dataset must be an object")
    dataset["pilot_tasks"] = list(batch.tasks)
    return staged


def build_command(
    config: BenchmarkConfig,
    *,
    staged_config: Path,
    output: Path,
    auth_file: Path,
    workers_per_harness: int,
    resume: bool,
) -> list[str]:
    command = [
        sys.executable,
        "-m",
        "benchmark.parallel",
        "--config",
        str(staged_config),
        "--output",
        str(output),
        "--dataset",
        str(config.dataset_path),
        "--workers-per-harness",
        str(workers_per_harness),
        "--auth-file",
        str(auth_file),
        "--min-login-hours",
        str(config.min_login_hours),
    ]
    if resume:
        command.append("--resume")
    return command


def ensure_output_is_external(config: BenchmarkConfig, run_dir: Path) -> None:
    resolved = run_dir.expanduser().resolve()
    for protected, label in (
        (config.external_repo, "external benchmark repository"),
        (config.dataset_path, "task dataset"),
    ):
        if resolved == protected or resolved.is_relative_to(protected):
            raise ConfigError(
                f"output directory must not be inside the {label}: {resolved}"
            )
