# Capabilities

State of the **client** at this revision. Status words:

- **Implemented**: the code exists.
- **Verified**: a passing automated test covers it (`unit` = `make check` /
  `check-*`; `check-sil` = QEMU smoke test).
- **Reference-validated**: checked against governing documentation.
- **Hardware-correlated**: compared with measurements on a real board.

No capability is reference-validated or hardware-correlated yet.
See [gaps.md](gaps.md) for open work and QEMU-side blockers.

## CLI commands

Global options: `--socket` (default `/tmp/sil.sock`) and `--qmp`.

| Command | Implemented | Verified | Notes |
| --- | --- | --- | --- |
| `info` | yes | check-sil | `HELLO` → `READY` |
| `pin list/get/set/release/set-many/watch` | yes | check-sil / unit | Inventory from READY only |
| `analog set/get` | yes | unit | Outside `io_mv` refused by QEMU |
| `fault inject` | yes | unit | Virtual-time `--at` / `--duration` |
| `capture` | yes | unit | Lockstep or free; format by extension |
| `generate pulse/pwm/sine/ramp/noise` | yes | unit | Timed DRIVE / WAVE / seeded noise; no host sleep |
| `convert` | yes | unit | JSONL/`.qsi` → CSV/VCD/Sigrok/… |
| `decode` / `measure` / `trigger` | yes | unit | I2C/SPI/UART/PWM/CAN analyzers |
| `test run/validate` | yes | unit / e2e | Scenario v2; wall/hil need HIL |
| `replay` | yes | unit / e2e | CSV/JSONL/VCD/`.qsi` plant |
| `i2c transfer/fault` | yes | unit + fake bridge | HAL `SilI2c` lockstep bit-bang |
| `spi transfer/fault` | yes | unit + fake bridge | HAL `SilSpi` lockstep bit-bang |
| `can encode/bridge` | yes | unit | SocketCAN path; Linux only for bridge |
| `qmp status/reset/cont/quit` | yes | check-sil | Lifecycle only |

## Crates

| Crate | Role |
| --- | --- |
| `qsi-protocol` | Wire codec |
| `qsi-client` | Async socket client; expands `EDGE_BATCH` |
| `qsi-signal` | Waveform expansion / WAVE preference |
| `qsi-capture` | Record, export, decode, measure, trigger |
| `qsi-test` | Scenario v2, replay, plant, JUnit |
| `qsi-can` | Pin-level CAN encoder / SocketCAN bridge |
| `qsi-hal` | Backend-independent lab HAL |
| `qsi-backend-sil` | HAL on the QEMU SIL socket (`SilI2c`, `SilSpi`) |
| `qemu-sil` | CLI binary `qemu-eabivle-sil` |

## Scenario assertions (`qsi-test`)

`digital_state`, edge counts, PWM duty/frequency, `analog_range`, and
related checks are implemented. Scenario v2 supports parameters, RNG,
requires/skip, and `i2c` / `spi` stimuli that play a bus transaction as
timed drives (target replies are checked through capture and assertions).

## Capture formats

JSONL, CSV, VCD, native `.qsi`, Sigrok `.sr`, PCAP (CAN). Implemented;
external-tool validation (PulseView/GTKWave) not claimed.

## Known limits

- Host I2C/SPI **register/SPI devices** attach and serve controller
  transfers; routed-transaction fidelity (pad mux to an on-SoC I2C
  module) is still missing on some paths — see [gaps.md](gaps.md).
- HIL / `timebase: wall|hil` parse but refuse to run (Phase 15 deferred).
- QEMU FlexPWM pad output, LINFlexD/FlexCAN mux, MPC5748G, VLE
  `check-sil`, and bridge migration hardening are on the e200 fork
  (`e200-vle-mpc5744p`); remaining SoC gaps are listed in [gaps.md](gaps.md).
