"""Offline regression tests for the isolated runtime measurement tool."""

import importlib.util
import json
import os
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

SPEC = importlib.util.spec_from_file_location(
    "runtime_benchmark", Path(__file__).parents[1] / "runtime.py"
)
if SPEC is None or SPEC.loader is None:
    raise RuntimeError("Cannot load the runtime benchmark module.")
runtime = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(runtime)


class RuntimeBenchmarkTests(unittest.TestCase):
    def test_empty_and_single_turn_journals(self):
        with tempfile.TemporaryDirectory() as directory:
            for turns in (0, 1):
                path = Path(directory) / f"{turns}.jsonl"
                result = runtime.journal(path, turns, "text")
                rows = [json.loads(line) for line in path.read_text().splitlines()]
                self.assertEqual(result["history_messages"], turns * 2)
                self.assertEqual(len(rows), turns * 2 + 1)
                for index, row in enumerate(rows, 1):
                    self.assertEqual(row["id"], index)
                    self.assertEqual(row["parent"], index - 1 if index > 1 else None)

    def test_matched_journals_have_equal_hashes(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            first = runtime.journal(root / "a", 100, "text", workspace=root)
            second = runtime.journal(root / "b", 100, "text", workspace=root)
            self.assertEqual(first, second)

    def test_unicode_and_tools_survive_fixture_encoding(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "fixture"
            text = "界 e\u0301 👩‍💻 \t\n"
            result = runtime.journal(path, 2, text, True)
            rows = [json.loads(line)["entry"] for line in path.read_text().splitlines()]
            self.assertEqual(result["history_messages"], 8)
            self.assertEqual(rows[3]["message"]["text"], text)
            self.assertEqual(rows[3]["id"], rows[2]["message"]["tool_calls"][0]["id"])

    def test_images_and_opaque_metadata_survive_encoding(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "fixture"
            runtime.journal(path, 2, "payload", metadata=True, images=True)
            rows = [json.loads(line)["entry"] for line in path.read_text().splitlines()]
            image = rows[1]["message"]["images"][0]
            self.assertEqual(image["source"], "fixture.png")
            self.assertEqual(
                runtime.base64.b64decode(image["data"]), runtime.synthetic_png()
            )
            self.assertEqual(
                rows[2]["message"]["provider_data"]["perf_payload"], "e" * 32768
            )

    def test_synthetic_png_has_valid_chunks(self):
        data = runtime.synthetic_png()
        self.assertEqual(data[:8], b"\x89PNG\r\n\x1a\n")
        offset = 8
        kinds = []
        while offset < len(data):
            size = runtime.struct.unpack(">I", data[offset : offset + 4])[0]
            kind = data[offset + 4 : offset + 8]
            body = data[offset + 8 : offset + 8 + size]
            crc = runtime.struct.unpack(
                ">I", data[offset + 8 + size : offset + 12 + size]
            )[0]
            self.assertEqual(crc, runtime.zlib.crc32(kind + body))
            kinds.append(kind)
            if kind == b"IDAT":
                self.assertEqual(runtime.zlib.decompress(body), bytes(5))
            offset += size + 12
        self.assertEqual(kinds, [b"IHDR", b"IDAT", b"IEND"])

    def test_runtime_experiments_are_explicit_and_isolated(self):
        with mock.patch.dict(
            os.environ, {"OPENAI_API_KEY": "must-not-leak", "GOGC": "77"}, clear=True
        ):
            default = runtime.launch_environment(Path("/private/home"))
            self.assertNotIn("OPENAI_API_KEY", default)
            self.assertNotIn("GOGC", default)
            self.assertEqual(default["GOMAXPROCS"], "4")
            self.assertEqual(default["TOKIO_WORKER_THREADS"], "4")
            candidate = runtime.launch_environment(
                Path("/private/home"), {"GOGC": "50", "GOMEMLIMIT": "64MiB"}
            )
            self.assertEqual(candidate["GOGC"], "50")
            self.assertEqual(candidate["GOMEMLIMIT"], "64MiB")
            self.assertEqual(os.environ["GOGC"], "77")
            with self.assertRaises(ValueError):
                runtime.launch_environment(
                    Path("/private/home"), {"OPENAI_API_KEY": "not-allowed"}
                )

    def test_missing_binary_does_not_leak_pty_descriptors(self):
        with tempfile.TemporaryDirectory() as directory:
            before = len(list(Path("/proc/self/fd").iterdir()))
            with self.assertRaises(FileNotFoundError):
                runtime.Terminal([str(Path(directory) / "missing")], directory, {})
            self.assertEqual(len(list(Path("/proc/self/fd").iterdir())), before)

    def test_timeout_cleanup_stops_process_group(self):
        terminal = runtime.Terminal(
            [sys.executable, "-c", "import time; time.sleep(60)"], "/", {}
        )
        try:
            with self.assertRaises(TimeoutError):
                terminal.until([b"not present"], 0.02)
        finally:
            terminal.close()
        self.assertIsNotNone(terminal.process.poll())
        with self.assertRaises(ProcessLookupError):
            os.killpg(terminal.process.pid, 0)

    def test_fixture_permissions_and_exclusive_creation(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "journal"
            runtime.journal(path, 1, "fixture")
            self.assertEqual(path.stat().st_mode & 0o777, 0o600)
            with self.assertRaises(FileExistsError):
                runtime.journal(path, 1, "replacement")

    def test_percentiles_use_observed_samples(self):
        self.assertEqual(runtime.percentile(list(range(100)), 0.95), 94)
        self.assertEqual(runtime.percentile([3], 0.95), 3)

    def test_memory_samples_include_process_cpu_and_rss(self):
        samples = runtime.memory(os.getpid())
        current = next(row for row in samples if row["pid"] == os.getpid())
        self.assertGreater(current["rss_kib"], 0)
        self.assertGreater(current["pss_kib"], 0)
        self.assertGreaterEqual(current["high_water_rss_kib"], current["rss_kib"])
        self.assertGreaterEqual(current["cpu_ticks"], 0)


if __name__ == "__main__":
    unittest.main()
