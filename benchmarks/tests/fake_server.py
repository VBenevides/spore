"""Scripted stand-in for spore-server used by test_run.py.

Usage: fake_server.py SCENARIO. It answers initialize, waits for the prompt,
then emits the frames of the chosen scenario.
"""

import json
import sys
import time

SCENARIOS = {
    "completed": [
        ("usage", {"input_tokens": 3, "output_tokens": 2}),
        ("turn_finished", {"status": "completed", "text": "done"}),
    ],
    "approval": [("tool_approval_requested", {"tool": "write"})],
    "failed": [
        ("turn_finished", {"status": "failed", "text": "provider quota is exhausted"})
    ],
    "cancelled": [("turn_finished", {"status": "cancelled", "text": ""})],
    "question": [("question_state", {"question": "which file?"})],
    "silent": [("page_state", {})],
    "exit": [("page_state", {})],
    "noisy": [
        ("page_state", {}),
        ("turn_finished", {"status": "completed", "text": "ok"}),
    ],
    "secret": [
        ("tool_call", {"arguments": "SECRET-ARGUMENT", "text": "SECRET-TEXT"}),
        ("turn_finished", {"status": "completed", "text": "done"}),
    ],
}


def send(frame):
    sys.stdout.write(json.dumps(frame) + "\n")
    sys.stdout.flush()


def event(kind, data):
    send({"jsonrpc": "2.0", "method": "event", "params": {"event": kind, "data": data}})


def main():
    scenario = sys.argv[1]
    for line in sys.stdin:
        request = json.loads(line)
        if request.get("method") == "initialize":
            send({"jsonrpc": "2.0", "id": "1", "result": {}})
        elif request.get("method") == "prompt":
            send({"jsonrpc": "2.0", "id": "2", "result": {}})
            break
    if scenario == "noisy":
        sys.stdout.write("not json\n")
        sys.stdout.write('{"jsonrpc": "2.0", "method": "event"}\n')
        sys.stdout.flush()
    for kind, data in SCENARIOS[scenario]:
        event(kind, data)
    if scenario == "exit":
        sys.stderr.write("bwrap: setting up uid map: Permission denied\n")
        sys.stderr.flush()
        sys.exit(3)
    if scenario == "silent":
        time.sleep(30)


main()
