"""Offline validation and path-safety tests for pig_spore config handling."""

from __future__ import annotations

import copy
import hashlib
import tempfile
import unittest
from pathlib import Path

from benchmarks.pig_spore.config import (
    DEFAULT_CONFIG,
    PIG_MINIMAL,
    SPORE,
    BenchmarkConfig,
    ConfigError,
    canonical_json,
    config_digest,
    load_config,
    resolve_auth_file,
    validate_run_id,
)
from benchmarks.pig_spore.external import ensure_output_is_external
from benchmarks.pig_spore.runner import allocate_run_dir
from support import base_config, write_json, write_text


class ConfigTestCase(unittest.TestCase):
    def setUp(self) -> None:
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.external = self.root / "external"
        self.external.mkdir()
        self.dataset = self.external / "dataset"
        self.dataset.mkdir()
        self.data = base_config(tasks=("task-a", "task-b"))
        self.path = write_json(self.root / "benchmark.json", self.data)

    def load(
        self, data: dict | None = None, name: str = "benchmark.json"
    ) -> BenchmarkConfig:
        path = write_json(self.root / name, self.data if data is None else data)
        return load_config(path)

    def assert_invalid(
        self,
        mutate,
        *,
        fragment: str | None = None,
    ) -> None:
        data = copy.deepcopy(self.data)
        mutate(data)
        path = write_json(self.root / "invalid.json", data)
        with self.assertRaises(ConfigError) as raised:
            load_config(path)
        if fragment is not None:
            self.assertIn(fragment, str(raised.exception))

    def test_a_valid_config_loads_paths_properties_and_batches(self) -> None:
        data = copy.deepcopy(self.data)
        data["attempts"] = 2
        data["batching"]["task_batch_size"] = 2
        config = self.load(data)

        self.assertEqual(config.experiment, "pig-spore-offline-test")
        self.assertEqual(config.provider, "opencode-go")
        self.assertEqual(config.model, "test-model")
        self.assertEqual(config.reasoning, "medium")
        self.assertEqual(config.harnesses, (PIG_MINIMAL, SPORE))
        self.assertEqual(config.attempts, 2)
        self.assertEqual(config.tasks, ("task-a", "task-b"))
        self.assertEqual(config.expected_attempts, 2 * 2 * 2)
        self.assertEqual(config.external_repo, self.external.resolve())
        self.assertEqual(
            config.external_config, (self.external / "config.json").resolve()
        )
        self.assertEqual(config.dataset_path, self.dataset.resolve())
        self.assertEqual(config.output_root, (self.root / "runs").resolve())

        batches = config.batches()
        self.assertEqual([batch.name for batch in batches], ["001"])
        self.assertEqual(batches[0].tasks, ("task-a", "task-b"))
        self.assertEqual(batches[0].index, 1)

    def test_task_batches_are_numbered_and_cover_every_task_once(self) -> None:
        data = copy.deepcopy(self.data)
        data["attempts"] = 1
        data["dataset"]["pilot_tasks"] = ["t1", "t2", "t3"]
        data["batching"]["task_batch_size"] = 1
        config = self.load(data)

        batches = config.batches()
        self.assertEqual([batch.name for batch in batches], ["001", "002", "003"])
        self.assertEqual(
            [batch.tasks for batch in batches], [("t1",), ("t2",), ("t3",)]
        )
        self.assertEqual(config.expected_attempts, 3 * 2 * 1)

    def test_external_repo_override_applies_to_relative_external_paths(self) -> None:
        data = copy.deepcopy(self.data)
        data["external"]["repo"] = "missing-external"
        override = self.root / "override-external"
        path = write_json(self.root / "override.json", data)
        config = load_config(path, external_repo=override)

        self.assertEqual(config.external_repo, override.resolve())
        self.assertEqual(config.external_config, (override / "config.json").resolve())
        self.assertEqual(config.dataset_path, (override / "dataset").resolve())

    def test_digest_uses_canonical_json_not_input_key_order(self) -> None:
        reordered = dict(reversed(list(self.data.items())))
        reordered["batching"] = dict(reversed(list(self.data["batching"].items())))
        first = self.load(self.data, name="first.json")
        second = self.load(reordered, name="second.json")

        self.assertEqual(canonical_json(self.data), canonical_json(reordered))
        self.assertEqual(config_digest(first), config_digest(second))
        self.assertEqual(
            config_digest(first),
            hashlib.sha256(canonical_json(self.data).encode()).hexdigest(),
        )

        changed = copy.deepcopy(self.data)
        changed["model"] = "another-model"
        third = self.load(changed, name="third.json")
        self.assertNotEqual(config_digest(first), config_digest(third))

    def test_missing_invalid_and_non_object_json_are_config_errors(self) -> None:
        missing = self.root / "missing.json"
        with self.assertRaises(ConfigError) as raised:
            load_config(missing)
        self.assertIn("config not found", str(raised.exception))

        invalid = write_text(self.root / "invalid.json", "{not json")
        with self.assertRaises(ConfigError) as raised:
            load_config(invalid)
        self.assertIn("invalid JSON", str(raised.exception))

        array = write_json(self.root / "array.json", [])
        with self.assertRaises(ConfigError) as raised:
            load_config(array)
        self.assertIn("must be an object", str(raised.exception))

    def test_required_scalars_are_type_and_value_checked(self) -> None:
        cases = {
            "schema": lambda data: data.__setitem__("schema_version", 2),
            "experiment": lambda data: data.__setitem__("experiment", "  "),
            "provider": lambda data: data.__setitem__("provider", "other-provider"),
            "model": lambda data: data.__setitem__("model", ""),
            "reasoning": lambda data: data.__setitem__("reasoning", "extreme"),
            "output_root": lambda data: data.__setitem__("output_root", ""),
        }
        for name, mutate in cases.items():
            with self.subTest(name=name):
                self.assert_invalid(mutate)

    def test_harnesses_must_be_exactly_the_two_required_unique_names(self) -> None:
        cases: tuple[object, ...] = (
            [],
            [PIG_MINIMAL],
            [SPORE],
            [PIG_MINIMAL, SPORE, SPORE],
            [PIG_MINIMAL, "another harness"],
            [PIG_MINIMAL, SPORE, "another harness"],
            "pig-plugins (minimal), spore",
        )
        for harnesses in cases:
            with self.subTest(harnesses=harnesses):
                self.assert_invalid(
                    lambda data, harnesses=harnesses: data.__setitem__(
                        "harnesses", harnesses
                    )
                )

    def test_attempt_and_batching_bounds_are_enforced(self) -> None:
        cases = {
            "attempts-zero": lambda data: data.__setitem__("attempts", 0),
            "attempts-too-many": lambda data: data.__setitem__("attempts", 21),
            "attempts-bool": lambda data: data.__setitem__("attempts", True),
            "attempts-string": lambda data: data.__setitem__("attempts", "1"),
            "batch-size-zero": lambda data: data["batching"].__setitem__(
                "task_batch_size", 0
            ),
            "batch-size-too-many": lambda data: data["batching"].__setitem__(
                "task_batch_size", 101
            ),
            "workers-zero": lambda data: data["batching"].__setitem__(
                "workers_per_harness", 0
            ),
            "workers-too-many": lambda data: data["batching"].__setitem__(
                "workers_per_harness", 4
            ),
            "poll-zero": lambda data: data["batching"].__setitem__("poll_seconds", 0.5),
            "stop-not-bool": lambda data: data["batching"].__setitem__(
                "stop_on_rate_limit", "yes"
            ),
            "timeout-zero": lambda data: data["batching"].__setitem__(
                "batch_timeout_seconds", 0
            ),
            "batching-not-object": lambda data: data.__setitem__("batching", []),
        }
        for name, mutate in cases.items():
            with self.subTest(name=name):
                self.assert_invalid(mutate)

    def test_batch_timeout_and_auth_defaults_are_accepted(self) -> None:
        data = copy.deepcopy(self.data)
        del data["batching"]["poll_seconds"]
        del data["batching"]["stop_on_rate_limit"]
        data["batching"]["batch_timeout_seconds"] = None
        data["auth"]["file_env"] = None
        del data["auth"]["min_login_hours"]
        config = self.load(data)

        self.assertEqual(config.poll_seconds, 5.0)
        self.assertIs(config.stop_on_rate_limit, True)
        self.assertIsNone(config.batch_timeout_seconds)
        self.assertIsNone(config.auth_file_env)
        self.assertEqual(config.min_login_hours, 12.0)

    def test_dataset_shape_revision_tasks_and_duplicates_are_checked(self) -> None:
        cases = {
            "dataset-not-object": lambda data: data.__setitem__("dataset", []),
            "repository": lambda data: data["dataset"].__setitem__("repository", ""),
            "revision-short": lambda data: data["dataset"].__setitem__(
                "revision", "abc123"
            ),
            "revision-not-string": lambda data: data["dataset"].__setitem__(
                "revision", 1234567
            ),
            "path": lambda data: data["dataset"].__setitem__("path", " "),
            "tasks-empty": lambda data: data["dataset"].__setitem__("pilot_tasks", []),
            "tasks-not-list": lambda data: data["dataset"].__setitem__(
                "pilot_tasks", "task-a"
            ),
            "tasks-non-string": lambda data: data["dataset"].__setitem__(
                "pilot_tasks", ["task-a", 1]
            ),
            "tasks-blank": lambda data: data["dataset"].__setitem__(
                "pilot_tasks", ["task-a", " "]
            ),
            "tasks-duplicate": lambda data: data["dataset"].__setitem__(
                "pilot_tasks", ["task-a", "task-a"]
            ),
        }
        for name, mutate in cases.items():
            with self.subTest(name=name):
                self.assert_invalid(mutate)

    def test_external_and_auth_fields_are_validated(self) -> None:
        cases = {
            "external-not-object": lambda data: data.__setitem__("external", None),
            "external-repo": lambda data: data["external"].__setitem__("repo", ""),
            "external-config": lambda data: data["external"].__setitem__("config", ""),
            "auth-not-object": lambda data: data.__setitem__("auth", []),
            "auth-file-env-empty": lambda data: data["auth"].__setitem__(
                "file_env", ""
            ),
            "auth-file-env-wrong-type": lambda data: data["auth"].__setitem__(
                "file_env", 3
            ),
            "min-login-negative": lambda data: data["auth"].__setitem__(
                "min_login_hours", -1
            ),
            "min-login-string": lambda data: data["auth"].__setitem__(
                "min_login_hours", "12"
            ),
        }
        for name, mutate in cases.items():
            with self.subTest(name=name):
                self.assert_invalid(mutate)

    def test_auth_file_resolution_precedence(self) -> None:
        config = self.load()
        explicit = self.root / "explicit-auth.json"
        environment_path = self.root / "environment-auth.json"

        self.assertEqual(
            resolve_auth_file(
                config,
                explicit,
                environ={"PIG_SPORE_TEST_AUTH": str(environment_path)},
            ),
            explicit.resolve(),
        )
        self.assertEqual(
            resolve_auth_file(
                config,
                environ={"PIG_SPORE_TEST_AUTH": str(environment_path)},
            ),
            environment_path.resolve(),
        )
        self.assertIsNone(resolve_auth_file(config, environ={}))
        self.assertIsNone(
            resolve_auth_file(config, environ={"PIG_SPORE_TEST_AUTH": ""})
        )

        no_env_config = self.load(
            {**self.data, "auth": {**self.data["auth"], "file_env": None}},
            name="no-env.json",
        )
        self.assertIsNone(
            resolve_auth_file(
                no_env_config, environ={"PIG_SPORE_TEST_AUTH": str(environment_path)}
            )
        )

    def test_run_ids_reject_traversal_separators_and_empty_values(self) -> None:
        self.assertEqual(validate_run_id("  run-1_a.b  "), "run-1_a.b")
        for value in (
            "",
            "   ",
            "..",
            "../escape",
            "a/b",
            "a\\b",
            "/absolute",
            ".hidden",
            "-leading-dash",
            "line\nbreak",
        ):
            with self.subTest(value=value), self.assertRaises(ConfigError):
                validate_run_id(value)

    def test_run_allocation_cannot_escape_the_output_root(self) -> None:
        config = self.load()
        run_dir = allocate_run_dir(config, "safe-run")
        self.assertEqual(run_dir.parent, config.output_root)
        self.assertEqual(run_dir.name, "safe-run")

        with self.assertRaises(ConfigError):
            allocate_run_dir(config, "../escape")

    def test_output_directories_inside_external_or_dataset_are_refused(self) -> None:
        config = self.load()
        self.external.mkdir(exist_ok=True)
        self.dataset.mkdir(exist_ok=True)

        for protected in (config.external_repo, config.dataset_path):
            for candidate in (protected, protected / "run"):
                with (
                    self.subTest(protected=protected, candidate=candidate),
                    self.assertRaises(ConfigError),
                ):
                    ensure_output_is_external(config, candidate)

        allowed = self.root / "runs" / "run"
        ensure_output_is_external(config, allowed)

    def test_shipped_benchmark_config_passes_validation(self) -> None:
        config = load_config(DEFAULT_CONFIG)
        self.assertEqual(config.provider, "opencode-go")
        self.assertEqual(len(config.harnesses), 2)
        self.assertTrue(config.tasks)
        self.assertTrue(config.external_config.name)


if __name__ == "__main__":
    unittest.main()
