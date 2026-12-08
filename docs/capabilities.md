# Capabilities

This page records the state of the client at this revision. The status
words follow plan Phase 0, and each one is a separate claim:

- **Implemented**: the code exists.
- **Verified**: a passing automated test covers it. `unit` is
  `make check`; `check-sil` is the QEMU smoke test in
  [building.md](building.md#make-check-sil).
- **Reference-validated**: checked against governing documentation.
- **Hardware-correlated**: compared with measurements on a real board.

No capability is reference-validated or hardware-correlated yet.
"Manual" means that someone ran it by hand against QEMU, and no test
repeats it.

## CLI commands

Global options: `--socket` (default `/tmp/sil.sock`) and `--qmp`.

| Command | Implemented | Verified | Notes |
| --- | --- | --- | --- |
| `info` | yes | check-sil | `HELLO` → `READY` summary |
| `pin list` | yes | check-sil; unit (inventory resolve) | Pads, connectors, nets, parts from `READY` |
| `pin get` | yes | check-sil (rejection of unknown names) | |
| `pin set`, `pin release` | yes | manual | Released when the process exits (`on_disconnect release`) |
| `pin set-many` | yes | manual | Applies several drives on one connection |
| `pin watch` | yes | no | `--seconds` is host wall-clock time, not virtual time |
| `analog set`, `analog get` | yes | manual (`get`) | QEMU refuses voltages outside the I/O supply (3.3 V on DEVKIT-MPC5744P) |
| `fault inject` | partial | unit (request encoding) | `--duration` uses a host sleep, and `--at` is taken as absolute virtual time (handoff item 7) |
| `capture` | yes | unit (duty measurement) | `--lockstep` or free mode; the format follows the output file's extension |
| `generate pwm`, `sine`, `ramp` | yes | unit (PWM edge expansion) | Timed `DRIVE`s, or compact `WAVE` beyond the 4096-entry queue |
| `generate pulse` | partial | no | Host sleep between the high and low drives, and `--delay` is ignored (handoff item 6) |
| `convert` | yes | no | JSONL or `.qsi` → CSV, VCD, JSONL, `.qsi`, Sigrok `.sr` |
| `test run` | partial | no | YAML version 1, `timebase: simulation` only (handoff item 8) |
| `qmp status`, `reset`, `cont`, `quit` | yes | check-sil (`status`, `quit`) | Lifecycle only |

## Scenario assertions (`qsi-test`)

`digital_state`, `rising_edge`, `falling_edge`, `edge_count`,
`pwm_duty` (alias `duty_cycle`), `frequency` (alias `frequency_range`),
`analog_range`. All are implemented. None is verified by an automated
test.

## Capture formats (`qsi-capture`)

JSONL, CSV (one row per event, or fixed-interval wide rows with
`--interval`), VCD, native `.qsi` (a JSON header followed by JSONL),
and Sigrok `.sr`. Sigrok export resamples onto a grid. It warns when
transitions share a sample bin, which loses data. Formats are implemented
but not validated with external tools such as PulseView or GTKWave.

## Known issues

- `EDGE_BATCH` is not expanded into edges. `qsi-client` returns it as
  `Event::Other`, so batch-mode lockstep captures lose those edges
  (handoff item 5).
- The overflow error in `qemu-sil` still says "QEMU has no WAVE yet".
  QEMU has implemented `WAVE` since `76697269af`, so the message is stale
  (handoff item 4).
- `examples/analog_control.yaml` drives 4.0 V, which is above the
  board's 3.3 V I/O supply. QEMU refuses the request
  (`4000000 uV is outside 0 to 3300000 uV`), and `test run` fails. The
  scenario also never asserts its `PWM_OUTPUT` alias (handoff item 8).
- `crates/qsi-client/src/client.rs` does not pass `cargo fmt --check` at
  this revision, so `make fmt` fails until that file is formatted.

## Planned

These are not implemented. Each is listed with its plan phase:
the laboratory HAL with SIL and HIL backends (2, 15), I2C and SPI
physical and transaction access (4-6), trace replay and plant
co-simulation (14), reset, snapshot and migration (16), and the Phase 18
`check-*` targets other than `check-sil`.
