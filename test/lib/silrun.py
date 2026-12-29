#!/usr/bin/env python3
"""Run one DEVKIT-MPC5744P example image in QEMU and record what it does.

The shared runner behind every ``test/<category>/<Example>/`` test. It
boots the image on ``-M devkit-mpc5744p`` and records, in virtual time:

- the net, pad and LED changes the SIL bridge reports (``sil=``), in
  strict lockstep with a fixed quantum;
- the bytes written to ``serial0`` (LINFlexD_0) and ``serial1``
  (LINFlexD_1, the UART of the examples);
- the CAN frames on a SocketCAN interface, when one is given (Linux only:
  elsewhere such a test is skipped);
- the QEMU log of unmodelled accesses and guest errors.

A test module builds a :class:`Run`, calls :meth:`Run.execute`, checks
the :class:`Result`, and hands both to :func:`finish`, which prints the
verdict, writes the JSON record and returns the exit status.

The runner talks the bridge's JSON Lines protocol itself, so it needs only
Python 3 and a QEMU with the ``devkit-mpc5744p`` machine. It never reads
or writes guest memory: stimuli go through board parts and nets.

Exit status: 0 pass, 1 fail, 77 skipped (a dependency is missing).

Environment:
    QEMU          QEMU binary; default: the first of ``qemu-system-ppc`` and
                  ``qemu-system-e200`` on PATH that has the machine
    EXAMPLES_DIR  the examples checkout; default
                  ``third-party/DEVKIT-MPC5744P-Examples`` of this repo
    SIL_DATA_DIR  where JSON records go; default ``docs/examples/data``
    SIL_MAP_HASH  netlist hash for strict mode; default the Rev. E1 netlist
    SIL_SAMPLE_HZ sample rate for wide CSV and HDF5; unset keeps native times
    SIL_INTERVAL_NS resampling interval in nanoseconds; overrides SIL_SAMPLE_HZ
    SIL_BIN       qemu-eabivle-sil binary used to write HDF5; default: PATH
                  or ``target/release/qemu-eabivle-sil``
    CAN_IF        SocketCAN interface for CAN examples; default: the first
                  of vcan0..vcan9 that no other running test holds
"""

from __future__ import annotations

import csv
import hashlib
import json
import os
import select
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Callable

MS = 1_000_000
PROTOCOL_VERSION = 2
EXIT_PASS, EXIT_FAIL, EXIT_SKIP = 0, 1, 77

REPO = Path(__file__).resolve().parents[2]
MACHINE = "devkit-mpc5744p"
# Purpose: Strict mode refuses a session whose netlist hash differs, so a
#   change of the board's nets fails a test instead of renaming pins silently.
# Assumptions: The hash of the Rev. E1 netlist in the e200 fork (e200-vle-v3).
MAP_HASH = os.environ.get("SIL_MAP_HASH", "5ba9b98e6deaec93")


class Skip(Exception):
    """A dependency of the test is missing; nothing was tested."""


def machine_listed(qemu: str) -> bool:
    """Tell whether a QEMU binary has the devkit-mpc5744p machine."""
    try:
        out = subprocess.run([qemu, "-M", "help"], capture_output=True,
                             text=True, timeout=30, check=False).stdout
    except (OSError, subprocess.TimeoutExpired):
        return False
    return any(line.split()[:1] == [MACHINE] for line in out.splitlines())


def find_qemu() -> str:
    """Choose the QEMU binary: $QEMU, else the system one with the machine."""
    env = os.environ.get("QEMU")
    if env:
        if not machine_listed(env):
            raise Skip(f"QEMU={env} has no {MACHINE} machine")
        return env
    for name in ("qemu-system-ppc", "qemu-system-e200"):
        path = shutil.which(name)
        if path and machine_listed(path):
            return path
    raise Skip(f"no qemu-system-ppc or qemu-system-e200 with {MACHINE} on PATH")


def examples_dir() -> Path:
    """The DEVKIT-MPC5744P-Examples checkout."""
    return Path(os.environ.get(
        "EXAMPLES_DIR", REPO / "third-party" / "DEVKIT-MPC5744P-Examples"))


def example_elf(rel: str) -> Path:
    """The image of an example, by its path under ``examples/``."""
    elf = examples_dir() / "examples" / rel / (Path(rel).name + ".elf")
    if not elf.exists():
        raise Skip(f"{elf} is not built (make -C {elf.parent})")
    return elf


def qemu_version(qemu: str) -> str:
    """The first line of ``qemu --version``."""
    out = subprocess.run([qemu, "--version"], capture_output=True, text=True,
                         check=False).stdout
    return out.splitlines()[0] if out else "unknown"


def sha256(path: Path) -> str:
    """The SHA-256 of a file, hex."""
    return hashlib.sha256(path.read_bytes()).hexdigest()


class Bridge:
    """A client of the SIL bridge (JSON Lines, protocol version 2)."""

    def __init__(self, port: int, timeout: float = 120.0) -> None:
        self.sock = connect_port(port)
        self.sock.settimeout(timeout)
        self.file = self.sock.makefile("rw", encoding="utf-8", newline="\n")
        self.seq = 0
        self.sync: dict[str, Any] = {}
        self.ready: dict[str, Any] = {}
        self.events: list[dict[str, Any]] = []

    def close(self) -> None:
        """Close the connection."""
        self.file.close()
        self.sock.close()

    def read(self) -> dict[str, Any]:
        """Read one message."""
        line = self.file.readline()
        if not line:
            raise EOFError("QEMU closed the bridge connection")
        msg = json.loads(line)
        if msg["type"] == "SYNC":
            self.sync = msg
        return msg

    def send(self, type_: str, **fields: Any) -> int:
        """Send one message; return its sequence number."""
        seq = self.seq
        self.seq += 1
        fields.update(v=PROTOCOL_VERSION, seq=seq, type=type_)
        self.file.write(json.dumps(fields) + "\n")
        self.file.flush()
        return seq

    def request(self, type_: str, **fields: Any) -> dict[str, Any]:
        """Send a request and read up to its answer."""
        seq = self.send(type_, **fields)
        while True:
            msg = self.read()
            if msg.get("ref") == seq:
                if msg["type"] == "ERROR":
                    raise RuntimeError(f"{type_} refused: {msg.get('code')} "
                                       f"{msg.get('message')}")
                return msg
            self.events.append(msg)

    def wait_sync(self) -> dict[str, Any]:
        """Read up to the next SYNC."""
        while True:
            msg = self.read()
            if msg["type"] == "SYNC":
                return msg
            if msg["type"] == "ERROR":
                raise RuntimeError(f"bridge error: {msg}")
            self.events.append(msg)

    def hello_lockstep(self, quantum_ns: int, batch: bool = True,
                       count: list[str] | None = None) -> None:
        """Open a lockstep session; batch: one EDGE_BATCH per quantum;
        count: nets reported as one COUNT per quantum instead of edges."""
        extra: dict[str, Any] = {"count": count} if count else {}
        self.ready = self.request("HELLO", version=PROTOCOL_VERSION,
                                  mode="lockstep", quantum_ns=quantum_ns,
                                  map_hash=MAP_HASH,
                                  observe="batch" if batch else "events",
                                  **extra)
        self.wait_sync()

    def step(self) -> None:
        """Run to the next quantum boundary."""
        self.send("CONTINUE", ref=self.sync["seq"])
        self.wait_sync()

    def drive(self, step: dict[str, Any]) -> None:
        """Apply one drive step: digital value or analog millivolts."""
        if step.get("mode") == "analog":
            self.request("DRIVE", id=step["drive"], mode="analog", mv=step["mv"])
        else:
            self.request("DRIVE", id=step["drive"], value=step["value"])

    def wave(self, step: dict[str, Any]) -> None:
        """Start a square wave on a net: period_ns, high_ns, count."""
        self.request("WAVE", id=step["wave"], shape="square",
                     period_ns=step["period_ns"], high_ns=step["high_ns"],
                     count=step["count"])


@dataclass
class Result:
    """What one run recorded."""

    command: list[str]
    qemu: str
    qemu_version: str
    elf: str
    elf_sha256: str
    ms: int
    stimulus: list[dict[str, Any]]
    wall_s: float = 0.0
    error: str = ""
    serial0: bytes = b""
    serial1: bytes = b""
    edges: dict[str, list[list[Any]]] = field(default_factory=dict)
    edge_counts: dict[str, int] = field(default_factory=dict)
    can: list[dict[str, Any]] = field(default_factory=list)
    log: list[str] = field(default_factory=list)
    inventory: int = 0
    counts: dict[str, dict[str, Any]] = field(default_factory=dict)

    def frequency_hz(self, sig: str) -> float:
        """Mean frequency of a counted net: rising edges over the time
        between its first and last counted quantum."""
        c = self.counts.get(sig)
        if not c or c["window_ns"] <= 0:
            return 0.0
        return c["rising"] * 1e9 / c["window_ns"]

    def duty(self, sig: str) -> float:
        """Fraction of time a counted net was high while it toggled."""
        c = self.counts.get(sig)
        return c["high_ns"] / c["window_ns"] if c and c["window_ns"] else 0.0

    @property
    def uart(self) -> str:
        """LINFlexD_1 text (the examples' UART), decoded as Latin-1."""
        return self.serial1.decode("latin-1")

    @property
    def uart0(self) -> str:
        """LINFlexD_0 text, decoded as Latin-1."""
        return self.serial0.decode("latin-1")

    def changes(self, sig: str, value: Any = None) -> list[float]:
        """Times (ms) at which a signal changed, optionally to one value."""
        return [e[0] for e in self.edges.get(sig, [])
                if value is None or e[1] == value]

    def value_at(self, sig: str, t_ms: float, default: Any = None) -> Any:
        """The value a signal last changed to at or before t_ms."""
        val = default
        for t, v in self.edges.get(sig, []):
            if t > t_ms:
                break
            val = v
        return val

    def count(self, sig: str) -> int:
        """How many changes a signal had, including those not kept."""
        return self.edge_counts.get(sig, 0)

    def period_ms(self, sig: str, value: Any) -> float:
        """Median time between changes of a signal to one value."""
        times = self.changes(sig, value)
        gaps = sorted(b - a for a, b in zip(times, times[1:]))
        return gaps[len(gaps) // 2] if gaps else 0.0

    def log_lines(self, needle: str) -> list[str]:
        """QEMU log lines that contain a string."""
        return [line for line in self.log if needle in line]

    def to_json(self) -> dict[str, Any]:
        """The record, for the report."""
        return {
            "command": " ".join(self.command), "qemu": self.qemu,
            "qemu_version": self.qemu_version, "elf": self.elf,
            "elf_sha256": self.elf_sha256, "ms": self.ms,
            "stimulus": self.stimulus, "wall_s": self.wall_s,
            "error": self.error,
            "serial0": self.uart0, "serial1": self.uart,
            "edge_counts": self.edge_counts,
            "edges": {k: v[:40] for k, v in self.edges.items()},
            "counts": self.counts,
            "can": self.can[:40], "can_count": len(self.can),
            "log": summarize_log(self.log),
        }


def summarize_log(lines: list[str]) -> list[str]:
    """Collapse repeated QEMU log lines into 'Nx text', most frequent first."""
    counts: dict[str, int] = {}
    for line in lines:
        counts[line] = counts.get(line, 0) + 1
    return [f"{n}x {text}" for text, n in
            sorted(counts.items(), key=lambda kv: -kv[1])[:30]]


# Purpose: Keep every edge for the checks but bound the memory of a run.
# Rationale: 20Square and SGEN toggle pads at up to MHz rates; the checks need
#   counts and a period estimate, not every edge.
# Constraints: EDGE_KEEP edges per signal are kept; counts stay exact.
EDGE_KEEP = 20000


@dataclass
class Run:
    """One QEMU run of an example image.

    Attributes:
        example: path under ``examples/``, e.g. ``basics/Hello_World``.
        ms: virtual time to run, in milliseconds.
        steps: stimulus, a list of ``{"t_ms": T, "drive": ID, "value": V}``,
            ``{"t_ms": T, "drive": ID, "mode": "analog", "mv": MV}``,
            ``{"t_ms": T, "wave": ID, "period_ns": P, "high_ns": H,
            "count": N}`` (a square wave played by QEMU in virtual time) or
            ``{"t_ms": T, "can": [ID, "hexdata"]}`` or
            ``{"t_ms": T, "key": "text"}`` (bytes typed on LINFlexD_1).
        count: nets QEMU counts (edges, period, time high per quantum)
            instead of reporting each edge; for MHz signals.
        uart_header: J175 at 3-5+4-6: LINFlexD_1 on a header UART adapter,
            without the LIN transceiver's echo, so typed keys arrive as is.
        can: bridge FlexCAN_0 to SocketCAN ($CAN_IF, default vcan0).
        serial0: chardev spec for LINFlexD_0 instead of a capture file.
        machine_opts: extra ``-M`` options, e.g. ``jumpers=...``.
        extra: extra QEMU arguments, e.g. ``-global ...``.
        quantum_ms: lockstep quantum.
        wall_limit_s: give up after this much wall time.
    """

    example: str
    ms: int = 3000
    steps: list[dict[str, Any]] = field(default_factory=list)
    can: bool = False
    serial0: str = ""
    machine_opts: str = ""
    extra: list[str] = field(default_factory=list)
    quantum_ms: int = 1
    wall_limit_s: float = 900.0
    uart_header: bool = False
    count: list[str] = field(default_factory=list)
    on_step: Callable[["Run", Bridge, float], None] | None = None

    def command(self, qemu: str, elf: Path, d: Path, sil: int,
                uart: int) -> list[str]:
        """The QEMU command line for this run; the ports of the SIL and serial1."""
        machine = f"{MACHINE},sil=sil,sil-strict=on"
        if self.uart_header:
            machine += ",jumpers=J175=3-5+4-6"
        if self.machine_opts:
            machine += "," + self.machine_opts
        if self.can:
            machine += f",canbus0={can_interface()}"
        return [qemu, "-M", machine,
                "-chardev", chardev("sil", sil),
                "-icount", "shift=4,sleep=off",
                "-display", "none", "-monitor", "none",
                "-serial", self.serial0 or f"file:{d / 'serial0.bin'}",
                *self.serial1_args(d, uart),
                "-d", "unimp,guest_errors", "-D", str(d / "qemu.log"),
                *self.extra,
                "-kernel", str(elf)]

    def typed(self) -> bool:
        """Whether the stimulus types keys on LINFlexD_1."""
        return any("key" in s for s in self.steps)

    def serial1_args(self, d: Path, uart: int) -> list[str]:
        """serial1: a socket the runner types into, or a capture file."""
        if self.typed():
            return ["-chardev", chardev("uart1", uart), "-serial", "chardev:uart1"]
        return ["-serial", f"file:{d / 'serial1.bin'}"]

    def execute(self) -> Result:
        """Boot the image, apply the stimulus for ``ms``, collect the record."""
        qemu = find_qemu()
        elf = example_elf(self.example)
        can = open_can() if self.can else None
        steps = sorted(self.steps, key=lambda s: s["t_ms"])
        with tempfile.TemporaryDirectory(prefix="silrun-") as tmp:
            d = Path(tmp)
            sil, uart = free_ports(2)
            cmd = self.command(qemu, elf, d, sil, uart)
            res = Result(command=cmd, qemu=qemu, qemu_version=qemu_version(qemu),
                         elf=str(elf.relative_to(examples_dir())),
                         elf_sha256=sha256(elf), ms=self.ms, stimulus=steps)
            with open(d / "stderr.txt", "wb") as err:
                proc = subprocess.Popen(cmd, stderr=err)
                try:
                    self._drive(sil, uart, res, steps, can)
                except Exception as exc:  # pylint: disable=broad-except
                    res.error = f"{type(exc).__name__}: {exc}"
                finally:
                    proc.kill()
                    proc.wait()
                    if can:
                        can.close()
            for name in ("serial0", "serial1"):
                path = d / f"{name}.bin"
                if path.exists():
                    setattr(res, name, path.read_bytes())
            log = d / "qemu.log"
            res.log = log.read_text(errors="replace").splitlines() if log.exists() else []
            stderr = (d / "stderr.txt").read_text(errors="replace").strip()
            if stderr and not res.error:
                res.log += [f"stderr: {x}" for x in stderr.splitlines()]
        return res

    def _drive(self, sil: int, uart_port: int, res: Result,
               steps: list[dict[str, Any]], can: socket.socket | None) -> None:
        bridge = Bridge(sil)
        uart = connect_port(uart_port) if self.typed() else None
        try:
            bridge.hello_lockstep(self.quantum_ms * MS, count=self.count)
            res.inventory = len(bridge.ready.get("signals", []) or [])
            t0 = bridge.sync["t"]
            end = t0 + self.ms * MS
            wall0 = time.monotonic()
            while bridge.sync["t"] < end:
                now_ms = (bridge.sync["t"] - t0) / MS
                while steps and steps[0]["t_ms"] <= now_ms:
                    s = steps.pop(0)
                    if "drive" in s:
                        bridge.drive(s)
                    elif "wave" in s:
                        bridge.wave(s)
                    elif "key" in s and uart is not None:
                        uart.sendall(s["key"].encode("latin-1"))
                    elif "can" in s and can is not None:
                        cid, data = s["can"]
                        raw = bytes.fromhex(data)
                        can.send(struct.pack("=IB3x8s", cid, len(raw),
                                             raw.ljust(8, b"\0")))
                        res.can.append({"t_ms": round(now_ms, 3), "dir": "tx",
                                        "id": f"0x{cid:x}", "data": data})
                if self.on_step:
                    self.on_step(self, bridge, now_ms)
                bridge.step()
                t_ms = (bridge.sync["t"] - t0) / MS
                if can is not None:
                    while select.select([can], [], [], 0)[0]:
                        raw = can.recv(16)
                        cid, dlc = struct.unpack("=IB", raw[:5])
                        res.can.append({"t_ms": round(t_ms, 3), "dir": "rx",
                                        "id": f"0x{cid & 0x1FFFFFFF:x}",
                                        "data": raw[8:8 + dlc].hex()})
                self._collect(bridge, res, t0)
                if uart is not None:
                    while select.select([uart], [], [], 0)[0]:
                        chunk = uart.recv(65536)
                        if not chunk:
                            break
                        res.serial1 += chunk
                if time.monotonic() - wall0 > self.wall_limit_s:
                    res.error = (f"wall-clock limit {self.wall_limit_s:.0f} s "
                                 f"at {t_ms:.0f} ms virtual")
                    break
            res.wall_s = round(time.monotonic() - wall0, 2)
        finally:
            bridge.close()
            if uart is not None:
                uart.close()

    @staticmethod
    def _collect(bridge: Bridge, res: Result, t0: int) -> None:
        for msg in bridge.events:
            batch = msg["edges"] if msg["type"] == "EDGE_BATCH" else [msg]
            for e in batch:
                if e.get("type") == "COUNT":
                    Run._add_count(res, e)
                    continue
                if e.get("type", "OBSERVE") != "OBSERVE":
                    continue
                sig = e["id"]
                res.edge_counts[sig] = res.edge_counts.get(sig, 0) + 1
                kept = res.edges.setdefault(sig, [])
                if len(kept) < EDGE_KEEP:
                    row: list[Any] = [round((e["t"] - t0) / MS, 6), e["value"]]
                    if e.get("uv") is not None:
                        row.append(e["uv"])
                    kept.append(row)
        bridge.events.clear()


def _add_count(res: Result, e: dict[str, Any]) -> None:
    """Fold one COUNT into the totals of its net."""
    c = res.counts.setdefault(e["id"], {"edges": 0, "rising": 0,
                                        "high_ns": 0, "window_ns": 0,
                                        "period_ns_min": 0, "period_ns_max": 0,
                                        "quanta": 0})
    c["edges"] += e["edges"]
    c["rising"] += e["rising"]
    c["high_ns"] += e["high_ns"]
    c["window_ns"] += e["window_ns"]
    c["quanta"] += 1
    p = e["period_ns"]
    if p:
        c["period_ns_min"] = min(c["period_ns_min"] or p, p)
        c["period_ns_max"] = max(c["period_ns_max"], p)


Run._add_count = staticmethod(_add_count)  # type: ignore[attr-defined]


def free_ports(count: int) -> list[int]:
    """TCP ports of 127.0.0.1 that nothing uses at the moment."""
    socks = [socket.create_server(("127.0.0.1", 0)) for _ in range(count)]
    ports = [s.getsockname()[1] for s in socks]
    for s in socks:
        s.close()
    return ports


def chardev(ident: str, port: int) -> str:
    """The -chardev value of a local port that QEMU listens on."""
    return f"socket,id={ident},host=127.0.0.1,port={port},server=on,wait=off"


def connect_port(port: int) -> socket.socket:
    """Connect to a port of QEMU, waiting for it to listen."""
    deadline = time.monotonic() + 10
    while True:
        try:
            sock = socket.create_connection(("127.0.0.1", port))
            sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            return sock
        except OSError:
            if time.monotonic() > deadline:
                raise
            time.sleep(0.05)


_CAN_CLAIM: list[Any] = []


# Purpose: Let CAN tests run in parallel without hearing each other.
# Rationale: Each process locks one of vcan0-vcan9 for its lifetime, so
#   concurrent tests get separate buses with no shared configuration.
# Assumptions: The host has vcan0..vcan9 up; CAN_IF overrides the choice.
def can_interface() -> str:
    """The SocketCAN interface for this process: $CAN_IF, else the first
    of vcan0..vcan9 no other test holds (a lock file per interface)."""
    if sys.platform != "linux":
        raise Skip("the CAN tests need SocketCAN, which only Linux has")
    import fcntl  # pylint: disable=import-outside-toplevel
    if os.environ.get("CAN_IF"):
        return os.environ["CAN_IF"]
    if _CAN_CLAIM:
        return _CAN_CLAIM[0]
    for n in range(10):
        name = f"vcan{n}"
        if not Path(f"/sys/class/net/{name}").exists():
            continue
        fd = open(Path(tempfile.gettempdir()) / f"silrun-{name}.lock", "w")
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except OSError:
            fd.close()
            continue
        _CAN_CLAIM[:] = [name, fd]
        return name
    return "vcan0"


def open_can() -> socket.socket:
    """Open the SocketCAN interface, or skip if it is absent."""
    name = can_interface()
    if not Path(f"/sys/class/net/{name}").exists():
        raise Skip(f"SocketCAN interface {name} is absent "
                   f"(sudo ip link add {name} type vcan && sudo ip link set {name} up)")
    sock = socket.socket(socket.AF_CAN, socket.SOCK_RAW, socket.CAN_RAW)
    sock.bind((name,))
    sock.setblocking(False)
    return sock


@dataclass
class Check:
    """One pass criterion and what was observed for it."""

    criterion: str
    passed: bool
    observed: str
    gap: str = ""

    def to_json(self) -> dict[str, Any]:
        """The check, for the report."""
        return {"criterion": self.criterion, "passed": self.passed,
                "observed": self.observed, "gap": self.gap}


def near(value: float, expect: float, tol: float) -> bool:
    """Whether value is within a relative tolerance of expect."""
    return abs(value - expect) <= abs(expect) * tol


def check_period(r: Result, sig: str, value: Any, expect_ms: float,
                 label: str, tol: float = 0.02, gap: str = "") -> Check:
    """The median time between changes of sig to value is expect_ms."""
    got = r.period_ms(sig, value)
    return Check(f"{label}: {sig} changes to {value} every {expect_ms:g} ms",
                 near(got, expect_ms, tol),
                 f"median {got:.3f} ms over {len(r.changes(sig, value))} changes",
                 gap)


def check_values(r: Result, t_ms: float, want: dict[str, Any], label: str,
                 gap: str = "") -> Check:
    """At t_ms each signal of want has its value."""
    got = {k: r.value_at(k, t_ms) for k in want}
    return Check(f"{label}: at {t_ms:g} ms " +
                 ", ".join(f"{k}={v}" for k, v in want.items()),
                 got == want, ", ".join(f"{k}={v}" for k, v in got.items()), gap)


def check_changes(r: Result, sig: str, at_least: int, label: str,
                  gap: str = "") -> Check:
    """A signal changed at least at_least times."""
    n = r.count(sig)
    return Check(f"{label}: {sig} changes at least {at_least} times",
                 n >= at_least, f"{n} changes", gap)


def check_text(r: Result, needle: str, label: str, gap: str = "",
               uart0: bool = False) -> Check:
    """The UART output contains needle."""
    text = r.uart0 if uart0 else r.uart
    return Check(f"{label}: UART shows {needle!r}", needle in text,
                 "found" if needle in text else
                 f"not found; last output {text[-160:]!r}", gap)


def check_can(r: Result, can_id: int, label: str, period_ms: float | None = None,
              at_least: int = 1, tol: float = 0.05, gap: str = "") -> Check:
    """Frames with can_id were received, optionally with a period."""
    times = [f["t_ms"] for f in r.can
             if f["dir"] == "rx" and int(f["id"], 16) == can_id]
    ok = len(times) >= at_least
    obs = f"{len(times)} frames"
    if period_ms and len(times) > 2:
        gaps = sorted(b - a for a, b in zip(times, times[1:]))
        med = gaps[len(gaps) // 2]
        ok = ok and near(med, period_ms, tol)
        obs += f", median period {med:.2f} ms"
    want = f" every {period_ms:g} ms" if period_ms else ""
    return Check(f"{label}: CAN 0x{can_id:X} received{want}", ok, obs, gap)


def check_frequency(r: Result, sig: str, expect_hz: float, label: str,
                    tol: float = 0.02, duty: float | None = None,
                    gap: str = "") -> Check:
    """A counted net toggles at expect_hz (and duty, if given)."""
    f = r.frequency_hz(sig)
    d = r.duty(sig)
    ok = near(f, expect_hz, tol) and (duty is None or abs(d - duty) < 0.03)
    want = f" at {duty:.0%} duty" if duty is not None else ""
    return Check(f"{label}: {sig} at {expect_hz:g} Hz{want}", ok,
                 f"{f:.1f} Hz, duty {d:.1%}", gap)


def data_dir() -> Path:
    """Where JSON records go."""
    return Path(os.environ.get("SIL_DATA_DIR", REPO / "docs" / "examples" / "data"))


def finish(test_file: str, meta: dict[str, Any], results: dict[str, Result],
           checks: list[Check]) -> int:
    """Print the verdict, write the JSON record and return the exit status.

    Args:
        test_file: ``__file__`` of the test module.
        meta: the report metadata of the test (title, peripherals, ...).
        results: the runs, by name.
        checks: the pass criteria and what was observed.
    """
    test_path = Path(test_file).resolve()
    rel = test_path.parent.relative_to(REPO / "test")
    errors = [f"{name}: {r.error}" for name, r in results.items() if r.error]
    passed = not errors and all(c.passed for c in checks)
    verdict = "PASS" if passed else "FAIL"
    for c in checks:
        mark = "ok  " if c.passed else "FAIL"
        print(f"{mark} {c.criterion}: {c.observed}")
    for e in errors:
        print(f"ERROR {e}")
    print(f"{verdict} {rel}")
    record = {"test": str(rel), "script": str(test_path.relative_to(REPO)),
              "verdict": verdict, "date": time.strftime("%Y-%m-%d"),
              "meta": meta, "checks": [c.to_json() for c in checks],
              "runs": {k: v.to_json() for k, v in results.items()}}
    out = data_dir() / (str(rel).replace("/", "__") + ".json")
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(record, indent=1, sort_keys=True) + "\n")
    # Implements: SRS091
    for name, result in results.items():
        stem = out.with_name(out.stem + ("" if name == "main" else f"__{name}"))
        export_run(result, stem)
    return EXIT_PASS if passed else EXIT_FAIL


def find_sil_bin() -> str | None:
    """The laboratory client, or None when it is not built."""
    env = os.environ.get("SIL_BIN")
    if env and Path(env).is_file():
        return env
    found = shutil.which("qemu-eabivle-sil")
    if found:
        return found
    for rel in ("target/release/qemu-eabivle-sil", "target/debug/qemu-eabivle-sil"):
        cand = REPO / rel
        if cand.is_file():
            return str(cand)
    return None


def _edge_value(edge: list[Any]) -> tuple[float, Any, int | None]:
    t_ms = float(edge[0])
    value = edge[1]
    uv = int(edge[2]) if len(edge) > 2 and edge[2] is not None else None
    return t_ms, value, uv


def events_from_result(result: Result) -> list[dict[str, Any]]:
    """OBSERVE-shaped records from a run's kept edges."""
    events: list[dict[str, Any]] = []
    seq = 0
    for sig, edges in result.edges.items():
        for edge in edges:
            t_ms, value, uv = _edge_value(edge)
            rec: dict[str, Any] = {
                "t": int(round(t_ms * MS)),
                "seq": seq,
                "id": sig,
                "value": str(value),
            }
            if uv is not None:
                rec["uv"] = uv
            events.append(rec)
            seq += 1
    events.sort(key=lambda e: (e["t"], e["seq"]))
    return events


def write_event_csv(path: Path, events: list[dict[str, Any]]) -> None:
    """One row per change, matching the client's event CSV."""
    with path.open("w", newline="") as fh:
        w = csv.writer(fh)
        w.writerow(["simulation_time_ns", "pin", "signal_type", "value", "unit"])
        for ev in events:
            if "uv" in ev:
                w.writerow([ev["t"], ev["id"], "analog", ev["uv"], "uV"])
            else:
                logic = {"high": "1", "1": "1", "on": "1",
                         "low": "0", "0": "0", "off": "0"}.get(str(ev["value"]),
                                                              ev["value"])
                w.writerow([ev["t"], ev["id"], "digital", logic, "logic"])


def _grid_interval_ns() -> int | None:
    raw = os.environ.get("SIL_INTERVAL_NS")
    if raw:
        return int(raw)
    hz = os.environ.get("SIL_SAMPLE_HZ")
    if hz:
        rate = float(hz)
        if rate > 0:
            return int(1_000_000_000 / rate)
    return None


def write_wide_csv(path: Path, events: list[dict[str, Any]], interval_ns: int) -> None:
    """Wide CSV on a uniform grid, holding the last value."""
    pins = sorted({ev["id"] for ev in events})
    if not events:
        path.write_text("simulation_time_ns\n")
        return
    t0 = min(ev["t"] for ev in events)
    t1 = max(ev["t"] for ev in events)
    state = {p: "" for p in pins}
    i = 0
    rows = ["simulation_time_ns," + ",".join(pins)]
    t = t0
    while True:
        while i < len(events) and events[i]["t"] <= t:
            ev = events[i]
            state[ev["id"]] = str(ev["uv"] if "uv" in ev else ev["value"])
            i += 1
        rows.append(str(t) + "," + ",".join(state[p] for p in pins))
        if t >= t1:
            break
        nxt = t + interval_ns
        if nxt == t:
            break
        t = nxt
    path.write_text("\n".join(rows) + "\n")


def export_run(result: Result, stem: Path) -> dict[str, str]:
    """Write event CSV, optional wide CSV, and HDF5 beside a JSON record.

    HDF5 is skipped with a named reason when the laboratory client is
    missing; the test verdict is unchanged.
    """
    events = events_from_result(result)
    csv_path = stem.with_suffix(".csv")
    interval = _grid_interval_ns()
    if interval:
        write_wide_csv(csv_path, events, interval)
    else:
        write_event_csv(csv_path, events)
    report = {"csv": str(csv_path)}
    client = find_sil_bin()
    h5_path = stem.with_suffix(".h5")
    if not client:
        reason = "HDF5 skipped: qemu-eabivle-sil is not built (SIL_BIN)"
        print(reason)
        report["h5"] = reason
        return report
    with tempfile.TemporaryDirectory(prefix="silrun-h5-") as tmp:
        jsonl = Path(tmp) / "run.jsonl"
        jsonl.write_text("".join(json.dumps(ev) + "\n" for ev in events))
        cmd = [client, "convert", str(jsonl), "--output", str(h5_path)]
        if os.environ.get("SIL_INTERVAL_NS"):
            cmd += ["--interval", f"{os.environ['SIL_INTERVAL_NS']}ns"]
        elif os.environ.get("SIL_SAMPLE_HZ"):
            cmd += ["--sample-rate", os.environ["SIL_SAMPLE_HZ"]]
        proc = subprocess.run(cmd, capture_output=True, text=True, check=False)
        if proc.returncode != 0:
            reason = f"HDF5 skipped: convert failed: {proc.stderr.strip()}"
            print(reason)
            report["h5"] = reason
            return report
    report["h5"] = str(h5_path)
    return report


def load_h5_stimulus(path: str | Path, mapping: dict[str, Any] | str | Path
                     ) -> list[dict[str, Any]]:
    """Load an HDF5 capture as Run steps for pin or POT inject.

    ``mapping`` is a dict with ``channels`` (source, pin, kind, unit) or a
    path to that YAML. Digital and raw values become ``drive``/``value``;
    analog volts become ``mv``. Times are milliseconds from the first sample.
    """
    path = Path(path)
    if not isinstance(mapping, dict):
        mapping = _load_map(Path(mapping))
    channels = mapping.get("channels") or []
    signals = _read_h5_signals(path)
    steps: list[dict[str, Any]] = []
    t0 = None
    for ch in channels:
        source = ch["source"]
        pin = ch["pin"]
        kind = ch.get("kind", "digital")
        unit = ch.get("unit", "V")
        sig = signals.get(source) or signals.get(source.replace(":", "_"))
        if sig is None:
            raise Skip(f"HDF5 has no signal {source}")
        for t_s, y in zip(sig["t"], sig["y"]):
            t_ns = int(round(float(t_s) * 1e9))
            if t0 is None or t_ns < t0:
                t0 = t_ns
            step: dict[str, Any] = {"t_ns": t_ns, "drive": pin}
            if kind == "analog":
                volts = float(y)
                if sig.get("unit") == "uV":
                    volts = volts / 1e6
                step["mode"] = "analog"
                if unit == "mV":
                    step["mv"] = volts * 1000.0
                elif unit == "uV":
                    step["mv"] = volts / 1000.0
                else:
                    step["mv"] = volts * 1000.0
            else:
                step["value"] = int(round(float(y)))
            steps.append(step)
    t0 = t0 or 0
    for step in steps:
        step["t_ms"] = (step.pop("t_ns") - t0) / 1e6
    steps.sort(key=lambda s: s["t_ms"])
    return steps


def _load_map(path: Path) -> dict[str, Any]:
    text = path.read_text()
    try:
        import yaml  # type: ignore
        data = yaml.safe_load(text)
        if isinstance(data, dict):
            return data
    except ImportError:
        pass
    raise Skip("PyYAML is missing; pass mapping as a dict")


def _read_h5_signals(path: Path) -> dict[str, dict[str, Any]]:
    try:
        import h5py  # type: ignore
    except ImportError:
        return _read_h5_via_cli(path)
    out: dict[str, dict[str, Any]] = {}
    with h5py.File(path, "r") as fh:
        group = fh["signals"]
        for name in group:
            g = group[name]
            ready = g.attrs.get("ready_name", name)
            if isinstance(ready, bytes):
                ready = ready.decode()
            rec = {
                "t": [float(x) for x in g["t"][:]],
                "y": [float(x) for x in g["y"][:]],
                "unit": (g.attrs.get("unit").decode()
                         if isinstance(g.attrs.get("unit"), bytes)
                         else g.attrs.get("unit", "")),
            }
            out[str(ready)] = rec
            out[str(name)] = rec
            if ":" in str(ready):
                out[str(ready).rsplit(":", 1)[-1]] = rec
    return out


def _read_h5_via_cli(path: Path) -> dict[str, dict[str, Any]]:
    client = find_sil_bin()
    if not client:
        raise Skip("h5py and qemu-eabivle-sil are both missing")
    with tempfile.TemporaryDirectory(prefix="silrun-h5r-") as tmp:
        jsonl = Path(tmp) / "run.jsonl"
        proc = subprocess.run(
            [client, "convert", str(path), "--output", str(jsonl)],
            capture_output=True, text=True, check=False)
        if proc.returncode != 0:
            raise Skip(f"cannot read {path}: {proc.stderr.strip()}")
        out: dict[str, dict[str, Any]] = {}
        for line in jsonl.read_text().splitlines():
            if not line.strip():
                continue
            ev = json.loads(line)
            name = ev.get("id") or ev.get("pin")
            rec = out.setdefault(name, {"t": [], "y": [], "unit": "logic"})
            t_ns = ev.get("t", ev.get("simulation_time_ns", 0))
            rec["t"].append(float(t_ns) / 1e9)
            if ev.get("uv") is not None:
                rec["y"].append(float(ev["uv"]))
                rec["unit"] = "uV"
            else:
                raw = str(ev.get("value"))
                if raw in ("high", "1", "on"):
                    rec["y"].append(1.0)
                elif raw in ("low", "0", "off"):
                    rec["y"].append(0.0)
                else:
                    rec["y"].append(float(raw))
                    rec["unit"] = "raw"
            if name and ":" in name:
                out[name.rsplit(":", 1)[-1]] = rec
            if name:
                out[name.replace(":", "_")] = rec
        return out


def main(body: Callable[[], int]) -> None:
    """Run a test body, turning :class:`Skip` into exit status 77."""
    try:
        sys.exit(body())
    except Skip as why:
        print(f"SKIP {why}")
        sys.exit(EXIT_SKIP)
