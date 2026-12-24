"""Bounded LSP fixture for advanced code-intelligence actions.

It only speaks the protocol and writes a request log inside its working
directory. It never launches tools, applies edits, or uses the network.
"""

import json
import subprocess
import sys
import threading
import time
from pathlib import Path
from urllib.parse import unquote, urlparse

mode = sys.argv[1] if len(sys.argv) > 1 else "normal"
document = None
log = Path("lsp-requests.log")


def send(value):
    payload = json.dumps(value).encode()
    sys.stdout.buffer.write(
        f"Content-Length: {len(payload)}\r\n\r\n".encode() + payload
    )
    sys.stdout.buffer.flush()


def log_stderr(total):
    """Write `total` bytes of log lines to stderr and count them in a file."""
    line = b"x" * 99 + b"\n"
    written = 0
    while written < total:
        chunk = line * min(512, (total - written) // len(line) + 1)
        chunk = chunk[: total - written]
        sys.stderr.buffer.write(chunk)
        sys.stderr.buffer.flush()
        written += len(chunk)
    Path("stderr-written.log").write_text(str(written))


def log_stderr_forever():
    line = b"y" * 99 + b"\n"
    try:
        while True:
            sys.stderr.buffer.write(line * 512)
            sys.stderr.buffer.flush()
    except (BrokenPipeError, OSError):
        Path("stderr-broken.log").write_text("broken")


def record(method):
    if method and method.startswith(("textDocument/", "workspace/")):
        with log.open("a", encoding="utf-8") as output:
            output.write(method + "\n")


def position(line=0, character=0):
    return {"line": line, "character": character}


def text_range(line=0):
    return {"start": position(line), "end": position(line, 1)}


def location(uri, line=0):
    return {"uri": uri, "range": text_range(line)}


def edit(new_text, line=0):
    return {"range": text_range(line), "newText": new_text}


def directory_uri():
    path = Path(unquote(urlparse(document["uri"]).path))
    return document["uri"].rsplit("/", 1)[0], path.parent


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
        if mode == "init_timeout":
            time.sleep(30)
        if mode.startswith("chatty:"):
            log_stderr(int(mode.split(":")[1]))
        if mode == "bad_utf8":
            sys.stderr.buffer.write(b"bad \xff\xfe bytes\n")
            sys.stderr.buffer.flush()
        if mode == "crash_logged":
            sys.stderr.write("fixture final words\n")
            sys.stderr.flush()
            sys.exit(2)
        if mode == "chatty_forever":
            threading.Thread(target=log_stderr_forever, daemon=True).start()
        if mode == "stderr_holder":
            subprocess.Popen(
                [sys.executable, "-c", "import time; time.sleep(5)"],
                stdin=subprocess.DEVNULL,
                stdout=subprocess.DEVNULL,
                start_new_session=True,
            )
        send(
            {
                "jsonrpc": "2.0",
                "id": message["id"],
                "result": {
                    "capabilities": {
                        "positionEncoding": "utf-16",
                        "diagnosticProvider": {},
                    }
                },
            }
        )
    elif method == "textDocument/didOpen":
        document = message["params"]["textDocument"]
    elif method == "textDocument/didChange":
        assert document is not None
        document["text"] = message["params"]["contentChanges"][-1]["text"]
        document["version"] = message["params"]["textDocument"]["version"]
    elif method == "textDocument/didClose":
        document = None
    elif method == "workspace/symbol":
        record(method)
        assert document is not None
        base, _ = directory_uri()
        query = message["params"]["query"]
        count = 300 if query == "many" else 2
        send(
            {
                "jsonrpc": "2.0",
                "id": message["id"],
                "result": [
                    {
                        "name": f"symbol{index}",
                        "kind": 12,
                        "location": location(f"{base}/source.rs"),
                    }
                    for index in range(count)
                ],
            }
        )
    elif method and method.startswith("textDocument/"):
        record(method)
        assert document is not None
        base, root = directory_uri()
        source_uri = document["uri"]
        params = message["params"]
        if method in {
            "textDocument/definition",
            "textDocument/references",
            "textDocument/implementation",
        }:
            result = [location(source_uri)]
        elif method == "textDocument/typeDefinition":
            result = [
                {
                    "targetUri": source_uri,
                    "targetRange": text_range(),
                    "targetSelectionRange": text_range(),
                }
            ]
        elif method == "textDocument/hover":
            if mode == "chatty_forever":
                time.sleep(30)
            result = {
                "contents": {"kind": "plaintext", "value": document["text"]},
                "range": text_range(),
            }
        elif method == "textDocument/signatureHelp":
            result = {
                "signatures": [
                    {
                        "label": "main(\x1b[31mx\x1b[0m: i32)",
                        "documentation": {
                            "kind": "markdown",
                            "value": "docs\x07 with control",
                        },
                        "parameters": [{"label": "x: i32"}],
                    }
                ],
                "activeSignature": 0,
                "activeParameter": 0,
            }
        elif method == "textDocument/documentSymbol":
            count = 201 if "MANY_SYMBOLS" in document["text"] else 1
            result = [
                {
                    "name": f"symbol{index}",
                    "kind": 12,
                    "range": text_range(),
                    "selectionRange": text_range(),
                    "children": (
                        [
                            {
                                "name": "nested",
                                "kind": 12,
                                "range": text_range(),
                                "selectionRange": text_range(),
                            }
                        ]
                        if index == 0
                        else []
                    ),
                }
                for index in range(count)
            ]
        elif method == "textDocument/formatting":
            count = 301 if "MANY_FORMAT" in document["text"] else 2
            result = [edit("formatted\n", index) for index in range(count)]
        elif method == "textDocument/rename":
            if mode == "request_timeout":
                time.sleep(30)
            new_name = params["newName"]
            send(
                {
                    "jsonrpc": "2.0",
                    "id": "fixture-apply",
                    "method": "workspace/applyEdit",
                    "params": {
                        "label": "fixture must not apply",
                        "edit": {
                            "changes": {source_uri: [edit("SERVER_WROTE")]}
                        },
                    },
                }
            )
            if new_name == "empty":
                result = None
            elif new_name == "doc_changes":
                result = {
                    "documentChanges": [
                        {
                            "textDocument": {"uri": source_uri, "version": 1},
                            "edits": [edit(new_name)],
                        },
                        {
                            "textDocument": {"uri": f"{base}/nested.rs", "version": 1},
                            "edits": [edit(new_name)],
                        },
                    ]
                }
            elif new_name == "traversal":
                result = {
                    "changes": {
                        f"{base}/../outside.rs": [edit(new_name)],
                    }
                }
            elif new_name == "absolute":
                result = {"changes": {"file:///outside/source.rs": [edit(new_name)]}}
            elif new_name == "symlink":
                result = {"changes": {f"{base}/link.rs": [edit(new_name)]}}
            elif new_name == "many_files":
                result = {
                    "changes": {
                        f"{base}/file{index}.rs": [edit(new_name)]
                        for index in range(65)
                    }
                }
            elif new_name == "many_edits":
                result = {
                    "changes": {
                        source_uri: [edit(new_name) for _ in range(300)],
                    }
                }
            elif new_name == "both":
                result = {
                    "changes": {source_uri: [edit(new_name)]},
                    "documentChanges": [
                        {
                            "textDocument": {"uri": source_uri},
                            "edits": [edit(new_name)],
                        }
                    ],
                }
            elif new_name == "bad_shape":
                result = {"changes": {source_uri: "not an array"}}
            elif new_name == "resource":
                result = {
                    "documentChanges": [
                        {
                            "kind": "create",
                            "uri": f"{base}/new.rs",
                        }
                    ]
                }
            else:
                result = {
                    "changes": {
                        source_uri: [edit(new_name)],
                        f"{base}/nested.rs": [edit(new_name)],
                    }
                }
            send({"jsonrpc": "2.0", "id": message["id"], "result": result})
        elif method == "textDocument/diagnostic":
            result = {"kind": "full", "items": []}
        else:
            result = None
        if method != "textDocument/rename":
            send({"jsonrpc": "2.0", "id": message["id"], "result": result})
    elif method == "shutdown":
        send({"jsonrpc": "2.0", "id": message["id"], "result": None})
        if mode == "chatty_shutdown":
            log_stderr(1_048_576)
    elif method == "exit":
        sys.exit(0)
