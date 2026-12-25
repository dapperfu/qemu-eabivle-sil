# SIL tools for the pytest suite

## Answers locked in

- Cover all four tools and all 17 items.
- Item 2: `qemu-eabivle-sil serve` keeps one bridge session and accepts JSON-RPC from many clients.
- `--hold` is opt-in; default remains release on exit.
- `generate` in free mode schedules relative to current virtual time.
- Capture: digital 0/1 plus a separate µV column; contention in its own column.
- Jumpers live in the QEMU bridge.
- Add a Python binding (talks to serve or the bridge).
- Accept both `J1-4` and `J1-04`.
- Runtime speed is a QMP command, exposed by the CLI.

The pytest harness and `plans/20261224_222741_sil-pytest-suite-and-report.md` are not in this workspace. Implementation of this plan is the tool changes only.

## What exists today

The QEMU SIL chardev accepts **one** harness connection ([`hw/misc/e200_sil.c`](/projects/qemu/qemu-powerpc-e200-eabi/hw/misc/e200_sil.c) `CHR_EVENT_OPENED`). Disconnect defaults to `on_disconnect=release`; `hold` already exists on the bridge and on CLI [`TimingArgs`](crates/qemu-sil/src/cli.rs) for `generate` and `fault` only.

[`pin set` / `analog set`](crates/qemu-sil/src/main.rs) open a free session with no `--hold`, so levels drop when the process exits. A second client then hits `timed out waiting for the harness`.

`generate` has `pwm|pulse|sine|ramp|noise` only. Free-mode submit stamps later steps with absolute `t`; if the machine has moved, QEMU returns `late`.

Capture CSV uses `pin_name()` (pad, e.g. `PF12`) and writes any OBSERVE with `uv` as `signal_type=analog`. JSONL already has `id`. READY already lists connectors (`J1-2`); `J1-02` is not accepted. `pin get` is JSON; `info`, `pin list`, `measure pin` are text.

Other trees: GUI [`/projects/qemu/DEVKIT-MPC5744P-SIL`](/projects/qemu/DEVKIT-MPC5744P-SIL) always starts QEMU. Periscope is [`/projects/lldb-gui-rs`](/projects/lldb-gui-rs). XCP client is [`/projects/xcp-tools-rs`](/projects/xcp-tools-rs).

```mermaid
flowchart LR
  tests[pytest_harness]
  serve[sil_serve]
  cli[qemu_eabivle_sil]
  qemu[qemu_system_e200]
  gui[devkit_GUI]
  peri[periscope]
  xcp[xcp_client]
  tests --> serve
  tests --> cli
  cli --> qemu
  serve --> qemu
  gui --> qemu
  peri --> qemu
  xcp --> qemu
```

## Implementation order

Save this plan as `plans/<YYYYMMDD_HHMMSS>_sil-tools-pytest-suite-gaps.md` and commit that file alone before any product edit. Then StrictDoc requirements (next UIDs after SSS044 / SRS091 / STD091), then code. One atomic commit per file unless an atomicity exception applies.

### Priority 1

1. **Hold and release-all** in this repo: `--hold` on `pin set`, `pin set-many`, `analog set`, `replay`; `pin release --all`. HELLO `on_disconnect=hold` as generate already does. Default stays release.

2. **`serve` daemon**: one HELLO to QEMU; Unix JSON-RPC (`drive`, `get`, `capture`, `release`, `time`, `run`). CLI `--via SERVE_SOCK` so existing commands can share the held session. Document that QEMU still has one chardev client; serve is the multiplexer.

3. **`generate drive`**: `T:PIN=V` args and the same lines on stdin; lockstep optional; free mode uses current virtual time.

4. **Jumpers in QEMU**: protocol `WIRE` add/list/rm with optional `--delay`; CLI `wire add|list|rm`. Copy pad A level onto pad B in virtual time.

5. **Generate `late`**: rebase free-mode schedules to the bridge time at submit ([`Client::submit`](crates/qsi-client/src/client.rs)).

### Priority 2

6. Capture CSV/JSONL: add `id` (READY id) beside `pin`; keep pad in `pin`.
7. Resolve `J1-04` and `J1-4` to the same READY connector.
8. Global `--json` for `info`, `pin list`, `measure pin`, and other text commands.
9. Document CSV/JSONL schema in [`docs/protocol.html`](docs/protocol.html); digital pads as `digital` 0/1; `uv` column; `contention` column/event.
10. `time` prints `simulation_time_ns`; `run --for 10s [--lockstep]`.
11. Python package talking JSON-RPC to `serve` (and optionally the raw bridge).
12. `uart send|recv --tx PAD --rx PAD --baud B [--loopback]`.
13. QEMU QMP speed (`max` / multiplier); CLI `speed`; print wall vs virtual time at end of `run`/`capture`.
14. `fault types` and list kinds in `fault inject --help` (`stuck_low`, `stuck_high`, `short_gnd`, `short_supply`, `open`, `contention`, `analog_out_of_range`).

### Priority 3 (other repos)

15. DEVKIT GUI: `[sim] attach = "<sil.sock>"` plus QMP path; window title `devkit-sil: <elf>`.
16. Periscope: `--connect host:port` and `--screenshots` without the Connect dialog.
17. xcp-client headless `[[read]]` by name/address and GET_STATUS in the log.

## Verification

- This repo: `make check`, `make check-replay`; unit tests for hold HELLO, generate drive parse, J-alias, CSV schema, `--json`.
- Live: `make check-sil` when `QEMU_BIN` is present: hold survives CLI exit; serve allows get during hold; generate pwm without lockstep does not `late`; wire loopback GPIO.
- GUI/periscope/xcp: smoke the new flags; no claim of certification.

## Out of scope

- Changing FreeRTOS XCP demo firmware (`counter`/`adc_raw` staying 0).
- Making `sil-strict` work without `--map-hash`.
- qemu-harness multi-controller capture.

## Repos

- [`/projects/qemu/qemu-eabivle-sil`](/projects/qemu/qemu-eabivle-sil): items 1-3, 5-12, 14, CLI for 4 and 13, Python binding.
- [`/projects/qemu/qemu-powerpc-e200-eabi`](/projects/qemu/qemu-powerpc-e200-eabi): WIRE, QMP speed.
- [`/projects/qemu/DEVKIT-MPC5744P-SIL`](/projects/qemu/DEVKIT-MPC5744P-SIL): attach mode and window title.
- [`/projects/lldb-gui-rs`](/projects/lldb-gui-rs): `--connect` / `--screenshots`.
- [`/projects/xcp-tools-rs`](/projects/xcp-tools-rs): headless read and status.

## TODOs

- [x] Save the approved plan under plans/ and commit that file alone before implementation
- [ ] Add StrictDoc requirements for hold, serve, generate drive, wire, capture schema, time/run, uart, speed, and GUI/XCP items; validate and generate HTML
- [ ] Add --hold to pin/analog/replay and pin release --all
- [ ] Implement qemu-eabivle-sil serve JSON-RPC multiplexer and CLI --via
- [ ] Add generate drive from args/stdin and rebase free-mode schedules to current virtual time
- [ ] Add QEMU WIRE jumper protocol and CLI wire add/list/rm
- [ ] Capture id column and digital schema, J1-04 aliases, --json, time/run, uart, fault types, QMP speed
- [ ] Add Python binding to serve JSON-RPC
- [ ] DEVKIT GUI attach mode, periscope --connect/--screenshots, xcp-client headless read/status
- [ ] Update docs and run make check, check-replay, and check-sil if QEMU_BIN is present
