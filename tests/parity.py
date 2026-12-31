"""Record what a server does and compare another server with the record.

SPORE_TEST_SERVER selects the server. Use --record to write the fixtures from
the Rust server. Each run uses a temporary HOME and state directory.
"""

import json
import os
import re
import sys
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import ClassVar
from unittest import mock

import acceptance

FIXTURES = Path(__file__).resolve().parent / "fixtures" / "parity"
RECORD = False
# Values that differ between runs of one implementation.
VOLATILE_KEY = re.compile(
    r"(_ms|_at|_unix|timestamp|_time|_local|_bytes_rss)$|^(at|time|modified)$"
)
VOLATILE_TEXT = [
    # Temporary directory names of the shell output reducer and capture.
    (
        re.compile(r"(spore-(?:reduced|output)-|/shell/)[A-Za-z0-9]{6,8}\b"),
        r"\1<random>",
    ),
    (re.compile(r"\b[0-9a-f]{64}\b"), "<sha256>"),
    (
        re.compile(r"\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b"),
        "<uuid>",
    ),
    (
        re.compile(
            r"\d{4}-\d\d-\d\d(?:[T ]\d\d:\d\d(?::\d\d(?:\.\d+)?)?(?:Z|[+-]\d\d:?\d\d)?)?"
        ),
        "<date>",
    ),
    (re.compile(r"\b\d+(?:\.\d+)? ?(?:ms|seconds?)\b"), "<duration>"),
    (re.compile(r"\b\w{3}, \d\d \w{3} \d{4} \d\d:\d\d:\d\d GMT\b"), "<http-date>"),
]
TIMED_PHASES = {
    "Server configuration",
    "Initial state preparation",
    "State and guard preparation",
    "Model route selection",
    "Session open",
    "Execution environment",
    "Provider setup",
    "History load",
    "Tools and modules",
    "Workspace context",
    "Initial server snapshot",
}
STREAM = "".join(
    f"data: {json.dumps(event)}\n\n"
    for event in (
        {"type": "response.output_text.delta", "output_index": 0, "delta": "Hel"},
        {"type": "response.output_text.delta", "output_index": 0, "delta": "lo."},
        {
            "type": "response.completed",
            "response": {
                "status": "completed",
                "output": [
                    {
                        "type": "message",
                        "role": "assistant",
                        "content": [{"type": "output_text", "text": "Hello."}],
                    }
                ],
                "usage": {"input_tokens": 5, "output_tokens": 2},
            },
        },
    )
)


def normalize(value, replacements):
    # Startup timing rows are [phase, milliseconds].
    if (
        isinstance(value, list)
        and len(value) == 2
        and isinstance(value[0], str)
        and value[0] in TIMED_PHASES
        and isinstance(value[1], int)
    ):
        return [value[0], "<volatile>"]
    if isinstance(value, dict):
        return {
            key: "<volatile>"
            if VOLATILE_KEY.search(key) and isinstance(item, (int, float, str))
            else normalize(item, replacements)
            for key, item in value.items()
        }
    if isinstance(value, list):
        return [normalize(item, replacements) for item in value]
    if isinstance(value, str):
        for old, new in replacements:
            value = value.replace(old, new)
        for pattern, new in VOLATILE_TEXT:
            value = pattern.sub(new, value)
    return value


class Provider(BaseHTTPRequestHandler):
    requests: ClassVar[list] = []

    def do_POST(self):
        body = self.rfile.read(int(self.headers["Content-Length"]))
        self.requests.append({"path": self.path, "body": json.loads(body)})
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(STREAM)))
        self.end_headers()
        self.wfile.write(STREAM.encode())

    def log_message(self, *arguments):
        pass


class Parity(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory(prefix="spore-parity-")
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name).resolve()
        self.home = self.root / "home"
        self.home.mkdir()
        environment = {
            key: value
            for key, value in os.environ.items()
            if not key.startswith(("XDG_", "SPORE_"))
        }
        environment["HOME"] = str(self.home)
        patch = mock.patch.dict(os.environ, environment, clear=True)
        patch.start()
        self.addCleanup(patch.stop)
        self.project = acceptance.Project(self.root)

    def session(self, prompt, endpoint=None):
        rpc = acceptance.Rpc(self.project, endpoint=endpoint)
        try:
            initial = rpc.initial
            events = rpc.turn(prompt)
            rpc.send("state")
            state = rpc.result()
        finally:
            rpc.close()
        identity, journal = self.project.records()
        replacements = [(str(self.root), "<root>"), (identity, "<session>")]
        if endpoint:
            replacements.append((endpoint, "<endpoint>/"))
        replacements.append((self.root.name, "<root-name>"))
        return normalize(
            {
                "initialize": initial,
                "events": events,
                "state": state,
                "journal": journal,
            },
            replacements,
        ), replacements

    def check(self, name, value):
        path = FIXTURES / f"{name}.json"
        if RECORD:
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(json.dumps(value, indent=1, sort_keys=True) + "\n")
        self.assertEqual(value, json.loads(path.read_text()), name)

    def assert_home_untouched(self):
        self.assertEqual([str(p) for p in self.home.rglob("*")], [])

    def test_scripted_tool_turn(self):
        captured, _ = self.session("Fix the calculator and run its tests.")
        for name, value in captured.items():
            with self.subTest(name):
                self.check(f"tools-{name}", value)
        self.assert_home_untouched()

    def test_provider_stream(self):
        Provider.requests = []
        server = ThreadingHTTPServer(("127.0.0.1", 0), Provider)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        endpoint = f"http://127.0.0.1:{server.server_port}/"
        captured, replacements = self.session("Say hello.", endpoint)
        self.assertEqual(captured["events"][-1]["data"]["text"], "Hello.")
        self.check("provider-events", captured["events"])
        self.check("provider-requests", normalize(Provider.requests, replacements))
        self.assert_home_untouched()


if __name__ == "__main__":
    if "--record" in sys.argv:
        sys.argv.remove("--record")
        RECORD = True
    unittest.main(verbosity=2)
