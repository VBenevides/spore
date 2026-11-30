"""Unit checks for the browser adapter fixture, from its own component root."""

import io
import json
import sys

import browser_adapter


def run_adapter(commands, monkeypatch, mode=None):
    stdin = io.StringIO("".join(f"{json.dumps(c)}\n" for c in commands))
    stdout = io.StringIO()
    monkeypatch.setattr(sys, "stdin", stdin)
    monkeypatch.setattr(sys, "stdout", stdout)
    monkeypatch.setattr(sys, "argv", ["browser_adapter.py"] + ([mode] if mode else []))
    code = browser_adapter.main()
    return code, [json.loads(line) for line in stdout.getvalue().splitlines()]


def test_read_returns_the_current_page(monkeypatch):
    code, answers = run_adapter([{"command": "read"}], monkeypatch)
    assert code == 0
    assert answers[0]["result"]["title"] == "fixture"


def test_navigate_changes_the_page_text(monkeypatch):
    code, answers = run_adapter(
        [
            {"command": "navigate", "url": "https://example.test/page"},
            {"command": "read"},
        ],
        monkeypatch,
    )
    assert code == 0
    assert answers[1]["result"]["text"] == "https://example.test/page"


def test_screenshot_writes_the_named_path(monkeypatch, tmp_path):
    monkeypatch.chdir(tmp_path)
    code, answers = run_adapter(
        [{"command": "screenshot", "path": "shot.png"}], monkeypatch
    )
    assert code == 0
    assert answers[0]["ok"] is True
    assert (tmp_path / "shot.png").is_file()


def test_type_replaces_the_page_text(monkeypatch):
    code, answers = run_adapter(
        [
            {"command": "type", "selector": "#name", "text": "spore"},
            {"command": "read"},
        ],
        monkeypatch,
    )
    assert code == 0
    assert answers[1]["result"]["text"] == "spore"


def test_unknown_command_is_refused_in_the_stream(monkeypatch):
    code, answers = run_adapter([{"command": "download"}], monkeypatch)
    assert code == 0
    assert answers[0]["ok"] is False
