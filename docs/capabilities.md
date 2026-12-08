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
Binary name: `qemu-eabivle-sil` (also built as `target/release/qemu-eabivle-sil`).

| Command | Implemented | Verified | Notes |
| --- | --- | --- | --- |
| `info` | yes | check-sil | `HELLO` → `READY` summary |
| `pin list` | yes | check-sil; unit (inventory resolve) | Pads, connectors, nets, parts from `READY` |
| `pin get` | yes | check-sil (rejection of unknown names) | |
| `pin set`, `pin release` | yes | manual | Released when the process exits (`on_disconnect release`) |
| `pin set-many` | yes | manual | Applies several drives on one connection |
| `pin watch` | yes | no | `--seconds` is host wall-clock time (UI watchdog only) |
| `analog set`, `analog get` | yes | manual (`get`) | QEMU refuses voltages outside the I/O supply (3.3 V on DEVKIT-MPC5744P) |
| `fault inject` | yes | unit (`plan_fault` virtual offsets) | `--at` / `--duration` are virtual-time offsets; no host sleep for the fault |
| `capture` | yes | unit (duty measurement) | `--lockstep` or free mode; format follows output extension; `EDGE_BATCH` expanded |
| `generate pwm`, `sine`, `ramp`, `pulse` | yes | unit (PWM / pulse planning) | Timed `DRIVE`s or compact `WAVE`; virtual time only |
| `convert` | yes | no | JSONL or `.qsi` → CSV, VCD, JSONL, `.qsi`, Sigrok `.sr` |
| `decode`, `measure`, `trigger` | yes | unit (analyzers / measure) | Offline I2C/SPI/UART/PWM decode and edge stats |
| `replay` | yes | unit / e2e (fake bridge) | CSV/JSONL/VCD/`.qsi` → nets in lockstep; `wall`/`hil` refused |
| `test run` | yes | e2e (fake bridge) | YAML v1 migrated + v2; `timebase: simulation` only; JUnit |
| `can encode`, `can bridge` | yes | unit | Pin-level Classic CAN; separate from `canbusN` |
| `qmp status`, `reset`, `cont`, `quit` | yes | check-sil (`status`, `quit`) | Lifecycle only |
| `i2c` / `spi` lab commands | partial | unit (bit-bang backend) | HAL bit-bang + decode; programmable devices and CLI in progress |

## Laboratory HAL

| Piece | Implemented | Verified | Notes |
| --- | --- | --- | --- |
| `qsi-hal` traits | yes | unit | Digital, analog, PWM, I2C, SPI, capabilities, fidelity |
| `qsi-backend-sil` | yes | unit / integration | SIL socket backend; I2C/SPI bit-bang; device models partial |
| HIL backend | no | — | `timebase: wall` / `hil` refused; traits reserved for later |
| CLI routed through HAL | partial | — | Unifying; older path still uses `qsi-client` directly |

## Scenario assertions (`qsi-test`)

`digital_state`, `rising_edge`, `falling_edge`, `edge_count`,
`pwm_duty` (alias `duty_cycle`), `frequency` (alias `frequency_range`),
`analog_range`. Implemented; covered by runner e2e on a fake bridge.

Plant co-simulation API (`Plant`) and trace replay are implemented as
library APIs; HIL backends are not.

## Capture formats (`qsi-capture`)

JSONL, CSV (one row per event, or fixed-interval wide rows with
`--interval`), VCD, native `.qsi` (a JSON header followed by JSONL),
and Sigrok `.sr`. Sigrok export resamples onto a grid. It warns when
transitions share a sample bin, which loses data. Formats are implemented
but not yet validated with external tools such as PulseView or GTKWave.

## Known issues

- `examples/analog_control.yaml` historically drove 4.0 V above the
  board's 3.3 V I/O supply; fix voltages and assert PWM when capability
  allows.
- Hardware timer PWM at pads (`PWM_CONFIG`) is still listed unsupported
  by the QEMU bridge until FlexPWM/eTimer pad output is modelled.
- Physical HIL is out of scope for the current SIL-only completion plan.
- Requirements UIDs are specified in StrictDoc; code `Implements` /
  `Verifies` comments are being added.

## Planned / in progress

| Item | Plan phase |
| --- | --- |
| CLI fully on HAL; I2C/SPI device CLI | 2, 4–6 |
| Seeded noise waveform | 9 |
| QEMU FlexPWM pad output; mux enforcement | 10 |
| Phase 18 `check-gpio` / `check-i2c` / … targets | 18 |
| DEVKIT-MPC5748G SIL | 11 |
| Physical HIL backend | 15 (deferred) |
