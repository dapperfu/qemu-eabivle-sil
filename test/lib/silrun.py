#!/usr/bin/env python3
"""Run one DEVKIT-MPC5744P example image in e200-sim and record what it does.

The shared runner behind every ``test/<category>/<Example>/`` test. It
boots the image on the DEVKIT-MPC5744P board and records, in virtual time:

- the changes of every pad and LED, read after each quantum;
- the text on the UART pin PD9 (LINFlexD_1, the UART of the examples) and
  on PB2 (LINFlexD_0), decoded from the edges as a receiver does;
- the CAN frames on FlexCAN_0's bus, when the test asks for them;
- what the simulator says on its standard error.

A test module builds a :class:`Run`, calls :meth:`Run.execute`, checks
the :class:`Result`, and hands both to :func:`finish`, which prints the
verdict, writes the JSON record and returns the exit status.

The runner needs only Python 3 and an ``e200-sim``. The simulator runs in
strict mode: an access to something that is not modelled stops the run and
fails the test. Guest memory is never read or written: stimuli go through
board parts, pads and the CAN bus.

Exit status: 0 pass, 1 fail, 77 skipped (a dependency is missing).

Environment:
    E200_SIM      e200-sim binary; default: ``e200-sim`` on PATH, else the
                  release build of an ``e200-rs`` checkout beside this repo
    EXAMPLES_DIR  the examples checkout; default
                  ``third-party/DEVKIT-MPC5744P-Examples`` of this repo
    SIL_DATA_DIR  where JSON records go; default ``docs/examples/data``
    SIL_MAP_HASH  configuration hash the board must have (``info`` prints
                  it); default: not checked
    SIL_SAMPLE_HZ sample rate for wide CSV and HDF5; unset keeps native times
    SIL_INTERVAL_NS resampling interval in nanoseconds; overrides SIL_SAMPLE_HZ
    SIL_BIN       qemu-eabivle-sil binary used to write HDF5; default: PATH
                  or ``target/release/qemu-eabivle-sil``

Reference: plans/20261231_135615_e200-rs-backend.md, T09
"""

from __future__ import annotations

import base64
import csv
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Callable

MS = 1_000_000
PS_PER_MS = 1_000_000_000
EXIT_PASS, EXIT_FAIL, EXIT_SKIP = 0, 1, 77

REPO = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO / "python"))
from qemu_sil.client import (  # noqa: E402  pylint: disable=wrong-import-position
    ServeError, SimClient, configuration_hash)

BOARD = "DEVKIT-MPC5744P"
BAUD = 19200
UART_TX, UART_RX = "PD9", "PD12"
LIN_TX, LIN_RX = "PB2", "PB3"
CAN_NETWORK = "CAN0"
# The names the signals had before the board description of e200-sim.
OLD_NAMES = {"led:D7-red": "led:LED_RED", "led:D7-green": "led:LED_GREEN",
             "led:D7-blue": "led:LED_BLUE", "net:PB_SW1": "net:SW1",
             "net:PB_SW2": "net:SW2", "net:ADC1_AN6": "net:RV1"}
# Full scale of a potentiometer value, and the top of RV1 with J19 at 1-2.
RAW_MAX, RAW_TOP_UV = 4095, 3_300_000


def signal(name: str) -> str:
    """The present name of a signal, given it or the earlier one."""
    return OLD_NAMES.get(name, name)


class Skip(Exception):
    """A dependency of the test is missing; nothing was tested."""


# Implements: SRS122
def find_sim() -> str:
    """The simulator: $E200_SIM, else one on PATH or in a sibling checkout."""
    env = os.environ.get("E200_SIM")
    if env:
        if not os.access(env, os.X_OK):
            raise Skip(f"E200_SIM={env} is not an executable file")
        return env
    found = shutil.which("e200-sim")
    if found:
        return found
    beside = REPO.parent / "e200-rs" / "target" / "release" / "e200-sim"
    if os.access(beside, os.X_OK):
        return str(beside)
    raise Skip("no e200-sim: set E200_SIM, or build e200-rs with "
               "cargo build --release")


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


def sim_version(sim: str) -> str:
    """The first line of ``e200-sim --version``."""
    out = subprocess.run([sim, "--version"], capture_output=True, text=True,
                         check=False).stdout
    return out.splitlines()[0] if out else "unknown"


def sha256(path: Path) -> str:
    """The SHA-256 of a file, hex."""
    return hashlib.sha256(path.read_bytes()).hexdigest()


# Purpose: Read the text of a UART from the edges of its pin.
# Rationale: The simulator models the pin, so the wire is what is judged:
#   a wrong bit rate garbles the text as it does on the board.
# Assumptions: 8 data bits, no parity, least significant bit first. The line
#   counts as idle until it was high once, because a pad is High-Z before
#   the firmware configures it.
# Implements: SRS127
def decode_uart(edges: list[tuple[int, str]], baud: int, end_ps: int) -> bytes:
    """The characters that end before ``end_ps``; a character without a
    stop bit is dropped."""
    bit = 1_000_000_000_000 / baud
    out = bytearray()
    level, armed, free, i = 1, False, 0.0, 0

    def level_at(t: float) -> int:
        nonlocal level, i
        while i < len(edges) and edges[i][0] <= t:
            level = 0 if edges[i][1] == "low" else 1
            i += 1
        return level

    n = 0
    while n < len(edges):
        t, state = edges[n]
        n += 1
        armed = armed or state == "high"
        if state != "low" or not armed or t < free or t + 9.5 * bit > end_ps:
            continue
        bits = [level_at(t + (k + 0.5) * bit) for k in range(10)]
        if bits[0] == 0 and bits[9] == 1:
            out.append(sum(b << k for k, b in enumerate(bits[1:9])))
        free = t + 9.5 * bit
    return bytes(out)


def uart_points(text: str, start_ps: int, baud: int) -> list[tuple[int, str]]:
    """The level changes that send ``text`` from ``start_ps`` on."""
    bit = 1_000_000_000_000 / baud
    points, t = [], float(start_ps)
    for byte in text.encode("latin-1"):
        for b in [0, *((byte >> k) & 1 for k in range(8)), 1]:
            points.append((round(t), "high" if b else "low"))
            t += bit
    return points


def announced(log: Path, timeout: float = 30.0) -> str:
    """The address that the simulator says in its log it listens at."""
    deadline = time.monotonic() + timeout
    while True:
        text = log.read_text(encoding="utf-8", errors="replace")
        found = re.search(r"^serve: (tcp|unix) (.+)\n", text, re.M)
        if found:
            return f"{found[1]}:{found[2]}"
        if time.monotonic() > deadline:
            raise ServeError(f"the simulator does not listen: {text.strip()}")
        time.sleep(0.02)


class Session(SimClient):
    """The simulator session of one run."""

    def __init__(self, address: str, timeout: float = 120.0) -> None:
        super().__init__(address, timeout, source="silrun")
        self.hello()

    def pads(self, device: str = "dut") -> dict[str, list[str]]:
        """The endpoint of each pad, with the signals it reports. The
        LEDs of the board light when their pad is low."""
        parts: dict[str, str] = {}
        ends = [e for e in self.description["endpoints"]
                if e.get("pad") and e["name"].startswith(device + ".")]
        for e in ends:
            short = e["name"].partition(".")[2]
            if short != e["pad"] and "-" not in short:
                parts[e["pad"]] = short
        table: dict[str, list[str]] = {}
        for e in ends:
            if e["name"] != f"{device}.{e['pad']}":
                continue
            name = parts.get(e["pad"], e["pad"])
            table[e["name"]] = [f"net:{name}"]
            if name.startswith("LED_"):
                table[e["name"]].append(f"led:{name}")
        return table

    def points(self, endpoint: str, points: list[tuple[int, str]]) -> None:
        """Schedule level changes, split at the limit of the simulator."""
        limit = int(self.server["limits"]["max_points"])
        for i in range(0, len(points), limit):
            track = {"endpoint": endpoint,
                     "points": [{"at": str(t), "drive": {"state": s}}
                                for t, s in points[i:i + limit]]}
            self.request("WAVE", source=self.source, tracks=[track])

    def stimulus(self, step: dict[str, Any]) -> None:
        """Apply one drive step: digital value, raw value or millivolts."""
        name = signal(step["drive"])
        end = self.resolve(name)
        if step.get("mode") == "analog":
            self.drive(name, uv=round(step["mv"] * 1000))
        elif end.endswith(".RV1"):
            self.drive(name, uv=round(step["value"] * RAW_TOP_UV / RAW_MAX))
        else:
            self.drive(name, str(step["value"]))

    def wave(self, step: dict[str, Any]) -> None:
        """Start a square wave on a pin: period_ns, high_ns, count."""
        period, high = step["period_ns"] * 1000, step["high_ns"] * 1000
        self.points(self.resolve(signal(step["wave"])),
                    [p for k in range(step["count"])
                     for p in ((self.now_ps + k * period, "high"),
                               (self.now_ps + k * period + high, "low"))])


@dataclass
class Result:
    """What one run recorded."""

    command: list[str]
    sim: str
    sim_version: str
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
    peer_uart: str = ""

    def frequency_hz(self, sig: str) -> float:
        """Mean frequency of a counted net between its first and last
        rising edge."""
        c = self.counts.get(signal(sig))
        if not c or c["window_ns"] <= 0:
            return 0.0
        return c["rising"] * 1e9 / c["window_ns"]

    def duty(self, sig: str) -> float:
        """Fraction of time a counted net was high while it toggled."""
        c = self.counts.get(signal(sig))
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
        return [e[0] for e in self.edges.get(signal(sig), [])
                if value is None or e[1] == value]

    def value_at(self, sig: str, t_ms: float, default: Any = None) -> Any:
        """The value a signal last changed to at or before t_ms."""
        val = default
        for t, v in self.edges.get(signal(sig), []):
            if t > t_ms:
                break
            val = v
        return val

    def count(self, sig: str) -> int:
        """How many changes a signal had, including those not kept."""
        return self.edge_counts.get(signal(sig), 0)

    def period_ms(self, sig: str, value: Any) -> float:
        """Median time between changes of a signal to one value."""
        times = self.changes(sig, value)
        gaps = sorted(b - a for a, b in zip(times, times[1:]))
        return gaps[len(gaps) // 2] if gaps else 0.0

    def log_lines(self, needle: str) -> list[str]:
        """Lines the simulator wrote that contain a string."""
        return [line for line in self.log if needle in line]

    def to_json(self) -> dict[str, Any]:
        """The record, for the report."""
        return {
            "command": " ".join(self.command), "sim": self.sim,
            "sim_version": self.sim_version, "elf": self.elf,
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
    """Collapse repeated log lines into 'Nx text', most frequent first."""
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
    """One run of an example image.

    Attributes:
        example: path under ``examples/``, e.g. ``basics/Hello_World``.
        ms: virtual time to run, in milliseconds.
        steps: stimulus, a list of ``{"t_ms": T, "drive": ID, "value": V}``,
            ``{"t_ms": T, "drive": ID, "mode": "analog", "mv": MV}``,
            ``{"t_ms": T, "wave": ID, "period_ns": P, "high_ns": H,
            "count": N}`` (a square wave in virtual time) or
            ``{"t_ms": T, "can": [ID, "hexdata"]}`` or
            ``{"t_ms": T, "key": "text"}`` (bytes typed on LINFlexD_1).
        count: nets that are counted (edges, period, time high) and not
            kept edge by edge; for MHz signals.
        uart_header: J175 at 3-5+4-6: LINFlexD_1 on a header UART adapter,
            where typed keys arrive. As delivered, LINFlexD_1 is on the LIN
            transceiver and hears its own output.
        can: record the frames of FlexCAN_0's bus.
        wires: nets that jumper wires make, lists of pin names.
        lin_peer: example that runs on a second board, with LINFlexD_0 of
            both on one LIN bus. Its UART text is ``Result.peer_uart``.
        baud: bit rate of LINFlexD_1.
        extra: extra arguments of ``e200-sim serve``.
        quantum_ms: how far each step runs.
        wall_limit_s: give up after this much wall time.
    """

    example: str
    ms: int = 3000
    steps: list[dict[str, Any]] = field(default_factory=list)
    can: bool = False
    wires: list[list[str]] = field(default_factory=list)
    lin_peer: str = ""
    baud: int = BAUD
    extra: list[str] = field(default_factory=list)
    quantum_ms: int = 1
    wall_limit_s: float = 900.0
    uart_header: bool = False
    count: list[str] = field(default_factory=list)
    on_step: Callable[["Run", Session, float], None] | None = None

    def command(self, sim: str, elf: Path, d: Path) -> list[str]:
        """The command line of the simulator for this run."""
        # A Unix socket is private to the user. Windows has none in Python.
        where = ["--unix", str(d / "sil")] if os.name == "posix" else [
            "--tcp", "127.0.0.1:0"]
        listen = [*where, "--once"]
        if self.lin_peer:
            return [sim, "serve", *listen, *self.extra]
        jumpers = ["--jumper", "J175=3-5,4-6"] if self.uart_header else []
        return [sim, "serve", str(elf), "--board", BOARD, *jumpers, *listen,
                *self.extra]

    def execute(self) -> Result:
        """Boot the image, apply the stimulus for ``ms``, collect the record."""
        sim = find_sim()
        elf = example_elf(self.example)
        steps = sorted(self.steps, key=lambda s: s["t_ms"])
        with tempfile.TemporaryDirectory(prefix="silrun-") as tmp:
            d = Path(tmp)
            cmd = self.command(sim, elf, d)
            res = Result(command=cmd, sim=sim, sim_version=sim_version(sim),
                         elf=str(elf.relative_to(examples_dir())),
                         elf_sha256=sha256(elf), ms=self.ms, stimulus=steps)
            with open(d / "stderr.txt", "wb") as err:
                proc = subprocess.Popen(cmd, stdout=err, stderr=err)
                try:
                    self._drive(d, res, list(steps))
                except Exception as exc:  # pylint: disable=broad-except
                    res.error = f"{type(exc).__name__}: {exc}"
                finally:
                    proc.kill()
                    proc.wait()
            res.log = (d / "stderr.txt").read_text(errors="replace").splitlines()
        return res

    # Purpose: Two boards on one LIN bus in one simulation.
    # Rationale: One clock for both makes the run repeatable.
    def _two_boards(self, session: Session) -> None:
        dut = {"name": "dut", "device": "MPC5744P", "revision": "2",
               "package": "MPC5744P-LQFP144", "board": "DEVKIT-MPC5744P-rev-E1"}
        session.request("CONFIGURE", config={
            "devices": [dut, {**dut, "name": "peer"}],
            "fidelity": "functional", "strict": True})
        for device, rel in (("dut", self.example), ("peer", self.lin_peer)):
            image = base64.b64encode(example_elf(rel).read_bytes()).decode("ascii")
            session.request("LOAD", device=device, boot="boot_header", file=image)

    # Purpose: Give LINFlexD_1 what the board has at its pins.
    # Rationale: The simulator has no LIN transceiver. As delivered (J175 at
    #   1-3+2-4) the transceiver returns every sent bit, and some examples
    #   take that as the key they wait for.
    def _uart_wiring(self, session: Session) -> None:
        for device in ("dut", "peer") if self.lin_peer else ("dut",):
            tx, rx = f"{device}.{UART_TX}", f"{device}.{UART_RX}"
            if self.uart_header:
                session.apply(rx, {"state": "high"})
            else:
                session.request("CONNECT", net=f"{device}_lin1", endpoints=[tx, rx])

    def _drive(self, d: Path, res: Result, steps: list[dict[str, Any]]) -> None:
        session = Session(announced(d / "stderr.txt"))
        try:
            if self.lin_peer:
                self._two_boards(session)
            describe = session.describe()
            want = os.environ.get("SIL_MAP_HASH")
            if want and configuration_hash(describe) != want:
                raise ServeError(f"the board has configuration hash "
                                 f"{configuration_hash(describe)}, not {want}")
            for i, pins in enumerate(self.wires):
                session.request("CONNECT", net=f"wire{i}",
                                endpoints=[session.resolve(p) for p in pins])
            pads = session.pads()
            if self.lin_peer:
                pads.update({f"peer.{p}": [] for p in (UART_TX, LIN_TX)})
            res.inventory = len(pads)
            recorder = Recorder(res, pads, {signal(s) for s in self.count})
            self._uart_wiring(session)
            session.record(list(pads))
            try:
                self._run(session, res, recorder, steps)
            finally:
                recorder.finish(self.baud, session.now_ps)
        finally:
            session.close()

    def _run(self, session: Session, res: Result, recorder: "Recorder",
             steps: list[dict[str, Any]]) -> None:
        end = self.ms * PS_PER_MS
        wall0 = time.monotonic()
        cursor = 0
        bus = LinBus(session) if self.lin_peer else None
        while session.now_ps < end:
            now_ms = session.now_ps / PS_PER_MS
            while steps and steps[0]["t_ms"] <= now_ms:
                self._apply(session, steps.pop(0), res)
            if self.on_step:
                self.on_step(self, session, now_ms)
            until = min(session.now_ps + self.quantum_ms * PS_PER_MS, end)
            try:
                if bus:
                    bus.run_until(until, recorder)
                else:
                    session.run_until(until)
            finally:
                recorder.add(session.edges())
                if self.can:
                    cursor = self._frames(session, res, cursor)
            if time.monotonic() - wall0 > self.wall_limit_s:
                res.error = (f"wall-clock limit {self.wall_limit_s:.0f} s "
                             f"at {session.now_ps / PS_PER_MS:.0f} ms virtual")
                break
        res.wall_s = round(time.monotonic() - wall0, 2)

    def _apply(self, session: Session, s: dict[str, Any], res: Result) -> None:
        """Apply one step of the stimulus."""
        if "drive" in s:
            session.stimulus(s)
        elif "wave" in s:
            session.wave(s)
        elif "key" in s:
            session.points(f"dut.{UART_RX}",
                           uart_points(s["key"], session.now_ps, self.baud))
        elif "can" in s:
            cid, data = s["can"]
            session.request("CAN_SEND", network=f"dut.{CAN_NETWORK}", id=cid,
                            data=data)
            res.can.append({"t_ms": round(session.now_ps / PS_PER_MS, 3),
                            "dir": "tx", "id": f"0x{cid:x}", "data": data})

    @staticmethod
    def _frames(session: Session, res: Result, cursor: int) -> int:
        """Add the frames that the device sent since ``cursor``."""
        got = session.request("CAN_RECEIVE", network=f"dut.{CAN_NETWORK}",
                              cursor=str(cursor))
        if int(got["lost"]):
            raise ServeError(f"the simulator dropped {got['lost']} CAN frames")
        for f in got["frames"]:
            if f["source"].startswith("dut"):
                res.can.append({"t_ms": round(int(f["time"]) / PS_PER_MS, 3),
                                "dir": "rx", "id": f"0x{f['id']:x}",
                                "data": f["data"]})
        return int(got["next"])


# Purpose: Join LINFlexD_0 of two boards as two LIN transceivers do.
# Rationale: The simulator has no transceiver. The bus is low when either
#   board sends low, and both hear it, their own bits included.
# Constraints: A change reaches the receive pins at the next step, up to
#   LIN_STEP_PS later. A bit at 10.4 kbit/s takes 96 us.
LIN_STEP_PS = 5_000_000


class LinBus:
    """The bus between ``dut`` and ``peer``."""

    def __init__(self, session: Session) -> None:
        self.session = session
        self.tx = {"dut": "high", "peer": "high"}
        self.level = ""
        self._set("high")

    def _set(self, level: str) -> None:
        if level != self.level:
            self.level = level
            for device in self.tx:
                self.session.apply(f"{device}.{LIN_RX}", {"state": level})

    def run_until(self, until_ps: int, recorder: "Recorder") -> None:
        """Advance, carrying the bus along."""
        while self.session.now_ps < until_ps:
            self.session.run_until(min(self.session.now_ps + LIN_STEP_PS, until_ps))
            edges = list(self.session.edges())
            for e in edges:
                device, _, pad = e["endpoint"].partition(".")
                if pad == LIN_TX:
                    self.tx[device] = e["state"]
            recorder.add(edges)
            self._set("low" if "low" in self.tx.values() else "high")


# Purpose: Turn the edges of the pads into the record of a run.
class Recorder:
    """Edges by signal, the totals of counted nets and the UART lines."""

    def __init__(self, res: Result, pads: dict[str, list[str]],
                 counted: set[str]) -> None:
        self.res = res
        self.pads = pads
        self.counted = counted
        self.lines: dict[str, list[tuple[int, str]]] = {
            end: [] for end in pads if end.endswith((UART_TX, LIN_TX))}
        self.high_since: dict[str, int] = {}

    def add(self, edges: Any) -> None:
        """Add the edges of one quantum."""
        for e in edges:
            t, state = int(e["time"]), e["state"]
            if e["endpoint"] in self.lines:
                self.lines[e["endpoint"]].append((t, state))
            for sig in self.pads[e["endpoint"]]:
                if sig in self.counted:
                    self._count(sig, t, state)
                    continue
                value = state
                if sig.startswith("led:"):
                    value = {"low": "on", "high": "off"}.get(state, state)
                self._keep(sig, t, value, e.get("microvolts"))

    def finish(self, baud: int, end_ps: int) -> None:
        """Decode the text of the UARTs."""
        def text(end: str) -> bytes:
            return decode_uart(self.lines.get(end, []), baud, end_ps)
        self.res.serial1 = text(f"dut.{UART_TX}")
        self.res.serial0 = text(f"dut.{LIN_TX}")
        self.res.peer_uart = text(f"peer.{UART_TX}").decode("latin-1")
        for c in self.res.counts.values():
            c.pop("_width", None)

    def _keep(self, sig: str, t: int, value: str, uv: str | None) -> None:
        res = self.res
        res.edge_counts[sig] = res.edge_counts.get(sig, 0) + 1
        kept = res.edges.setdefault(sig, [])
        if len(kept) < EDGE_KEEP:
            row: list[Any] = [round(t / PS_PER_MS, 6), value]
            if uv is not None:
                row.append(int(uv))
            kept.append(row)

    def _count(self, sig: str, t: int, state: str) -> None:
        """Fold one edge into the totals of its net. The window runs from
        the first rising edge to the last."""
        c = self.res.counts.setdefault(sig, {
            "edges": 0, "rising": 0, "high_ns": 0, "window_ns": 0,
            "period_ns_min": 0, "period_ns_max": 0})
        c["edges"] += 1
        if state == "high":
            if sig in self.high_since:
                last, width = self.high_since[sig], c.pop("_width", 0)
                period = (t - last) / 1000
                c["rising"] += 1
                c["high_ns"] += width / 1000
                c["window_ns"] += period
                c["period_ns_min"] = min(c["period_ns_min"] or period, period)
                c["period_ns_max"] = max(c["period_ns_max"], period)
            self.high_since[sig] = t
        elif sig in self.high_since and "_width" not in c:
            c["_width"] = t - self.high_since[sig]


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
