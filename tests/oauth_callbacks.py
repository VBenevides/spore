"""Offline callback checks. No token request or real account is used."""

import argparse
import http.client
import json
import socket
import tempfile
import unittest
from pathlib import Path
from urllib.parse import parse_qs, urlencode, urlsplit

import acceptance


class Callbacks(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.project = acceptance.Project(Path(temporary.name))
        self.rpc = acceptance.Rpc(self.project)
        self.addCleanup(self.rpc.close)

    def login(self):
        self.rpc.send("login", {"provider": "codex"})
        reply = self.rpc.receive()
        challenge = reply["result"]
        state = parse_qs(urlsplit(challenge["url"]).query)["state"][0]
        return reply["id"], challenge, state

    def browser(self, state):
        connection = http.client.HTTPConnection("127.0.0.1", 1455, timeout=5)
        try:
            connection.request(
                "GET",
                "/auth/callback?"
                + urlencode({"error": "access_denied", "state": state}),
            )
            response = connection.getresponse()
            return response.status, response.read().decode()
        finally:
            connection.close()

    def test_callback_validates_state_notifies_once_and_returns_no_credentials(self):
        attempt, challenge, state = self.login()
        self.assertTrue(challenge["automatic"], "Port 1455 must be free for this gate")
        self.rpc.send("prompt", {"text": "must not start during login"})
        self.assertIn("error", self.rpc.receive())
        status, body = self.browser("wrong-state")
        self.assertEqual(status, 400)
        self.assertNotIn(state, body)
        status, body = self.browser(state)
        self.assertEqual(status, 400)  # Denial intentionally avoids any token request.
        self.assertIn("Login did not complete", body)
        for expected in ["completing", "failed"]:
            event = self.rpc.receive()
            self.assertEqual(event["method"], "login")
            self.assertEqual(event["params"]["login_id"], attempt)
            self.assertEqual(event["params"]["status"], expected)
            self.assertNotIn(state, json.dumps(event))
        self.assertFalse((self.project.root / "state/auth/auth.json").exists())
        self.rpc.send("state")
        self.assertIn("session", self.rpc.receive()["result"])

    def test_busy_port_keeps_manual_completion_available(self):
        with socket.socket() as listener:
            listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            listener.bind(("127.0.0.1", 1455))
            listener.listen()
            _, challenge, _ = self.login()
            self.assertFalse(challenge["automatic"])
            self.assertIn("Manual paste", challenge["notice"])
            self.rpc.send("login_complete", {"input": "fixture-code#wrong-state"})
            self.assertIn("error", self.rpc.receive())

    def test_restarting_and_cancelling_login_release_the_callback_port(self):
        for _ in range(2):
            _, challenge, _ = self.login()
            self.assertTrue(
                challenge["automatic"], "Port 1455 must be free for this gate"
            )
        self.rpc.send("login_cancel")
        self.rpc.receive()
        with socket.socket() as listener:
            listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            listener.bind(("127.0.0.1", 1455))


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--backend", choices=["none", "bubblewrap"], default="none")
    options, remaining = parser.parse_known_args()
    acceptance.BACKEND = options.backend
    unittest.main(argv=[__file__, *remaining], verbosity=2)
