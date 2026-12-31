"""Component tests for the Python clients of serve and of e200-sim."""

from __future__ import annotations

import json
import socket
import tempfile
import threading
import unittest
from pathlib import Path

from qemu_sil.client import ServeClient, ServeError, SimClient, configuration_hash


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
# Rationale: A fake Unix server stands in for serve so the test needs no
#   simulator.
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


DESCRIBE = {
    "config": {"devices": [{"name": "dut", "board": "B"}], "limits": {"queued_events": "9"}},
    "endpoints": [
        {"name": "dut.PA3", "pad": "PA3", "drivable": True, "detail": "Drivable"},
        {"name": "dut.J1-2", "pad": "PA3", "drivable": True, "detail": "Drivable"},
        {"name": "dut.LED_RED", "pad": "PC11", "drivable": True, "detail": "Drivable"},
    ],
}


class _FakeSim(threading.Thread):
    """Answers one session of protocol version 1 and records the requests."""

    def __init__(self, path: Path, stop_at: int | None = None) -> None:
        super().__init__(daemon=True)
        self.requests: list[dict] = []
        self.stop_at = stop_at
        self.sock = socket.socket(socket.AF_UNIX)
        self.sock.bind(str(path))
        self.sock.listen(1)

    def run(self) -> None:
        conn, _ = self.sock.accept()
        with conn, conn.makefile("rwb") as file:
            for line in file:
                req = json.loads(line)
                self.requests.append(req)
                body = {"v": 1, "id": req["id"], "ok": True}
                try:
                    body["result"] = self.answer(req["op"], req["params"])
                except KeyError as err:
                    body["ok"] = False
                    body["error"] = {"code": "unknown_name", "message": str(err)}
                file.write(json.dumps(body).encode() + b"\n")
                file.flush()
        self.sock.close()

    def answer(self, op: str, params: dict) -> dict:
        """The result of one request."""
        if op == "OBSERVE":
            return {"observations": [{"endpoint": params["endpoints"][0], "state": "low",
                                      "contention": False, "led": "on"}]}
        if op == "RUN_UNTIL":
            end = int(params["until"])
            if self.stop_at is not None and end > self.stop_at:
                return {"time": str(self.stop_at), "stop": {"reason": "unmodeled"}}
            return {"time": str(end), "stop": {"reason": "time"}}
        if op == "EDGE_BATCH":
            if len([r for r in self.requests if r["op"] == op]) == 1:
                return {"edges": [], "next": "4", "lost": "0", "more": False}
            return {"edges": [{"seq": "4", "time": "2000", "endpoint": "dut.PA3",
                               "state": "high", "contention": False}],
                    "next": "5", "lost": "0", "more": False}
        return {"HELLO": {"version": 1}, "DESCRIBE": DESCRIBE, "READY": {"time": "0"},
                "DRIVE": {}, "RELEASE": {}, "CAPTURE": {}}[op]


# Purpose: The direct client has the calls of ServeClient and keeps the
#   units of the protocol.
# Reference: Req: SRS105, plans/20261231_135615_e200-rs-backend.md, T09
class SimClientTest(unittest.TestCase):
    """Verifies: SRS105, SRS131, SRS133"""

    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.path = Path(self.tmp.name) / "sim.sock"

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def _open(self, stop_at: int | None = None) -> tuple[_FakeSim, SimClient]:
        sim = _FakeSim(self.path, stop_at)
        sim.start()
        client = SimClient(self.path)
        self.addCleanup(client.close)
        client.hello()
        client.describe()
        return sim, client

    def test_names_resolve_to_endpoints(self) -> None:
        _, client = self._open()
        self.assertEqual(client.resolve("net:PA3"), "dut.PA3")
        self.assertEqual(client.resolve("J1-02"), "dut.J1-2")
        self.assertEqual(client.get("led:LED_RED")["value"], "on")
        self.assertEqual(client.get("net:LED_RED")["value"], "low")
        for name in ("PZ9", "fccu:ncf:7"):
            with self.assertRaises(ServeError):
                client.resolve(name)

    def test_drives_and_release_all(self) -> None:
        sim, client = self._open()
        client.drive("J1-2", "high")
        client.drive("net:LED_RED", uv=1_650_000)
        client.release(all=True)
        drives = [r["params"]["drive"] for r in sim.requests if r["op"] == "DRIVE"]
        self.assertEqual(drives, [{"state": "high"},
                                  {"state": "analog", "microvolts": "1650000"}])
        released = [r["params"]["endpoint"] for r in sim.requests if r["op"] == "RELEASE"]
        self.assertEqual(released, ["dut.J1-2", "dut.LED_RED"])

    def test_capture_returns_new_edges_in_nanoseconds(self) -> None:
        sim, client = self._open()
        self.assertEqual(client.capture("1ms", ["J1-2", "PA3"]),
                         [{"t": 2, "id": "PA3", "value": "high", "uv": None}])
        self.assertEqual(client.time(), 1_000_000)
        cursors = [r["params"]["cursor"] for r in sim.requests if r["op"] == "EDGE_BATCH"]
        self.assertEqual(cursors, ["0", "4"])

    def test_an_early_stop_and_a_refusal_raise(self) -> None:
        _, client = self._open(stop_at=5000)
        with self.assertRaisesRegex(ServeError, "stopped at 5 ns.*unmodeled"):
            client.run("1us")
        with self.assertRaisesRegex(ServeError, "unknown_name"):
            client.request("NOPE")

    def test_the_hash_ignores_limits(self) -> None:
        other = json.loads(json.dumps(DESCRIBE))
        other["config"]["limits"] = {}
        self.assertEqual(configuration_hash(DESCRIBE), configuration_hash(other))
        other["endpoints"][0]["pad"] = "PA4"
        self.assertNotEqual(configuration_hash(DESCRIBE), configuration_hash(other))


if __name__ == "__main__":
    unittest.main()
