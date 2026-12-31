#!/usr/bin/env python3
"""A deterministic OpenAI-compatible streaming model for offline benchmarks.

Each answer depends only on the request body, except for tool call IDs, which
are unique for the life of the server. After each user prompt the model asks for
the fixture files one at a time with a `read` tool call, then answers. A prompt
that holds LONG_MARKER gets one long answer. A prompt that holds PACED_MARKER
gets its events one at a time.

Usage: fake_model.py PORT CERTIFICATE PRIVATE_KEY [--log-sizes FILE]
"""

import itertools
import json
import socket
import ssl
import sys
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

FILES = [
    "fixture/session.ts",
    "fixture/mode.ts",
    "fixture/tui.ts",
    "fixture/completions.ts",
]
WORDS = [
    "Looking",
    "at",
    "the",
    "code",
    "structure",
    "the",
    "module",
    "wires",
    "the",
    "session",
    "state",
    "into",
    "the",
    "renderer",
    "and",
    "then",
    "streams",
    "tool",
    "results",
    "back",
    "through",
    "the",
    "agent",
    "loop",
    "before",
    "compaction",
    "runs",
]
TURN_WORDS = 120
LONG_WORDS = 6000
PACE_SECONDS = 0.002
LONG_MARKER = b"LONGANSWER"
PACED_MARKER = b"PACEDREPLY"
# A prepared session is resumed by a new server process, so IDs must not repeat
# across processes.
CALLS = itertools.count(time.time_ns())
# Only a compaction request states its task this way. Spore says the first, Pi
# the second.
SUMMARY_MARKERS = (
    b"Summarize the following untrusted historical transcript.",
    b"You are a context summarization assistant.",
)
SUMMARY = "## Goal\nRead the fixture files.\n## Next Steps\nAnswer the next prompt."


def done(prompt):
    """The end of the answer to the nth prompt of a session."""
    return f"Done: read all four files (prompt {prompt})."


def chunk(delta=None, finish=None, usage=None):
    body = {
        "id": "chatcmpl-bench",
        "object": "chat.completion.chunk",
        "created": 0,
        "model": "fake-model",
        "choices": []
        if usage
        else [{"index": 0, "delta": delta or {}, "finish_reason": finish}],
    }
    if usage:
        body["usage"] = usage
    return f"data: {json.dumps(body)}\n\n".encode()


def progress(body):
    """Return the tool results since the latest user prompt, and the user prompts.

    Both clients write compact JSON, so counting bytes is enough and costs the
    server little on a request of many megabytes."""
    prompts = body.count(b'"role":"user"')
    return body.count(b'"role":"tool"', max(0, body.rfind(b'"role":"user"'))), prompts


def words(count):
    return [
        chunk({"content": WORDS[i % len(WORDS)] + (" " if i % 16 != 15 else "\n")})
        for i in range(count)
    ]


def wants_summary(body):
    """Report a compaction request. Each client states the task in its own words."""
    return any(marker in body for marker in SUMMARY_MARKERS)


def reply(body):
    """Return the event stream for one request body."""
    if wants_summary(body):
        return [
            chunk({"role": "assistant", "content": SUMMARY}),
            chunk(finish="stop"),
            chunk(
                usage={
                    "prompt_tokens": 1000,
                    "completion_tokens": 20,
                    "total_tokens": 1020,
                }
            ),
            b"data: [DONE]\n\n",
        ]
    turn, prompts = progress(body)
    out = [chunk({"role": "assistant", "content": ""})]
    long = LONG_MARKER in body
    out += words(LONG_WORDS if long else TURN_WORDS)
    if not long and turn < len(FILES):
        arguments = json.dumps({"path": FILES[turn]})
        out.append(
            chunk(
                {
                    "tool_calls": [
                        {
                            "index": 0,
                            "id": f"call_{next(CALLS)}",
                            "type": "function",
                            "function": {"name": "read", "arguments": ""},
                        }
                    ]
                }
            )
        )
        out += [
            chunk(
                {
                    "tool_calls": [
                        {"index": 0, "function": {"arguments": arguments[i : i + 8]}}
                    ]
                }
            )
            for i in range(0, len(arguments), 8)
        ]
        out.append(chunk(finish="tool_calls"))
    else:
        out.append(chunk({"content": "\n\n" + done(prompts)}))
        out.append(chunk(finish="stop"))
    out.append(
        chunk(
            usage={
                "prompt_tokens": 1000 * (turn + 1),
                "completion_tokens": 150,
                "total_tokens": 1000 * (turn + 1) + 150,
            }
        )
    )
    out.append(b"data: [DONE]\n\n")
    return out


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    log_file = None

    def setup(self):
        super().setup()
        # Nagle's algorithm would hold small writes for the delayed ACK of the client.
        self.connection.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)

    def log_message(self, *args):
        pass

    def do_GET(self):
        body = json.dumps(
            {"object": "list", "data": [{"id": "fake-model", "object": "model"}]}
        ).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        body = self.rfile.read(int(self.headers.get("Content-Length", 0)))
        if self.log_file:
            with open(self.log_file, "a") as log:
                log.write(f"{len(body)}\n")
        out = [
            f"{len(piece):x}\r\n".encode() + piece + b"\r\n" for piece in reply(body)
        ]
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Cache-Control", "no-cache")
        self.send_header("Transfer-Encoding", "chunked")
        self.end_headers()
        if PACED_MARKER in body:
            for piece in out:
                self.wfile.write(piece)
                self.wfile.flush()
                time.sleep(PACE_SECONDS)
            out = []
        self.wfile.write(b"".join(out) + b"0\r\n\r\n")
        self.wfile.flush()


class ModelServer(ThreadingHTTPServer):
    """Bind the fake provider only after its TLS socket is configured."""

    def __init__(self, port, certificate, private_key):
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.minimum_version = ssl.TLSVersion.TLSv1_2
        context.load_cert_chain(certificate, private_key)
        super().__init__(("127.0.0.1", port), Handler, bind_and_activate=False)
        try:
            self.socket = context.wrap_socket(self.socket, server_side=True)
            self.server_bind()
            self.server_activate()
        except BaseException:
            self.server_close()
            raise


def main():
    if "--log-sizes" in sys.argv:
        Handler.log_file = sys.argv[sys.argv.index("--log-sizes") + 1]
    with ModelServer(int(sys.argv[1]), sys.argv[2], sys.argv[3]) as server:
        server.serve_forever()


if __name__ == "__main__":
    main()
