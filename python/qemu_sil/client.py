"""JSON-RPC client for ``qemu-eabivle-sil serve``, and an optional raw bridge.

Serve keeps one QEMU SIL session and accepts one JSON object per line. Its
address is ``tcp:HOST:PORT`` or a Unix socket, ``unix:PATH`` or a path. This module sends ``drive``, ``get``, ``capture``, ``release``,
``time`` and ``run``. A caller that already holds the QEMU chardev can use
``BridgeClient`` instead; QEMU still accepts only one harness connection.
"""

from __future__ import annotations

import json
import os
import socket
import time
from pathlib import Path
from typing import Any

# The default of ``serve --listen`` on this kind of host.
DEFAULT_SERVE = (
    "/tmp/sil-serve.sock" if os.name == "posix" else "tcp:127.0.0.1:5745"
)
PROTOCOL_VERSION = 2


class ServeError(Exception):
    """Serve or the bridge refused the request."""


def connect(address: str | Path, timeout: float) -> socket.socket:
    """One attempt to connect to ``tcp:HOST:PORT``, ``unix:PATH`` or a path.

    Implements: SRS109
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
# Rationale: QEMU accepts one SIL chardev client; serve multiplexes JSON-RPC.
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
    """J1-04 and J1-4 name the same connector."""
    if "-" not in name:
        return name
    head, tail = name.rsplit("-", 1)
    if tail.isdigit():
        return f"{head}-{int(tail)}"
    return name


# Purpose: A Python caller that already owns the QEMU chardev can drive and
#   sample without going through serve.
# Rationale: The plan allows the binding to talk to serve or the raw bridge.
# Assumptions: This process is the only harness on that socket.
# Constraints: QEMU still accepts one SIL connection.
# Reference: Req: SRS105, plans/20261224_225301_sil-tools-pytest-suite-gaps.md
class BridgeClient:
    """JSON Lines client for the QEMU SIL chardev.

    Implements: SRS105
    """

    def __init__(self, address: str | Path, timeout: float = 30.0) -> None:
        self.address = str(address)
        self.timeout = timeout
        deadline = time.monotonic() + timeout
        while True:
            try:
                self.sock = connect(self.address, timeout)
                break
            except OSError:
                if time.monotonic() > deadline:
                    raise
                time.sleep(0.05)
        self.file = self.sock.makefile("rw", encoding="utf-8", newline="\n")
        self.seq = 0
        self.ready: dict[str, Any] = {}

    def close(self) -> None:
        """Close the bridge connection."""
        self.file.close()
        self.sock.close()

    def hello(self, on_disconnect: str = "hold") -> dict[str, Any]:
        """Open a free-mode session and keep the READY inventory."""
        self.ready = self.request(
            "HELLO",
            version=PROTOCOL_VERSION,
            mode="free",
            on_disconnect=on_disconnect,
        )
        return self.ready

    def request(self, type_: str, **fields: Any) -> dict[str, Any]:
        """Send one request and read until its reply."""
        seq = self.seq
        self.seq += 1
        fields.update(v=PROTOCOL_VERSION, seq=seq, type=type_)
        self.file.write(json.dumps(fields) + "\n")
        self.file.flush()
        while True:
            line = self.file.readline()
            if not line:
                raise ServeError("QEMU closed the bridge connection")
            msg = json.loads(line)
            if msg.get("ref") == seq:
                if msg.get("type") == "ERROR":
                    raise ServeError(
                        f"{type_} refused: {msg.get('code')} {msg.get('message')}"
                    )
                return msg

    def resolve(self, name: str) -> str:
        """Map a pad, net or connector name to the READY id."""
        want = _canon_conn(name)
        for conn in self.ready.get("conns", []):
            cid = conn["id"] if isinstance(conn, dict) else str(conn)
            if _canon_conn(cid) == want or cid == name:
                return cid
        for net in self.ready.get("nets", []):
            nid = net if isinstance(net, str) else str(net.get("id", net))
            if nid == name or nid == f"net:{name}":
                return nid if nid.startswith("net:") else f"net:{nid}"
        for pad in self.ready.get("pads", []):
            pid = pad["id"] if isinstance(pad, dict) else str(pad)
            if pid == name:
                return pid
        if name.startswith("net:") or name.startswith("pad:"):
            return name
        raise ServeError(f"READY does not list {name}")

    def get(self, pin: str) -> dict[str, Any]:
        """SAMPLE ``pin`` and return the SAMPLE_RESULT fields."""
        ident = self.resolve(pin)
        msg = self.request("SAMPLE", id=ident)
        return {
            "ok": True,
            "t": msg.get("t"),
            "id": msg.get("id", ident),
            "value": msg.get("value"),
            "uv": msg.get("uv"),
        }

    def drive(
        self, pin: str, value: str | None = None, uv: int | None = None
    ) -> dict[str, Any]:
        """DRIVE ``pin`` digitally or in microvolts."""
        ident = self.resolve(pin)
        if uv is not None:
            self.request("DRIVE", id=ident, mode="analog", uv=uv)
        elif value in ("z", "Z", "release"):
            self.request("DRIVE", id=ident, mode="release", value=None)
        elif value in ("1", "high", "h"):
            self.request("DRIVE", id=ident, mode="strong", value=1)
        elif value in ("0", "low", "l"):
            self.request("DRIVE", id=ident, mode="strong", value=0)
        else:
            raise ServeError(f"unknown drive value {value}")
        return {"ok": True}

    def release(self, pin: str | None = None, all: bool = False) -> dict[str, Any]:
        """Release one pin, or every READY net when ``all`` is true."""
        if all:
            for net in self.ready.get("nets", []):
                nid = net if isinstance(net, str) else str(net.get("id", net))
                self.drive(nid if str(nid).startswith("net:") else f"net:{nid}", "z")
            return {"ok": True}
        if pin is None:
            raise ServeError("release needs pin or all")
        return self.drive(pin, "z")

    def time(self) -> int:
        """Virtual time from a SAMPLE of the first READY net."""
        nets = self.ready.get("nets") or []
        if not nets:
            raise ServeError("READY lists no nets")
        nid = nets[0] if isinstance(nets[0], str) else str(nets[0].get("id"))
        ident = nid if str(nid).startswith("net:") else f"net:{nid}"
        msg = self.request("SAMPLE", id=ident)
        return int(msg["t"])

    def run(self, duration: str) -> dict[str, Any]:
        """Wait until virtual time has advanced by ``duration``."""
        ns = _parse_duration_ns(duration)
        start = self.time()
        deadline = time.monotonic() + self.timeout
        while self.time() < start + ns:
            if time.monotonic() > deadline:
                raise ServeError("timed out waiting for virtual time")
            time.sleep(0.001)
        return {"ok": True, "simulation_time_ns": start + ns}

    def capture(self, duration: str = "1s") -> list[dict[str, Any]]:
        """Advance ``duration``; free-mode OBSERVE lines are not queued here."""
        self.run(duration)
        return []


def _parse_duration_ns(text: str) -> int:
    """Parse ``10s``, ``10ms``, ``10us`` or ``10ns`` into nanoseconds."""
    raw = text.strip()
    units = (("ns", 1), ("us", 1_000), ("ms", 1_000_000), ("s", 1_000_000_000))
    for suffix, mul in units:
        if raw.endswith(suffix):
            return int(float(raw[: -len(suffix)]) * mul)
    return int(raw)
