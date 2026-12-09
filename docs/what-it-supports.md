# What it supports

Plain-language view of what qemu-sil covers today. For per-command status
(implemented, verified, partial, planned), see [Capabilities](capabilities.md).

## Target

| Item | Support |
| --- | --- |
| Board | NXP DEVKIT-MPC5744P (emulated in the e200 QEMU fork) |
| Firmware under test | The same ELF you would flash to the part |
| Next board | DEVKIT-MPC5748G SIL — planned |
| Physical HIL backend | Reserved in the HAL; not in scope for the current SIL-only work |

## Laboratory actions

| Area | What you can do |
| --- | --- |
| Discovery | List pads, connectors, nets, and parts from the emulator inventory |
| Digital I/O | Get, set, release, set many pins; watch edges |
| Analog I/O | Set and get voltages within the board I/O supply (3.3 V on DEVKIT-MPC5744P) |
| Faults | Inject faults on a virtual-time schedule |
| Stimuli | PWM, sine, ramp, pulse (and related waveforms) in virtual time |
| Capture | Record selected nets; lockstep or free-running |
| Scenarios | YAML test scenarios with assertions; JUnit output for CI |
| Offline analysis | Decode (I2C / SPI / UART / PWM), measure, trigger on captured traces |
| Replay | Drive nets from recorded traces in lockstep |
| CAN (pin-level) | Encode Classic CAN and bridge at TX/RX pad levels (separate from QEMU `canbusN`) |
| Lifecycle | QMP status, reset, continue, quit |

I2C and SPI laboratory commands are partial (HAL bit-bang and decode in place;
programmable devices and full CLI still in progress).

## Capture and export formats

JSONL, CSV, VCD, native `.qsi`, and Sigrok `.sr`.

## Scenario assertions

Digital state, rising and falling edges, edge count, PWM duty, frequency, and
analog range — suitable for automated SIL checks in CI.

## Stack

| Piece | Where it lives |
| --- | --- |
| SIL bridge, board nets, protocol authority | [e200 QEMU fork](https://github.com/dapperfu/qemu/tree/e200-vle-mpc5744p) |
| Rust laboratory client (`qemu-eabivle-sil` and crates) | [this repository](https://github.com/dapperfu/qemu-eabivle-sil) |

The only runtime link between them is the protocol on a Unix socket. See
[Architecture](architecture.md) and [Protocol](protocol.md).

## Honest limits

SIL results inherit the electrical and peripheral models in QEMU: ideal drivers,
approximate thresholds, and peripherals that are not yet fully modelled at the
pads (for example hardware timer PWM output). Treat SIL as a checkout instrument
with known model limits — documented in [Fidelity](fidelity.md) — not as a
substitute for every silicon measurement.
