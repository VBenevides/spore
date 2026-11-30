"""Durable checkpoint, milestone journal and run lock helpers."""

from __future__ import annotations

import fcntl
import json
import os
import tempfile
from collections.abc import Iterator
from contextlib import contextmanager
from datetime import UTC, datetime
from pathlib import Path
from typing import Any


class CheckpointError(RuntimeError):
    """A checkpoint is unreadable or cannot be updated safely."""


class AlreadyRunning(CheckpointError):
    """Another process holds the run lock."""


def now_iso() -> str:
    return datetime.now(UTC).isoformat(timespec="seconds")


def atomic_write_json(path: Path, value: Any, *, mode: int = 0o600) -> None:
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    descriptor, temporary_name = tempfile.mkstemp(
        prefix=f".{path.name}.", suffix=".tmp", dir=str(path.parent)
    )
    temporary = Path(temporary_name)
    try:
        os.fchmod(descriptor, mode)
        with os.fdopen(descriptor, "w") as stream:
            json.dump(value, stream, indent=2, sort_keys=True)
            stream.write("\n")
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(temporary, path)
    finally:
        try:
            temporary.unlink()
        except FileNotFoundError:
            pass


def read_json(path: Path) -> Any:
    try:
        return json.loads(Path(path).read_text())
    except FileNotFoundError as error:
        raise CheckpointError(f"file not found: {path}") from error
    except json.JSONDecodeError as error:
        raise CheckpointError(f"invalid JSON in {path}: {error}") from error


def read_json_optional(path: Path) -> Any | None:
    try:
        return read_json(path)
    except CheckpointError:
        return None


def append_milestone(path: Path, record: dict[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    line = json.dumps(record, sort_keys=True, separators=(",", ":"))
    with path.open("a") as stream:
        stream.write(line + "\n")
        stream.flush()
        os.fsync(stream.fileno())


def read_milestones(path: Path) -> list[dict[str, Any]]:
    result: list[dict[str, Any]] = []
    try:
        lines = Path(path).read_text().splitlines()
    except FileNotFoundError:
        return result
    for number, line in enumerate(lines, 1):
        if not line.strip():
            continue
        try:
            value = json.loads(line)
        except json.JSONDecodeError:
            result.append(
                {
                    "event": "malformed_milestone_line",
                    "line": number,
                    "malformed": True,
                }
            )
            continue
        if isinstance(value, dict):
            result.append(value)
    return result


class MilestoneLog:
    """Append-only observed run events. Duplicate keys are suppressed."""

    def __init__(self, path: Path):
        self.path = Path(path)
        self.seen: set[tuple[Any, ...]] = set()
        for record in read_milestones(self.path):
            if record.get("malformed"):
                continue
            self.seen.add(self._key_from_record(record))

    @staticmethod
    def _key_from_record(record: dict[str, Any]) -> tuple[Any, ...]:
        return (
            record.get("event"),
            record.get("batch"),
            record.get("task"),
            record.get("harness"),
            record.get("attempt"),
            record.get("phase"),
        )

    def emit(self, event: str, **fields: Any) -> bool:
        record = {"at": now_iso(), "event": event, **fields}
        key = self._key_from_record(record)
        if key in self.seen:
            return False
        append_milestone(self.path, record)
        self.seen.add(key)
        return True


@contextmanager
def run_lock(path: Path) -> Iterator[None]:
    path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    descriptor = os.open(path, os.O_CREAT | os.O_RDWR, 0o600)
    try:
        try:
            fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError as error:
            raise AlreadyRunning(f"run lock is already held: {path}") from error
        os.ftruncate(descriptor, 0)
        os.write(descriptor, f"{os.getpid()}\n".encode())
        os.fsync(descriptor)
        yield
    finally:
        try:
            fcntl.flock(descriptor, fcntl.LOCK_UN)
        finally:
            os.close(descriptor)
