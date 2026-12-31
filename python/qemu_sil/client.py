"""Clients for ``qemu-eabivle-sil serve`` and for ``e200-sim`` itself.

``ServeClient`` talks to serve, which keeps one simulator session and
accepts one JSON object per line. It sends ``drive``,
``get``, ``capture``, ``release``, ``time`` and ``run``.

``SimClient`` has the same calls and speaks the SIL protocol, version 1, to
``e200-sim serve``. The simulator serves one client at a time.

An address is ``tcp:HOST:PORT``, or a Unix socket as ``unix:PATH`` or a path.
"""

from __future__ import annotations

import json
import os
import re
import socket
import time
from collections.abc import Iterator
from pathlib import Path
from typing import Any

# The default of ``serve --listen`` on this kind of host.
DEFAULT_SERVE = (
    "/tmp/sil-serve.sock" if os.name == "posix" else "tcp:127.0.0.1:5745"
)
PROTOCOL_VERSION = 1
PS = 1000  # picoseconds, the unit of the protocol, in a nanosecond


class ServeError(Exception):
    """Serve or the simulator refused the request."""


def connect(address: str | Path, timeout: float) -> socket.socket:
    """One attempt to connect to ``tcp:HOST:PORT``, ``unix:PATH`` or a path.

    Implements: SRS135
    """
    text = str(address)
    if text.startswith("tcp:"):
        host, colon, port = text[len("tcp:") :].rpartition(":")
        if not colon or not host or not port.isdigit():
            raise ValueError(f"{text}: expected tcp:HOST:PORT")
        sock = socket.create_connection((host.strip("[]"), int(port)), timeout)
        sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        return sock
    if not hasattr(socket, "AF_UNIX"):
        raise ValueError(f"{text}: this host has no Unix sockets; use tcp:HOST:PORT")
    sock = socket.socket(socket.AF_UNIX)
    sock.settimeout(timeout)
    try:
        sock.connect(text.removeprefix("unix:"))
    except OSError:
        sock.close()
        raise
    return sock


# Purpose: Pytest and other Python callers share the held serve session.
# Rationale: The simulator accepts one client; serve multiplexes JSON-RPC.
# Assumptions: serve is already listening at the address.
# Constraints: One request and one reply per connection, matching serve::call.
# Reference: Req: SRS105, plans/20261224_225301_sil-tools-pytest-suite-gaps.md
class ServeClient:
    """Send serve JSON-RPC operations over a local socket.

    Implements: SRS105
    """

    def __init__(self, address: str | Path = DEFAULT_SERVE, timeout: float = 30.0) -> None:
        self.address = str(address)
        self.timeout = timeout

    def call(self, op: str, **fields: Any) -> dict[str, Any]:
        """Send one operation and return the reply object."""
        req = {"op": op, **fields}
        sock = connect(self.address, self.timeout)
        try:
            sock.sendall((json.dumps(req) + "\n").encode("utf-8"))
            buf = b""
            while b"\n" not in buf:
                chunk = sock.recv(65536)
                if not chunk:
                    raise ServeError("serve closed")
                buf += chunk
        finally:
            sock.close()
        reply = json.loads(buf.split(b"\n", 1)[0].decode("utf-8"))
        if reply.get("ok") is False:
            raise ServeError(str(reply.get("error", "serve error")))
        return reply

    def get(self, pin: str) -> dict[str, Any]:
        """Sample ``pin`` and return t, id, value and uv."""
        return self.call("get", pin=pin)

    def drive(
        self, pin: str, value: str | None = None, uv: int | None = None
    ) -> dict[str, Any]:
        """Drive ``pin`` to a digital state or a microvolt level."""
        if uv is not None:
            return self.call("drive", pin=pin, uv=uv)
        if value is None:
            raise ServeError("drive needs value or uv")
        return self.call("drive", pin=pin, value=value)

    def release(self, pin: str | None = None, all: bool = False) -> dict[str, Any]:
        """Release one pin, or every held drive when ``all`` is true."""
        if all:
            return self.call("release", all=True)
        if pin is None:
            raise ServeError("release needs pin or all")
        return self.call("release", pin=pin)

    def time(self) -> int:
        """Current virtual time in nanoseconds."""
        reply = self.call("time")
        return int(reply["simulation_time_ns"])

    def run(self, duration: str) -> dict[str, Any]:
        """Advance virtual time by ``duration`` (for example ``10ms``)."""
        return self.call("run", **{"for": duration})

    def capture(self, duration: str = "1s") -> list[dict[str, Any]]:
        """Wait ``duration`` and return the observe events serve collected."""
        reply = self.call("capture", duration=duration)
        return list(reply.get("events", []))


def _canon_conn(name: str) -> str:
    """J1-04 and J1-4 name the same connector pin."""
    m = re.fullmatch(r"(J\d+)-0*(\d+)", name)
    return f"{m[1]}-{m[2]}" if m else name


def configuration_hash(describe: dict[str, Any]) -> str:
    """Hash of what the firmware is wired to, as ``info`` prints it.

    FNV-1a over the configuration without its limits and the endpoints.
    """
    config = {k: v for k, v in describe["config"].items() if k != "limits"}
    ends = [[e["name"], e.get("pad"), e["drivable"], e.get("detail")]
            for e in describe["endpoints"]]
    text = json.dumps([config, ends], sort_keys=True, separators=(",", ":"),
                      ensure_ascii=False)
    value = 0xCBF29CE484222325
    for byte in text.encode("utf-8"):
        value = (value ^ byte) * 0x100000001B3 % (1 << 64)
    return f"{value:016x}"


# Purpose: A Python caller can drive and sample without going through serve.
# Rationale: Times and voltages are decimal strings in the protocol, so no
#   value passes through a float.
# Assumptions: This process is the only client of the simulator.
# Constraints: Virtual time advances in run and capture only.
# Reference: Req: SRS105, plans/20261231_135615_e200-rs-backend.md, T09
class SimClient:
    """Client of the SIL protocol, version 1.

    Implements: SRS105, SRS131, SRS133
    """

    def __init__(self, address: str | Path, timeout: float = 30.0,
                 device: str = "dut", source: str = "qemu_sil") -> None:
        self.address = str(address)
        self.device = device
        self.source = source
        self.now_ps = 0
        self.server: dict[str, Any] = {}
        self.description: dict[str, Any] = {}
        self._driven: set[str] = set()
        self._cursor = 0
        self._next_id = 0
        self._names: dict[str, str] = {}
        self.sock = self._connect(timeout)
        self.file = self.sock.makefile("rwb")

    def _connect(self, timeout: float) -> socket.socket:
        deadline = time.monotonic() + timeout
        while True:
            try:
                return connect(self.address, timeout)
            except OSError:
                if time.monotonic() > deadline:
                    raise
                time.sleep(0.05)

    def close(self) -> None:
        """Close the connection. Drives stay until they are released."""
        self.file.close()
        self.sock.close()

    def request(self, op: str, **params: Any) -> dict[str, Any]:
        """Send one request and return its result."""
        self._next_id += 1
        ident = str(self._next_id)
        msg = {"v": PROTOCOL_VERSION, "id": ident, "op": op, "params": params}
        self.file.write(json.dumps(msg).encode("utf-8") + b"\n")
        self.file.flush()
        line = self.file.readline()
        if not line.endswith(b"\n"):
            raise ServeError("the simulator closed the connection")
        reply = json.loads(line)
        if not reply.get("ok"):
            err = reply.get("error", {})
            raise ServeError(f"{op} refused: {err.get('code')} {err.get('message')}")
        if reply.get("id") != ident:
            raise ServeError(f"reply {reply.get('id')!r} does not answer {ident!r}")
        return reply["result"]

    def hello(self) -> dict[str, Any]:
        """Open the session. Returns what the simulator says of itself."""
        self.server = self.request("HELLO", versions=[PROTOCOL_VERSION],
                                   client="qemu_sil")
        return self.server

    def describe(self) -> dict[str, Any]:
        """Read the board description, which holds every signal name."""
        self.description = self.request("DESCRIBE")
        self._names = {}
        for end in self.description["endpoints"]:
            device, _, short = end["name"].partition(".")
            if device == self.device:
                self._names[_canon_conn(short)] = end["name"]
        self.now_ps = int(self.request("READY")["time"])
        return self.description

    def resolve(self, name: str) -> str:
        """The endpoint of a pad, net, part, LED, package or connector pin."""
        kind, sep, short = name.partition(":")
        if not sep:
            kind, short = "", name
        if kind == "pin":
            short = f"MCU-{short}"
        found = self._names.get(_canon_conn(short))
        if found is None or kind not in ("", "net", "pad", "part", "led", "pin"):
            raise ServeError(f"the board has no signal {name}")
        return found

    def get(self, pin: str) -> dict[str, Any]:
        """Sample ``pin`` and return t, id, value and uv."""
        seen = self.request("OBSERVE", endpoints=[self.resolve(pin)])
        seen = seen["observations"][0]
        uv = seen.get("microvolts")
        lit = pin.startswith("led:") and seen.get("led")
        return {"ok": True, "t": self.time(), "id": pin,
                "value": lit or seen["state"],
                "uv": None if uv is None else int(uv)}

    def apply(self, endpoint: str, drive: dict[str, Any],
              at_ps: int | None = None) -> None:
        """Drive an endpoint now or at a time, in the terms of the protocol."""
        when = {} if at_ps is None else {"at": str(at_ps)}
        self.request("DRIVE", source=self.source, endpoint=endpoint,
                     drive=drive, **when)
        self._driven.add(endpoint)

    def drive(
        self, pin: str, value: str | None = None, uv: int | None = None
    ) -> dict[str, Any]:
        """Drive ``pin`` to a digital state or a microvolt level."""
        if uv is None and value in ("z", "Z", "release"):
            return self.release(pin)
        if uv is not None:
            level = {"state": "analog", "microvolts": str(uv)}
        elif value in ("1", "high", "h"):
            level = {"state": "high"}
        elif value in ("0", "low", "l"):
            level = {"state": "low"}
        else:
            raise ServeError(f"unknown drive value {value}")
        self.apply(self.resolve(pin), level)
        return {"ok": True}

    def release(self, pin: str | None = None, all: bool = False) -> dict[str, Any]:
        """Release one pin, or everything this client drives."""
        if pin is None and not all:
            raise ServeError("release needs pin or all")
        for end in sorted(self._driven) if all else [self.resolve(str(pin))]:
            self.request("RELEASE", source=self.source, endpoint=end)
            self._driven.discard(end)
        return {"ok": True}

    def time(self) -> int:
        """Current virtual time in nanoseconds."""
        return self.now_ps // PS

    def run_until(self, until_ps: int) -> None:
        """Advance to ``until_ps``. A stop before that is an error."""
        done = self.request("RUN_UNTIL", until=str(until_ps))
        self.now_ps = int(done["time"])
        if self.now_ps < until_ps:
            stop = json.dumps(done["stop"], sort_keys=True)
            raise ServeError(f"the simulation stopped at {self.time()} ns: {stop}")

    def run(self, duration: str) -> dict[str, Any]:
        """Advance virtual time by ``duration`` (for example ``10ms``)."""
        self.run_until(self.now_ps + _parse_duration_ns(duration) * PS)
        return {"ok": True, "simulation_time_ns": self.time()}

    def record(self, endpoints: list[str]) -> None:
        """Record the changes of ``endpoints`` from now on."""
        self.request("CAPTURE", endpoints=endpoints)
        # A capture may still hold edges of an earlier client.
        for _ in self.edges():
            pass

    def edges(self) -> Iterator[dict[str, Any]]:
        """The recorded edges that were not read yet, as the protocol has them."""
        more = True
        while more:
            batch = self.request("EDGE_BATCH", cursor=str(self._cursor))
            self._cursor = int(batch["next"])
            if int(batch["lost"]):
                raise ServeError(f"the simulator dropped {batch['lost']} edges")
            yield from batch["edges"]
            more = batch["more"]

    def capture(self, duration: str = "1s", pins: list[str] | None = None
                ) -> list[dict[str, Any]]:
        """Run for ``duration`` and return the changes of ``pins``, or of
        every pad."""
        if pins:
            names = {self.resolve(p): p for p in pins}
        else:
            names = {e["name"]: f"net:{e['pad']}"
                     for e in self.description["endpoints"]
                     if e.get("pad") and e["name"] == f"{self.device}.{e['pad']}"}
        self.record(list(names))
        self.run(duration)
        return [{"t": int(e["time"]) // PS, "id": names[e["endpoint"]],
                 "value": e["state"],
                 "uv": None if e.get("microvolts") is None else int(e["microvolts"])}
                for e in self.edges()]


def _parse_duration_ns(text: str) -> int:
    """Parse ``10s``, ``10ms``, ``10us`` or ``10ns`` into nanoseconds."""
    raw = text.strip()
    units = (("ns", 1), ("us", 1_000), ("ms", 1_000_000), ("s", 1_000_000_000))
    for suffix, mul in units:
        if raw.endswith(suffix):
            return int(float(raw[: -len(suffix)]) * mul)
    return int(raw)
