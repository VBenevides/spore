"""Offline tests for the Pi-Bolt comparison. No product binaries are needed."""

import contextlib
import importlib.util
import io
import json
import signal
import ssl
import subprocess
import sys
import tempfile
import time
import unittest
import urllib.error
import urllib.request
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[1] / "pi_bolt.py"
SPEC = importlib.util.spec_from_file_location("pi_bolt", SCRIPT)
if SPEC is None or SPEC.loader is None:
    raise RuntimeError("Cannot load the Pi-Bolt benchmark module.")
pi_bolt = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(pi_bolt)


def executable(path, body):
    path.write_text("#!/bin/sh\n" + body)
    path.chmod(0o755)
    return path


def fake_tools(directory, body):
    """A fake Pi-Bolt and a fake Spore build that all run body."""
    spore = directory / "spore"
    spore.mkdir()
    for name in ("spore-tui", "spore-server"):
        executable(spore / name, body)
    return executable(directory / "pi-bolt", body), spore


def running(pid):
    try:
        return Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()[0] != "Z"
    except OSError:
        return False


class PiBoltTests(unittest.TestCase):
    def test_absent_pi_bolt_is_named(self):
        with tempfile.TemporaryDirectory() as directory:
            missing = Path(directory) / "nowhere" / "pi-bolt"
            with self.assertRaises(SystemExit) as stop:
                pi_bolt.main(
                    ["--pi-bolt", str(missing), "--output", directory + "/out"]
                )
            self.assertIn(str(missing), str(stop.exception))
            self.assertNotEqual(stop.exception.code, 0)
            self.assertFalse(Path(directory, "out").exists())

    def test_failed_run_marks_the_report(self):
        for body in ("exit 3\n", "echo no end marker\n"):
            with self.subTest(body=body), tempfile.TemporaryDirectory() as directory:
                binary, spore = fake_tools(Path(directory), body)
                output = Path(directory) / "out"
                with contextlib.redirect_stdout(io.StringIO()):
                    status = pi_bolt.main(
                        [
                            "--pi-bolt",
                            str(binary),
                            "--spore",
                            str(spore),
                            "--output",
                            str(output),
                            "--runs",
                            "1",
                            "--workloads",
                            "oneshot",
                        ]
                    )
                report = json.loads((output / "report.json").read_text())
                self.assertEqual(status, 1)
                self.assertEqual(report["status"], "failed")
                self.assertEqual(len(report["failures"]), 2, report["failures"])

    def test_tool_call_ids_are_unique_across_prompts(self):
        def body(prompts):
            messages = [{"role": "user", "content": "read"}] * prompts
            return json.dumps({"messages": messages}, separators=(",", ":")).encode()

        identifiers = []
        for request in (body(1), body(2), body(2)):
            for event in pi_bolt.fake_model.reply(request):
                if b'"tool_calls": [{"index": 0, "id"' in event:
                    data = json.loads(event.removeprefix(b"data: "))
                    identifiers.append(
                        data["choices"][0]["delta"]["tool_calls"][0]["id"]
                    )
        self.assertEqual(len(identifiers), 3)
        self.assertEqual(len(set(identifiers)), 3)

    def test_different_request_sizes_are_flagged(self):
        for spore, flagged in (([100, 105], False), ([100, 140], True), ([10], True)):
            with self.subTest(spore=spore):
                flags = pi_bolt.size_flags(
                    {"resume": {"pi-bolt": [100, 100], "spore": spore}}, 0.10
                )
                self.assertEqual(bool(flags), flagged, flags)

    def test_interrupt_leaves_no_process(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            marker = root / "started"
            binary, spore = fake_tools(
                root,
                f'[ "$1" = --version ] && exit 0\nsleep 60 &\necho $! > {marker}\nwait\n',
            )
            output = root / "out"
            bench = subprocess.Popen(
                [
                    sys.executable,
                    str(SCRIPT),
                    "--pi-bolt",
                    str(binary),
                    "--spore",
                    str(spore),
                    "--output",
                    str(output),
                    "--runs",
                    "1",
                    "--workloads",
                    "oneshot",
                ],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            try:
                deadline = time.monotonic() + 30
                while not (marker.exists() and marker.read_text().strip()):
                    self.assertLess(
                        time.monotonic(), deadline, "the tool did not start"
                    )
                    time.sleep(0.01)
                # The fake model server, the tool, and the child of the tool.
                children = pi_bolt.runtime.process_tree(bench.pid) - {bench.pid}
                self.assertGreaterEqual(len(children), 3)
                bench.send_signal(signal.SIGINT)
                self.assertEqual(bench.wait(timeout=30), 1)
                deadline = time.monotonic() + 5
                while any(map(running, children)) and time.monotonic() < deadline:
                    time.sleep(0.01)
                self.assertEqual([pid for pid in children if running(pid)], [])
                report = json.loads((output / "report.json").read_text())
                self.assertEqual(report["failures"], ["interrupted"])
            finally:
                if bench.poll() is None:
                    bench.kill()
                    bench.wait()

    def test_rounds_interleave_the_tools_and_record_load(self):
        order = []

        class Recorded(pi_bolt.Workloads):
            def oneshot(self, name):
                order.append(name)
                return {"wall_ms": float(len(order))}

        with tempfile.TemporaryDirectory() as directory:
            binary, spore = fake_tools(Path(directory), "echo tool 1.0\n")
            output = Path(directory) / "out"
            original, pi_bolt.Workloads = pi_bolt.Workloads, Recorded
            try:
                with contextlib.redirect_stdout(io.StringIO()):
                    status = pi_bolt.main(
                        [
                            "--pi-bolt",
                            str(binary),
                            "--spore",
                            str(spore),
                            "--output",
                            str(output),
                            "--runs",
                            "3",
                            "--workloads",
                            "oneshot",
                        ]
                    )
            finally:
                pi_bolt.Workloads = original
            report = json.loads((output / "report.json").read_text())
        self.assertEqual(status, 0)
        self.assertEqual(order[:4], ["pi-bolt", "spore", "spore", "pi-bolt"])
        self.assertEqual(len(report["load"]["oneshot"]), 4)
        self.assertEqual(
            report["workloads"]["oneshot"]["spore"]["wall_ms"]["samples"], 3
        )
        # Both versions and every binary hash identify what ran.
        self.assertEqual(
            (report["pi_bolt_version"], report["spore_version"]),
            ("tool 1.0", "tool 1.0"),
        )
        self.assertEqual(
            sorted(Path(path).name for path in report["binary_sha256"]),
            ["pi-bolt", "spore-server", "spore-tui"],
        )

    def test_one_missed_workload_is_named_when_the_mean_passes(self):
        def timed(spore, pi):
            return {
                name: {"wall_ms": {"median": value, "p95": value}}
                for name, value in (("spore", spore), ("pi-bolt", pi))
            }

        workloads = {"fast": timed(1, 100), "slow": timed(11, 10)}
        misses = {name: pi_bolt.judge(data) for name, data in workloads.items()}
        self.assertEqual(misses["fast"], [])
        self.assertEqual(len(misses["slow"]), 2, misses["slow"])

    def test_memory_growth_is_a_miss_even_when_faster(self):
        def row(time_ms, rss):
            return {
                "wall_ms": {"median": time_ms, "p95": time_ms},
                "peak_rss_mib": {"median": rss, "p95": rss},
            }

        misses = pi_bolt.judge(
            {"spore": row(1, 106), "pi-bolt": row(10, 40), "baseline": row(20, 100)}
        )
        self.assertEqual(len(misses), 1, misses)
        self.assertIn("peak_rss_mib", misses[0])

    def test_fake_model_requires_trust_and_cleans_up_tls(self):
        with pi_bolt.start_server(None) as (server, port, certificate):
            url = f"https://127.0.0.1:{port}/v1/chat/completions"
            with self.assertRaises(urllib.error.URLError) as caught:
                urllib.request.urlopen(url, timeout=5)
            self.assertIsInstance(caught.exception.reason, ssl.SSLCertVerificationError)
            self.assertEqual(
                certificate.with_name("private-key.pem").stat().st_mode & 0o777, 0o600
            )
            with tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                for name in ("pi-bolt", "spore"):
                    tool = pi_bolt.Tool(
                        name, root / name, port, Path("/bin/true"), root, certificate
                    )
                    self.assertEqual(tool.env["SSL_CERT_FILE"], str(certificate))
                    self.assertEqual(tool.env["NODE_EXTRA_CA_CERTS"], str(certificate))
        self.assertIsNotNone(server.poll())
        self.assertFalse(certificate.exists())

    def test_paced_reply_arrives_with_delays(self):
        with pi_bolt.start_server(None) as (_, port, certificate):
            context = ssl.create_default_context(cafile=str(certificate))

            def post(prompt):
                body = json.dumps(
                    {"messages": [{"role": "user", "content": prompt}]},
                    separators=(",", ":"),
                )
                started = time.monotonic()
                url = f"https://127.0.0.1:{port}/v1/chat/completions"
                with urllib.request.urlopen(
                    url, body.encode(), timeout=30, context=context
                ) as response:
                    events = response.read().count(b"data: ")
                return time.monotonic() - started, events

            elapsed, events = post(pi_bolt.fake_model.PACED_MARKER.decode())
            self.assertGreaterEqual(elapsed, events * pi_bolt.fake_model.PACE_SECONDS)

    def test_both_tools_get_the_same_model_limits(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            pi = pi_bolt.Tool("pi-bolt", root / "pi", 1, Path("/bin/true"), None)
            spore = pi_bolt.Tool("spore", root / "spore", 1, None, root)
            model = json.loads((pi.state / "models.json").read_text())["providers"][
                "fake"
            ]["models"][0]
            (entry,) = json.loads((spore.state / "model-catalog.json").read_text())[
                "sources"
            ]["bench"]["models"]
            self.assertEqual(
                (model["contextWindow"], model["maxTokens"]),
                (entry["context_tokens"], entry["output_tokens"]),
            )
            self.assertEqual(spore.env["SPORE_MODEL_CATALOG_REFRESH"], "off")

    def test_only_the_sandboxed_command_uses_the_default_backend(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            tool = pi_bolt.Tool("spore", root / "spore", 1, None, root)
            self.assertIn("--backend", tool.command)
            tool.use_sandbox()
            self.assertNotIn("--backend", tool.command)
            self.assertNotIn("none", tool.command)

    def test_a_summary_request_gets_a_summary(self):
        for marker in pi_bolt.fake_model.SUMMARY_MARKERS:
            body = (
                b'{"messages":[{"role":"system","content":"'
                + marker
                + b'"},{"role":"user","content":"x"}]}'
            )
            stream = b"".join(pi_bolt.fake_model.reply(body))
            self.assertIn(b"## Goal", stream)
            self.assertNotIn(b"tool_calls", stream)


if __name__ == "__main__":
    unittest.main()
