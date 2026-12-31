# qemu-eabivle-sil

`qemu-eabivle-sil` is a host-side laboratory client for software-in-the-loop
(SIL) testing on `e200-sim`, the simulator of [e200-rs](https://github.com/dapperfu/e200-rs).
It treats a simulated NXP DEVKIT-MPC5744P like bench equipment. You can
list the board's pins, drive and sample nets, inject faults, generate
stimuli, capture signals and run YAML test scenarios. The simulator runs the
firmware ELF you would flash to the board.

The client speaks the simulator's SIL protocol, version 1, over a Unix
socket. It never reads or writes guest memory or registers: stimuli go
through the board and the MCU pads, as a fixture would. Pin names come only
from the board description that the simulator sends.

`qemu-harness` extends the same stack to several simulators: a YAML
netlist wires controllers together (digital/analog nets, SocketCAN), with
fixed-step or free-running coordination. See
[docs/harness.html](docs/harness.html).

Until 2026-12-31 the backend was a QEMU fork. The names of the repository and
of the binaries are from that time. [Moving from
QEMU](docs/compatibility.html#moving-from-qemu) lists what changed.


## Sister projects

| Repository | Role | Docs |
|---|---|---|
| [e200-rs](https://github.com/dapperfu/e200-rs) | The simulator that drives the stack: e200z4/VLE, MPC5744P, the DEVKIT board, the SIL protocol | [protocol](https://github.com/dapperfu/e200-rs/blob/main/docs/protocol.md) |
| **qemu-eabivle-sil** (this repo) | Abstract HIL in software: CAN, ADC, GPIO, PIT, PWM, UART/LIN; benchmarks the stack by running all of the Examples | [site](https://dapperfu.github.io/qemu-eabivle-sil/) |
| [DEVKIT-MPC5744P-SIL](https://github.com/dapperfu/DEVKIT-MPC5744P-SIL) | Rust board GUI: pot slider, 2 buttons, 3 LEDs, SocketCAN with a candump-style view. Made for the former QEMU bridge | [site](https://dapperfu.github.io/DEVKIT-MPC5744P-SIL/) |

## Purpose: software-in-the-loop for embedded firmware

Software-in-the-loop (SIL) testing runs the production firmware against a
simulated plant and simulated I/O, so behaviour can be checked before (and
alongside) bench or hardware-in-the-loop (HIL) testing. Most SIL setups
recompile the application for the host and stub the drivers. This project
takes a different route:

- **Same binary.** The simulator executes the ELF you would flash to the MPC5744P.
  Startup code, pad muxing, peripheral drivers, interrupts and the
  scheduler all run as they would on the part.
- **Black-box access, like a fixture.** The harness drives and samples
  board nets and MCU pads. It never writes guest memory or registers, so a
  test that passes here makes no assumption a bench fixture could not
  also make. That keeps tests portable to HIL later.
- **Deterministic virtual time.** In lockstep (`--lockstep`,
  `timebase: simulation`) the harness steps the machine in fixed quanta.
  Stimuli, faults and captures land at exact virtual times, and a run
  repeats bit for bit. This suits CI regression and fault-injection
  campaigns.
- **CI output.** Scenarios produce JUnit XML and captures (VCD, CSV,
  JSONL, `.qsi`, Sigrok) that GTKWave or PulseView can open.

SIL here is a checkout instrument, not a substitute for silicon. Results
inherit the simulator's limits: ideal drivers, assumed logic
thresholds, an ideal ADC and no rise or fall times. See
[docs/fidelity.html](docs/fidelity.html) before using a SIL result as
evidence, and correlate timing-critical results on hardware.

## How-to: SIL testing the MPC5744P, peripheral by peripheral

This walk-through uses the NXP DEVKIT-MPC5744P as modelled by [e200-rs](https://github.com/dapperfu/e200-rs).
Pin names below come from that board (for example `net:SW1`, `led:LED_RED`,
`pad:PA4`, `J1-4`). `pin list` prints the names of your simulator, which are
the only authority.

### 1. Start the simulator

```bash
e200-sim serve firmware.elf --board DEVKIT-MPC5744P --unix /tmp/sil.sock
```

On Windows, listen on a local port with `--tcp 127.0.0.1:5744`. The client's
default there is `--socket tcp:127.0.0.1:5744`.

Add `--can dut.CAN0=vcan0` to join a CAN controller to a host interface.

```bash
alias sil='target/release/qemu-eabivle-sil --socket /tmp/sil.sock'
sil info          # board, session, map hash, features
sil pin list      # pads, connectors, nets and parts
```

### 2. Test each peripheral

| MPC5744P peripheral | How to test it in SIL |
| --- | --- |
| SIUL2 (GPIO, pad mux) | `pin set/get/watch`, `capture`, scenario `digital` assertions |
| SAR ADC (potentiometer `RV1`) | `analog set`, `generate sine/ramp/noise`, `replay` |
| PIT, STM | Indirectly: timing of the outputs they pace (`measure pin`, `pwm` assertions) |
| FlexPWM, eTimer | `capture` + `decode pwm` / `measure pin` |
| SWT (watchdog) | Starve it from firmware; observe the reset through pins and `sim status` |
| INTC / external interrupts | Edges driven with `generate pulse` / `pin set`, latency with `measure latency` |
| LINFlexD (UART / LIN) | `capture` + `decode uart`; `uart send` drives the RX pad |
| FlexCAN | `e200-sim serve --can`, then `candump` + `decode can` |
| DSPI | `capture` + `decode spi`; `spi transfer` drives the bus from the host |
| I2C (no such module; bit-banged) | `decode i2c`, `i2c transfer` |

The status of each client command is in
[docs/capabilities.html](docs/capabilities.html), open work in
[docs/gaps.html](docs/gaps.html), and what the simulator models of each module
in [docs/peripherals/](docs/peripherals/index.html).

#### GPIO inputs and outputs (SIUL2)

Press a button and check that the firmware reacts on an LED:

```bash
sil pin set net:SW1 high
sil pin get led:LED_RED
sil pin watch led:LED_RED led:LED_GREEN --seconds 2
```

A command releases its drives when it exits. To hold a stimulus while
checking a response, use one command: `pin set-many`, `generate`,
`capture` or a scenario. [examples/gpio_loopback.yaml](examples/gpio_loopback.yaml)
drives `J1-4` and asserts that `J1-2` follows it, at seeded random times.

```bash
sil test run examples/gpio_loopback.yaml --junit gpio.xml
```

#### Analog inputs (SAR ADC)

Set the potentiometer net and check the firmware's response. Keep
voltages within the 3.3 V I/O supply. Values outside it are refused.

```bash
sil analog set net:RV1 2.5V
sil generate ramp net:RV1 --from 0V --to 3.3V --duration 100ms --lockstep
sil generate noise net:RV1 --offset 1.65V --amplitude 0.1V \
    --duration 200ms --seed 7 --lockstep
```

[examples/analog_control.yaml](examples/analog_control.yaml) steps
`RV1` through 1.0 V, 2.5 V and 3.0 V and asserts the duty of the LED
PWM that the firmware derives from the ADC code. For a recorded plant
trace, `replay` plays a CSV, JSONL, VCD or `.qsi` file onto nets in
lockstep (see [examples/replay/](examples/replay/)).

#### Timers and PWM outputs (PIT, FlexPWM)

The harness cannot set timer registers. It measures what the timers
produce at the pins. Capture, then measure offline:

```bash
sil capture --pins net:LED_GREEN,pad:PC12 --duration 500ms \
    --output pwm.vcd --lockstep
target/release/qemu-eabivle-sil measure pin --pin pad:PC12 pwm.vcd
target/release/qemu-eabivle-sil decode pwm --pin pad:PC12 --active-low pwm.vcd
```

In a scenario, the `pwm` assertion checks duty and frequency inside a
window. [examples/gpio_blink.yaml](examples/gpio_blink.yaml) checks the
FreeRTOS tick-driven blink rates this way. FlexPWM output edges reach the
pads in virtual time.

#### Interrupt latency

Drive an edge on an input, capture input and output in the same
lockstep run, and measure how long the firmware takes to respond. The
loopback scenario already records both pins to `gpio_loopback.jsonl`:

```bash
sil test run examples/gpio_loopback.yaml --out-dir artifacts/
target/release/qemu-eabivle-sil measure latency \
    --stimulus J1-4:rising --response J1-2:rising artifacts/gpio_loopback.jsonl
```

Virtual-time latency shows ordering and relative cost. It is not a
cycle-accurate measurement of the silicon.

#### Watchdog (SWT)

Firmware that enables the SWT and then stops servicing it should reset. Make
the firmware stall (for example with a held input or a fault), then check for
the firmware's start-up signature on its pins (a scenario `setup` with
`wait_until`). `sim status` shows the state of the device.

#### UART (LINFlexD)

The UART is on the pads. Capture the TX pad and decode it, and drive the RX
pad with `uart send`:

```bash
sil capture --pins pad:PD9 --duration 100ms --output uart.jsonl --lockstep
target/release/qemu-eabivle-sil decode uart --help
```

#### CAN (FlexCAN)

The simulator carries CAN as frames. Join a controller to a host interface when
you start it, and use the usual tools there:

```bash
e200-sim serve firmware.elf --board DEVKIT-MPC5744P --unix /tmp/sil.sock --can dut.CAN0=vcan0
candump -l vcan0
target/release/qemu-eabivle-sil decode can candump-*.log --pcap can.pcap
```

A run with a live interface is not repeatable. `--can-record` and
`--can-replay` of `e200-sim` make it so. `can bridge` codes CAN on two pads for
firmware that bit-bangs it; FlexCAN frames are not on the pads. See
[docs/can-encoder.html](docs/can-encoder.html).

On Windows both paths use the interfaces of vcan-rs, so `vcand` and
`vcan-gateway` must be running. `vcanctl send vcan0 123#DEADBEEF` and
`vcanctl dump vcan0` stand in for `cansend` and `candump`.

#### SPI (DSPI)

Capture and decode the bus, or inject a line fault during a transfer:

```bash
target/release/qemu-eabivle-sil decode spi --sclk <net> --mosi <net> \
    --miso <net> --cs <net> --mode 1 --bits 16 spi.vcd
sil spi fault --sck <net> --mosi <net> --miso <net> --cs <net> \
    --kind miso-stuck-high --duration 5ms
```

`spi transfer` acts as a host-side controller on the same nets, for
testing firmware that acts as an SPI target.

#### I2C (bit-banged)

The MPC5744P has no I2C module, so I2C on this board is GPIO bit-banging.
Decode captures with `decode i2c --scl <net> --sda <net> --timing standard`
and inject faults with `i2c fault --kind sda-stuck-low`. `i2c transfer` is a
host-side controller for firmware that acts as an I2C target.

### 3. Inject faults

Every net or pad accepts a scheduled fault, released after a virtual
duration:

```bash
sil fault inject J1-4 --type stuck_high --at 10ms --duration 20ms --lockstep
sil fault inject pad:PA4 --type open --at 70ms --duration 20ms --lockstep
```

[examples/fault_injection.yaml](examples/fault_injection.yaml) shows
stuck and open faults and the assertions that check the firmware's
reaction. Bus-specific faults are under `i2c fault` and `spi fault`.

### 4. Put it in CI

Write a scenario per requirement: `requires` (pins and capabilities),
`stimuli` at virtual times, `capture`, and `assertions` in time windows.
Run them headless and collect JUnit:

```bash
sil test run my_scenario.yaml --junit results.xml --out-dir artifacts/
```

A scenario whose pins or capabilities are missing is skipped
(`on_missing: skip`), not failed. This lets the same file run against a
model that does not yet cover a peripheral.

## Protocol authority

The wire protocol is defined in [e200-rs](https://github.com/dapperfu/e200-rs),
in [`docs/protocol.md`](https://github.com/dapperfu/e200-rs/blob/c6587749390f79b8f04b73c652a6d8c667915d4e/docs/protocol.md).
[docs/protocol.html](docs/protocol.html) summarises the parts the client uses.
[docs/compatibility.html](docs/compatibility.html) lists the revisions it has
been checked against.

## Quick start

Requirements: Rust 1.83 or later with Cargo, GNU make, and an `e200-sim` built
from [e200-rs](https://github.com/dapperfu/e200-rs) (which may ask for a newer Rust).

```bash
git clone https://github.com/dapperfu/e200-rs
(cd e200-rs && cargo build --release)   # simulator -> target/release/e200-sim

git clone https://github.com/dapperfu/qemu-eabivle-sil
cd qemu-eabivle-sil
make            # release CLI -> target/release/qemu-eabivle-sil
make check      # unit tests
```

Start the simulator:

```bash
e200-sim serve firmware.elf --board DEVKIT-MPC5744P --unix /tmp/sil.sock
```

Then drive it from the host:

```bash
target/release/qemu-eabivle-sil --socket /tmp/sil.sock info
target/release/qemu-eabivle-sil --socket /tmp/sil.sock pin list
target/release/qemu-eabivle-sil --socket /tmp/sil.sock pin get net:SW1
target/release/qemu-eabivle-sil --socket /tmp/sil.sock \
    capture --pins led:LED_RED,led:LED_GREEN --duration 2s \
    --output run.vcd --lockstep
target/release/qemu-eabivle-sil --socket tcp:127.0.0.1:5744 \
    test run my_scenario.yaml --junit results.xml
```

`examples/analog_control.yaml` shows the scenario format. Keep analog
stimuli within the board I/O supply (3.3 V on DEVKIT-MPC5744P). See
[docs/capabilities.html](docs/capabilities.html#known-limits).

Drives made by one `qemu-eabivle-sil` process are released when that process
exits, unless it has `--hold`. To hold a stimulus while checking a response,
use a single command (`pin set-many`, `generate`, `capture`, `test run`).

`make check-sil E200_SIM=/path/to/e200-sim` runs an automated smoke
test against the real simulator (see [docs/building.html](docs/building.html)).

## Documentation

Published site (GitHub Pages):
[https://dapperfu.github.io/qemu-eabivle-sil/](https://dapperfu.github.io/qemu-eabivle-sil/)

| Document | Contents |
| --- | --- |
| [docs/index.html](docs/index.html) | What qemu-sil is and what it aims to do |
| [docs/what-it-supports.html](docs/what-it-supports.html) | Boards, lab actions, formats, and stack |
| [docs/status.html](docs/status.html) | Where the client stands today |
| [docs/getting-started.html](docs/getting-started.html) | Short path to a first SIL session |
| [docs/usecases/duty-cycle.html](docs/usecases/duty-cycle.html) | Measure a signal's duty cycle with a real firmware |
| [docs/usecases/](docs/usecases/index.html) | Use cases |
| [docs/gaps.html](docs/gaps.html) | Open gaps |
| [docs/architecture.html](docs/architecture.html) | The two repositories, the crates, and the data path |
| [docs/building.html](docs/building.html) | Building, make targets and path overrides, using the client from another tree |
| [docs/compatibility.html](docs/compatibility.html) | Simulator revisions, protocol version, moving from QEMU |
| [docs/capabilities.html](docs/capabilities.html) | Status of each CLI command: implemented, verified, partial, planned |
| [docs/fidelity.html](docs/fidelity.html) | Model limits that results inherit |
| [docs/protocol.html](docs/protocol.html) | The protocol as the client uses it |
| [docs/development.html](docs/development.html) | Commit rules, CI, licensing |
| [CHANGELOG.md](CHANGELOG.md) | Changes |
| [HANDOFF.md](HANDOFF.md) | Handoff notes and the open-item list (items 1-19) |
| [plans/qemu-sil-development-plan.html](plans/qemu-sil-development-plan.html) | Development plan, Phases 0-20 |

## License

GPL-2.0-or-later. See [LICENSE](LICENSE) and
[docs/development.html](docs/development.html#license) for its provenance.

## Logos

<p>
<a href="docs/logos/QEMU%20Virtualization%20Loop%20Icon-2.png"><img src="docs/logos/QEMU%20Virtualization%20Loop%20Icon-2.png" alt="QEMU Virtualization Loop Icon" width="128" height="128"></a>
<a href="docs/logos/QEMU%20Chip-to-Socket%20Icon-3.png"><img src="docs/logos/QEMU%20Chip-to-Socket%20Icon-3.png" alt="QEMU Chip-to-Socket Icon" width="128" height="128"></a>
<a href="docs/logos/Q%20Circuit%20Bird%20Tech%20Logo-4.png"><img src="docs/logos/Q%20Circuit%20Bird%20Tech%20Logo-4.png" alt="Q Circuit Bird Tech Logo" width="128" height="128"></a>
<a href="docs/logos/QEMU%20Microcontroller%20Test%20Loop-5.png"><img src="docs/logos/QEMU%20Microcontroller%20Test%20Loop-5.png" alt="QEMU Microcontroller Test Loop" width="128" height="128"></a>
<a href="docs/logos/QEMU%20Chip%20Simulation%20Loop%20Emblem-6.png"><img src="docs/logos/QEMU%20Chip%20Simulation%20Loop%20Emblem-6.png" alt="QEMU Chip Simulation Loop Emblem" width="128" height="128"></a>
</p>
