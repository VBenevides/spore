"""Fast offline checks for the fixture adapters that the Rust tests depend on."""

import json
import subprocess
import sys
from pathlib import Path

FIXTURES = Path(__file__).resolve().parent / "fixtures"
PYTHON = sys.executable


def run_lines(script, *arguments, lines, timeout=20):
    process = subprocess.run(
        [PYTHON, str(FIXTURES / script), *arguments],
        input="".join(f"{line}\n" for line in lines),
        capture_output=True,
        text=True,
        timeout=timeout,
        check=False,
    )
    return process


def test_browser_adapter_answers_a_scripted_session():
    process = run_lines(
        "browser_adapter.py",
        lines=[
            json.dumps({"command": "navigate", "url": "https://example.test/"}),
            json.dumps({"command": "read"}),
        ],
    )
    assert process.returncode == 0
    answers = [json.loads(line) for line in process.stdout.splitlines()]
    assert [answer["ok"] for answer in answers] == [True, True]
    assert answers[1]["result"]["text"] == "https://example.test/"


def test_browser_adapter_reports_an_unknown_command():
    process = run_lines(
        "browser_adapter.py",
        lines=[json.dumps({"command": "upload", "path": "secret"})],
    )
    answer = json.loads(process.stdout.splitlines()[0])
    assert answer["ok"] is False
    assert "unknown command" in answer["error"]


def test_browser_adapter_malformed_mode_breaks_the_stream():
    process = run_lines(
        "browser_adapter.py",
        "malformed",
        lines=[json.dumps({"command": "read"})],
    )
    assert process.stdout.strip() == "not json"


def test_dap_fixture_frames_one_response():
    request = json.dumps({"seq": 1, "type": "request", "command": "threads"}).encode()
    framed = b"Content-Length: %d\r\n\r\n%s" % (len(request), request)
    process = subprocess.run(
        [PYTHON, str(FIXTURES / "dap_adapter.py")],
        input=framed,
        capture_output=True,
        timeout=20,
        check=False,
    )
    assert process.returncode == 0
    assert process.stdout.startswith(b"Content-Length: ")


def test_mcp_fixture_completes_an_initialize_handshake():
    process = run_lines(
        "mcp_server.py",
        lines=[
            json.dumps(
                {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}
            )
        ],
    )
    assert process.returncode == 0
    answer = json.loads(process.stdout.splitlines()[0])
    assert answer["result"]["serverInfo"]["name"] == "fixture"
    assert answer["result"]["protocolVersion"] == "2025-03-26"
