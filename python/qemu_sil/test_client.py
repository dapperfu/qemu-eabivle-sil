"""Component tests for the serve JSON-RPC Python binding."""

from __future__ import annotations

import json
import socket
import tempfile
import threading
import unittest
from pathlib import Path

from qemu_sil.client import ServeClient, ServeError


def _serve_once(path: Path, replies: dict[str, dict]) -> None:
    sock = socket.socket(socket.AF_UNIX)
    sock.bind(str(path))
    sock.listen(8)
    sock.settimeout(5.0)
    try:
        while replies:
            conn, _ = sock.accept()
            with conn:
                buf = b""
                while b"\n" not in buf:
                    chunk = conn.recv(65536)
                    if not chunk:
                        break
                    buf += chunk
                req = json.loads(buf.split(b"\n", 1)[0].decode("utf-8"))
                op = req.get("op", "")
                reply = replies.pop(op, {"ok": False, "error": f"unknown op {op}"})
                conn.sendall((json.dumps(reply) + "\n").encode("utf-8"))
    finally:
        sock.close()


# Purpose: STD105 checks that a Python get through serve returns the sampled value.
# Rationale: A fake Unix server stands in for serve so the test needs no QEMU.
# Assumptions: serve replies with one JSON line per connection.
# Reference: Req: SRS105, plans/20261224_225301_sil-tools-pytest-suite-gaps.md
class ServeClientTest(unittest.TestCase):
    """Verifies: SRS105"""

    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.path = Path(self.tmp.name) / "serve.sock"

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def _start(self, replies: dict[str, dict]) -> threading.Thread:
        thread = threading.Thread(target=_serve_once, args=(self.path, replies), daemon=True)
        thread.start()
        for _ in range(50):
            if self.path.exists():
                return thread
            threading.Event().wait(0.02)
        self.fail("fake serve did not bind")
        return thread

    def test_get_returns_serve_value(self) -> None:
        replies = {
            "get": {"ok": True, "t": 10, "id": "J1-2", "value": 1, "uv": 3300000},
        }
        self._start(replies)
        got = ServeClient(self.path).get("J1-2")
        self.assertEqual(got["value"], 1)
        self.assertEqual(got["id"], "J1-2")

    def test_drive_get_release_time_run_capture(self) -> None:
        replies = {
            "drive": {"ok": True},
            "get": {"ok": True, "t": 1, "id": "J1-2", "value": 0, "uv": None},
            "release": {"ok": True},
            "time": {"ok": True, "simulation_time_ns": 42},
            "run": {"ok": True, "simulation_time_ns": 100},
            "capture": {"ok": True, "events": [{"t": 1, "id": "J1-2", "value": 0}]},
        }
        self._start(replies)
        client = ServeClient(self.path)
        self.assertTrue(client.drive("J1-2", "high")["ok"])
        self.assertEqual(client.get("J1-2")["value"], 0)
        self.assertTrue(client.release("J1-2")["ok"])
        self.assertEqual(client.time(), 42)
        self.assertEqual(client.run("10ms")["simulation_time_ns"], 100)
        self.assertEqual(client.capture("1ms")[0]["id"], "J1-2")

    def test_error_reply_raises(self) -> None:
        replies = {"get": {"ok": False, "error": "missing pin"}}
        self._start(replies)
        with self.assertRaises(ServeError):
            ServeClient(self.path).get("J1-2")


if __name__ == "__main__":
    unittest.main()
