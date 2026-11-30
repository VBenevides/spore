"""Load and validate the reusable pig-minimal versus Spore-minimal benchmark config."""

from __future__ import annotations

import hashlib
import json
import os
import re
from dataclasses import dataclass
from pathlib import Path
from typing import Any

DEFAULT_CONFIG = Path(__file__).with_name("benchmark.json")
PIG_MINIMAL = "pig-plugins (minimal)"
SPORE = "spore"
REQUIRED_HARNESSES = (PIG_MINIMAL, SPORE)
REASONING_LEVELS = (
    "default",
    "off",
    "minimal",
    "low",
    "medium",
    "high",
    "xhigh",
    "max",
)
_RUN_ID = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]*$")


class ConfigError(ValueError):
    """The benchmark configuration is missing or inconsistent."""


@dataclass(frozen=True)
class Batch:
    index: int
    name: str
    tasks: tuple[str, ...]


@dataclass(frozen=True)
class BenchmarkConfig:
    raw: dict[str, Any]
    path: Path
    base: Path
    external_repo: Path
    external_config: Path
    dataset_path: Path
    output_root: Path

    @property
    def experiment(self) -> str:
        return self.raw["experiment"]

    @property
    def provider(self) -> str:
        return self.raw["provider"]

    @property
    def model(self) -> str:
        return self.raw["model"]

    @property
    def reasoning(self) -> str:
        return self.raw["reasoning"]

    @property
    def harnesses(self) -> tuple[str, ...]:
        return tuple(self.raw["harnesses"])

    @property
    def attempts(self) -> int:
        return int(self.raw["attempts"])

    @property
    def tasks(self) -> tuple[str, ...]:
        return tuple(self.raw["dataset"]["pilot_tasks"])

    @property
    def batching(self) -> dict[str, Any]:
        return self.raw["batching"]

    @property
    def task_batch_size(self) -> int:
        return int(self.batching["task_batch_size"])

    @property
    def workers_per_harness(self) -> int:
        return int(self.batching["workers_per_harness"])

    @property
    def poll_seconds(self) -> float:
        return float(self.batching.get("poll_seconds", 5))

    @property
    def stop_on_rate_limit(self) -> bool:
        return bool(self.batching.get("stop_on_rate_limit", True))

    @property
    def batch_timeout_seconds(self) -> float | None:
        value = self.batching.get("batch_timeout_seconds")
        return None if value is None else float(value)

    @property
    def min_login_hours(self) -> float:
        return float(self.raw["auth"].get("min_login_hours", 12))

    @property
    def auth_file_env(self) -> str | None:
        value = self.raw["auth"].get("file_env")
        return value if isinstance(value, str) and value else None

    @property
    def dataset_revision(self) -> str:
        return self.raw["dataset"]["revision"]

    @property
    def expected_attempts(self) -> int:
        return len(self.tasks) * len(self.harnesses) * self.attempts

    def batches(self) -> list[Batch]:
        size = self.task_batch_size
        result = []
        for offset in range(0, len(self.tasks), size):
            index = offset // size + 1
            result.append(
                Batch(
                    index=index,
                    name=f"{index:03d}",
                    tasks=self.tasks[offset : offset + size],
                )
            )
        return result


def _require_object(value: Any, label: str) -> dict[str, Any]:
    if not isinstance(value, dict):
        raise ConfigError(f"{label} must be an object")
    return value


def _require_string(value: Any, label: str) -> str:
    if not isinstance(value, str) or not value.strip():
        raise ConfigError(f"{label} must be a non-empty string")
    return value


def _require_int(
    value: Any, label: str, minimum: int, maximum: int | None = None
) -> int:
    if isinstance(value, bool) or not isinstance(value, int):
        raise ConfigError(f"{label} must be an integer")
    if value < minimum or (maximum is not None and value > maximum):
        suffix = f"..{maximum}" if maximum is not None else " or greater"
        raise ConfigError(f"{label} must be {minimum}{suffix}")
    return value


def _require_number(
    value: Any, label: str, *, minimum: float, allow_none: bool = False
) -> float | None:
    if value is None and allow_none:
        return None
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        raise ConfigError(f"{label} must be a number")
    if value < minimum:
        raise ConfigError(f"{label} must be at least {minimum}")
    return float(value)


def _validate_harnesses(raw: dict[str, Any]) -> None:
    harnesses = raw.get("harnesses")
    if not isinstance(harnesses, list) or not all(
        isinstance(item, str) for item in harnesses
    ):
        raise ConfigError("harnesses must be a list of strings")
    if len(harnesses) != len(set(harnesses)) or set(harnesses) != set(
        REQUIRED_HARNESSES
    ):
        raise ConfigError(
            "harnesses must contain exactly pig-plugins (minimal) and spore"
        )


def _validate_batching(raw: dict[str, Any]) -> None:
    batching = _require_object(raw.get("batching"), "batching")
    _require_int(batching.get("task_batch_size"), "batching.task_batch_size", 1, 100)
    _require_int(
        batching.get("workers_per_harness"),
        "batching.workers_per_harness",
        1,
        3,
    )
    _require_number(
        batching.get("poll_seconds", 5),
        "batching.poll_seconds",
        minimum=1,
    )
    if not isinstance(batching.get("stop_on_rate_limit", True), bool):
        raise ConfigError("batching.stop_on_rate_limit must be true or false")
    _require_number(
        batching.get("batch_timeout_seconds"),
        "batching.batch_timeout_seconds",
        minimum=1,
        allow_none=True,
    )


def _validate_dataset(raw: dict[str, Any]) -> None:
    dataset = _require_object(raw.get("dataset"), "dataset")
    _require_string(dataset.get("repository"), "dataset.repository")
    revision = _require_string(dataset.get("revision"), "dataset.revision")
    if len(revision) < 7:
        raise ConfigError("dataset.revision must be a git revision")
    _require_string(dataset.get("path"), "dataset.path")
    tasks = dataset.get("pilot_tasks")
    if not isinstance(tasks, list) or not tasks:
        raise ConfigError("dataset.pilot_tasks must be a non-empty list")
    if not all(isinstance(task, str) and task.strip() for task in tasks):
        raise ConfigError("dataset.pilot_tasks must contain non-empty strings")
    if len(tasks) != len(set(tasks)):
        raise ConfigError("dataset.pilot_tasks contains duplicate task IDs")


def _validate_auth(raw: dict[str, Any]) -> None:
    auth = _require_object(raw.get("auth"), "auth")
    file_env = auth.get("file_env")
    if file_env is not None and (not isinstance(file_env, str) or not file_env.strip()):
        raise ConfigError("auth.file_env must be a non-empty string or null")
    _require_number(
        auth.get("min_login_hours", 12),
        "auth.min_login_hours",
        minimum=0,
    )


def _validate(data: Any) -> dict[str, Any]:
    raw = _require_object(data, "config")
    if raw.get("schema_version") != 1:
        raise ConfigError("schema_version must be 1")
    _require_string(raw.get("experiment"), "experiment")
    if raw.get("provider") != "opencode-go":
        raise ConfigError(
            "provider must be opencode-go; the Spore adapter supports only that provider"
        )
    _require_string(raw.get("model"), "model")
    if raw.get("reasoning") not in REASONING_LEVELS:
        raise ConfigError("reasoning must be one of: " + ", ".join(REASONING_LEVELS))
    _validate_harnesses(raw)
    _require_int(raw.get("attempts"), "attempts", 1, 20)
    _validate_batching(raw)
    _validate_dataset(raw)
    external = _require_object(raw.get("external"), "external")
    _require_string(external.get("repo"), "external.repo")
    _require_string(external.get("config"), "external.config")
    _validate_auth(raw)
    _require_string(raw.get("output_root"), "output_root")
    return raw


def load_config(
    path: str | os.PathLike[str] = DEFAULT_CONFIG,
    *,
    external_repo: str | os.PathLike[str] | None = None,
) -> BenchmarkConfig:
    config_path = Path(path).expanduser().resolve()
    try:
        raw = json.loads(config_path.read_text())
    except FileNotFoundError as error:
        raise ConfigError(f"config not found: {config_path}") from error
    except json.JSONDecodeError as error:
        raise ConfigError(f"invalid JSON in {config_path}: {error}") from error
    raw = _validate(raw)
    base = config_path.parent

    external_value = (
        Path(external_repo).expanduser()
        if external_repo is not None
        else Path(raw["external"]["repo"]).expanduser()
    )
    external_path = (
        external_value if external_value.is_absolute() else (base / external_value)
    ).resolve()
    external_config = (external_path / raw["external"]["config"]).resolve()
    dataset_path = (external_path / raw["dataset"]["path"]).resolve()
    output_root = (base / raw["output_root"]).resolve()
    return BenchmarkConfig(
        raw=raw,
        path=config_path,
        base=base,
        external_repo=external_path,
        external_config=external_config,
        dataset_path=dataset_path,
        output_root=output_root,
    )


def canonical_json(value: Any) -> str:
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=True)


def config_digest(config: BenchmarkConfig) -> str:
    return hashlib.sha256(canonical_json(config.raw).encode()).hexdigest()


def resolve_auth_file(
    config: BenchmarkConfig,
    explicit: str | os.PathLike[str] | None = None,
    *,
    environ: dict[str, str] | None = None,
) -> Path | None:
    if explicit is not None:
        return Path(explicit).expanduser().resolve()
    environment = os.environ if environ is None else environ
    if config.auth_file_env and environment.get(config.auth_file_env):
        return Path(environment[config.auth_file_env]).expanduser().resolve()
    return None


def validate_run_id(value: str) -> str:
    value = value.strip()
    if not _RUN_ID.match(value):
        raise ConfigError(
            "run id must start with a letter or digit and contain only letters, "
            "digits, '.', '_' or '-'"
        )
    return value


def auth_reference(config: BenchmarkConfig) -> str:
    if config.auth_file_env:
        return f"--auth-file or ${config.auth_file_env}"
    return "--auth-file"
