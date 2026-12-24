"""Local LSP fixture. It never launches tools or makes network requests."""

import json
import sys
import time
from pathlib import Path
from typing import Any
from urllib.parse import unquote, urlparse

mode = sys.argv[1] if len(sys.argv) > 1 else "normal"
document = None


def send(value):
    payload = json.dumps(value).encode()
    sys.stdout.buffer.write(
        f"Content-Length: {len(payload)}\r\n\r\n".encode() + payload
    )
    sys.stdout.buffer.flush()


while True:
    length = None
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            sys.exit(0)
        if line == b"\r\n":
            break
        key, value = line.decode().split(":", 1)
        if key.lower() == "content-length":
            length = int(value)
    assert length is not None
    message = json.loads(sys.stdin.buffer.read(length))
    method = message.get("method")
    if method == "initialize":
        if mode in {"starts", "crash_once"}:
            with Path("lsp-starts.log").open("a", encoding="utf-8") as log:
                log.write("start\n")
        if mode == "pid":
            with Path("lsp-pid.log").open("a", encoding="utf-8") as log:
                log.write(f"{__import__('os').getpid()}\n")
        if mode == "timeout":
            time.sleep(30)
        if mode == "crash":
            sys.stderr.write("fixture startup failed\n")
            sys.exit(2)
        if mode == "malformed":
            sys.stdout.buffer.write(b"Content-Length: nope\r\n\r\n")
            sys.stdout.buffer.flush()
            continue
        if mode == "oversized":
            sys.stdout.buffer.write(b"Content-Length: 2000000\r\n\r\n")
            sys.stdout.buffer.flush()
            continue
        capabilities: dict[str, Any] = {"positionEncoding": "utf-16"}
        if mode != "push":
            capabilities["diagnosticProvider"] = {}
        send(
            {
                "jsonrpc": "2.0",
                "id": message["id"],
                "result": {"capabilities": capabilities},
            }
        )
    elif method == "textDocument/didOpen":
        document = message["params"]["textDocument"]
        if mode == "push":
            send(
                {
                    "jsonrpc": "2.0",
                    "method": "textDocument/publishDiagnostics",
                    "params": {
                        "uri": document["uri"],
                        "version": document.get("version", 1),
                        "diagnostics": [],
                    },
                }
            )
    elif method == "textDocument/didChange":
        assert document is not None
        changes = message["params"]["contentChanges"]
        document["text"] = changes[-1]["text"]
        document["version"] = message["params"]["textDocument"]["version"]
        if mode == "push":
            send(
                {
                    "jsonrpc": "2.0",
                    "method": "textDocument/publishDiagnostics",
                    "params": {
                        "uri": document["uri"],
                        "version": document["version"],
                        "diagnostics": [],
                    },
                }
            )
    elif method == "textDocument/didClose":
        document = None
    elif method and method.startswith("textDocument/"):
        assert document is not None
        if mode == "crash_once" and not Path("crash-once.marker").exists():
            Path("crash-once.marker").write_text("crashed")
            sys.stderr.write("fixture crash once\n")
            sys.stderr.flush()
            sys.exit(2)
        if mode == "fail_after" and "NEW" in document["text"]:
            sys.stderr.write("fixture diagnostic failure\n")
            sys.exit(2)
        if mode == "baseline_fail" and "BASELINE_FAIL" in document["text"]:
            sys.exit(2)
        if mode == "stale":
            Path(unquote(urlparse(document["uri"]).path)).write_text(
                "// external change\n"
            )
        location = {
            "uri": document["uri"],
            "range": {
                "start": {"line": 0, "character": 0},
                "end": {"line": 0, "character": 1},
            },
        }
        result: Any
        if method == "textDocument/diagnostic":
            result = {
                "kind": "full",
                "items": [
                    {
                        "message": marker,
                        "severity": 1,
                        "range": {
                            "start": {"line": 0, "character": 0},
                            "end": {"line": 0, "character": 1},
                        },
                    }
                    for marker in ["EXISTING", "NEW"]
                    if marker in document["text"]
                ],
            }
        elif method in {"textDocument/definition", "textDocument/references"}:
            result = [location]
        elif method == "textDocument/hover":
            result = {
                "contents": {"kind": "plaintext", "value": document["text"]},
                "range": location["range"],
            }
        elif method == "textDocument/documentSymbol":
            result = [
                {
                    "name": "symbol",
                    "kind": 12,
                    "range": location["range"],
                    "selectionRange": location["range"],
                }
            ]
        else:
            result = {
                "method": method,
                "text": document["text"],
                "uri": document["uri"],
            }
        send({"jsonrpc": "2.0", "id": message["id"], "result": result})
    elif method == "shutdown":
        send({"jsonrpc": "2.0", "id": message["id"], "result": None})
    elif method == "exit":
        sys.exit(0)
