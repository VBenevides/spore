"""Fixture browser adapter for tests. It never opens a real browser.

Modes:
  default  answer every command with a result
  malformed  answer one command with a broken line
  silent  answer only the first command, then wait
  exit  exit before answering every command
"""

import json
import sys


def _stop_signal(mode: str, answered: int) -> str | None:
    if mode == "malformed" and answered == 0:
        return "malformed"
    if mode == "silent" and answered == 1:
        return "silent"
    if mode == "exit" and answered >= 1:
        return "exit"
    return None


def _reply(name: str, command: dict, page: dict) -> dict | None:
    if name == "navigate":
        page["text"] = command.get("url", "")
        return {"ok": True, "result": {"title": "fixture", "status": 200}}
    if name == "read":
        return {"ok": True, "result": page}
    if name == "screenshot":
        path = command.get("path", "shot.png")
        with open(path, "w", encoding="utf-8") as image:
            image.write("png")
        return {"ok": True, "result": {"path": path}}
    if name == "type":
        page["text"] = command.get("text", "")
        return {"ok": True, "result": {}}
    if name == "evaluate":
        return {"ok": True, "result": {"value": command.get("text", "")}}
    if name in ("click", "wait", "close"):
        return {"ok": True, "result": {}}
    return None


def main() -> int:
    mode = sys.argv[1] if len(sys.argv) > 1 else "default"
    page = {"title": "fixture", "text": "hello"}
    answered = 0
    for line in sys.stdin:
        command = json.loads(line)
        signal = _stop_signal(mode, answered)
        if signal == "malformed":
            print("not json", flush=True)
            return 0
        if signal == "silent":
            continue
        if signal == "exit":
            return 2
        reply = _reply(command.get("command"), command, page)
        if reply is None:
            reply = {"ok": False, "error": "unknown command"}
        print(json.dumps(reply), flush=True)
        answered += 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
