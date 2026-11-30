#!/usr/bin/env python3
"""Minimal bounded Debug Adapter Protocol fixture. It never touches the filesystem."""

import json
import sys


def read_frame(stream):
    length = None
    while True:
        line = stream.readline()
        if not line:
            return None
        line = line.decode("ascii", "replace").strip()
        if not line:
            break
        if line.lower().startswith("content-length:"):
            length = int(line.split(":", 1)[1].strip())
    if length is None or length <= 0 or length > 1024 * 1024:
        return None
    body = stream.read(length)
    if body is None or len(body) != length:
        return None
    return json.loads(body)


def write_frame(stream, message):
    body = json.dumps(message).encode("utf-8")
    stream.write(b"Content-Length: %d\r\n\r\n" % len(body))
    stream.write(body)
    stream.flush()


def main():
    mode = sys.argv[1] if len(sys.argv) > 1 else "normal"
    stream_in = sys.stdin.buffer
    stream_out = sys.stdout.buffer
    while True:
        message = read_frame(stream_in)
        if message is None:
            return 0
        if mode == "malformed":
            stream_out.write(b"not a frame")
            stream_out.flush()
            continue
        if mode == "garbage":
            write_frame(stream_out, {"type": "unknown"})
            continue
        command = message.get("command", "")
        write_frame(
            stream_out,
            {"type": "event", "event": "initialized", "seq": 1, "body": {}},
        )
        if command == "evaluate":
            write_frame(
                stream_out,
                {
                    "type": "response",
                    "request_seq": message.get("seq"),
                    "success": True,
                    "command": command,
                    "body": {"result": "1", "variablesReference": 0},
                },
            )
        elif command == "stackTrace":
            write_frame(
                stream_out,
                {
                    "type": "response",
                    "request_seq": message.get("seq"),
                    "success": True,
                    "command": command,
                    "body": {"stackFrames": [{"id": 1, "name": "main", "line": 3}]},
                },
            )
        elif command == "threads":
            write_frame(
                stream_out,
                {
                    "type": "response",
                    "request_seq": message.get("seq"),
                    "success": True,
                    "command": command,
                    "body": {"threads": [{"id": 1, "name": "main"}]},
                },
            )
        elif command == "error":
            write_frame(
                stream_out,
                {
                    "type": "response",
                    "request_seq": message.get("seq"),
                    "success": False,
                    "command": command,
                    "message": "fixture failure",
                },
            )
        else:
            write_frame(
                stream_out,
                {
                    "type": "response",
                    "request_seq": message.get("seq"),
                    "success": True,
                    "command": command,
                    "body": {},
                },
            )


if __name__ == "__main__":
    sys.exit(main())
