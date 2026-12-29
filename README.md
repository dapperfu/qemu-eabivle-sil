# qemu-eabivle-sil

`qemu-sil` is a host-side laboratory client for the e200
software-in-the-loop (SIL) bridge in the
[e200 QEMU fork](https://github.com/dapperfu/qemu-powerpc-e200-eabi/tree/e200-vle-v3).
It treats an emulated NXP DEVKIT-MPC5744P like bench equipment. You can
list the board's pins, drive and sample nets, inject faults, generate
stimuli, capture signals and run YAML test scenarios. QEMU runs the
firmware ELF you would flash to the board.

The client talks JSON Lines protocol version 2 to the bridge over a Unix
socket. It never reads or writes guest memory or registers: stimuli go
through the board nets and the MCU pads, as a fixture would. Pin names
come only from the `READY` inventory that QEMU sends. There is no pin
database in this repository. QMP is used for machine lifecycle only.

`qemu-harness` extends the same stack to multiple QEMU instances: a YAML
netlist wires controllers together (digital/analog nets, SocketCAN), with
fixed-step or free-running coordination. See
[docs/harness.html](docs/harness.html).

This is fork-adjacent laboratory software. It is not part of upstream QEMU
and must not be submitted there.


## Sister projects

| Repository | Role | Docs |
|---|---|---|
| [qemu-powerpc-e200-eabi](https://github.com/dapperfu/qemu-powerpc-e200-eabi) | The emulator that drives the stack: e200z4/VLE, `devkit-mpc5744p`, SIL bridge, FlexCAN bound to SocketCAN | [site](https://dapperfu.github.io/qemu-powerpc-e200-eabi/) |
| **qemu-eabivle-sil** (this repo) | Abstract HIL in software: CAN, ADC, GPIO, PIT, PWM, UART/LIN; benchmarks the stack by running all of the Examples | [site](https://dapperfu.github.io/qemu-eabivle-sil/) |
| [DEVKIT-MPC5744P-SIL](https://github.com/dapperfu/DEVKIT-MPC5744P-SIL) | Rust board GUI: pot slider, 2 buttons, 3 LEDs, SocketCAN with a candump-style view | [site](https://dapperfu.github.io/DEVKIT-MPC5744P-SIL/) |

## Purpose: software-in-the-loop for embedded firmware

Software-in-the-loop (SIL) testing runs the production firmware against a
simulated plant and simulated I/O, so behaviour can be checked before (and
alongside) bench or hardware-in-the-loop (HIL) testing. Most SIL setups
recompile the application for the host and stub the drivers. This project
takes a different route:

- **Same binary.** QEMU executes the ELF you would flash to the MPC5744P.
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
inherit the QEMU models' limits: ideal drivers, approximate logic
thresholds, an ideal ADC and no rise or fall times. See
[docs/fidelity.html](docs/fidelity.html) before using a SIL result as
evidence, and correlate timing-critical results on hardware.

## How-to: SIL testing the MPC5744P, peripheral by peripheral

This walk-through uses the NXP DEVKIT-MPC5744P as modelled by the
[e200 QEMU fork](https://github.com/dapperfu/qemu-powerpc-e200-eabi/tree/e200-vle-v3)
(`-M devkit-mpc5744p`). Pin names below come from that board's netlist
(for example `net:PB_SW1`, `net:LED_RED`, `pad:PA4`, `J1-4`). Always
check the names your build reports with `pin list`, because the inventory
in `READY` is the only authority.

### 1. Boot the firmware with the bridge

```bash
qemu-system-e200 \
  -M devkit-mpc5744p,sil=tcp:127.0.0.1:5744,canbus0=vcan0 \
  -qmp tcp:127.0.0.1:5746,server=on,wait=off \
  -serial file:uart.log \
  -icount shift=4,sleep=off \
  -display none -kernel firmware.elf
```

`-icount` gives QEMU a virtual clock that the harness can step. `-serial`
and `canbus0` carry UART and CAN data, which travel on QEMU's own backends
and not on the SIL socket (see below).

```bash
alias sil='target/release/qemu-eabivle-sil --socket tcp:127.0.0.1:5744'
sil info          # machine, SoC, capabilities, unsupported messages
sil pin list      # pads, connectors, nets and parts from READY
```

### 2. Test each peripheral

The table states what can be tested from outside the chip today. "Pads"
means the peripheral's pins appear as levels the harness can drive or
observe.

| MPC5744P peripheral | QEMU model | How to test it in SIL |
| --- | --- | --- |
| SIUL2 (GPIO, pad mux) | Modelled, pads on board nets | `pin set/get/watch`, `capture`, scenario `digital` assertions |
| SAR ADC_1 (pot RV1 on `ADC1_AN6`) | Modelled, ideal converter | `analog set`, `generate sine/ramp/noise`, `replay` |
| ADC_0, ADC_2, ADC_3, CTU | Unimplemented slots | Not testable yet |
| PIT | Modelled | Indirectly: timing of the outputs it paces (`measure pin`, `pwm` assertions) |
| FlexPWM_0/1 | Modelled, outputs reach pads | `capture` + `decode pwm` / `measure pin`; harness cannot configure it (`PWM_CONFIG` is refused) |
| eTimer, STM, FCCU, CRC, DMA | Unimplemented slots | Not testable yet |
| SWT (watchdog) | Modelled | Starve it from firmware, observe the reset through pins and `qmp status` |
| INTC / external interrupts | Modelled | Edges driven with `generate pulse` / `pin set`, latency with `measure latency` |
| LINFlexD (UART / LIN) | Modelled, data on `-serial` | Read the serial backend; pads read `periph` |
| FlexCAN | Modelled, frames on `canbusN` | `candump vcan0` + `decode can`, or pin-level `can bridge` |
| DSPI | Modelled | Attach an `e200-lab-spi` device on board nets, or drive the bus from the host with `spi transfer` |
| I2C | The MPC5744P has no I2C module | Bit-banged GPIO buses against an `e200-lab-i2c` target, or `i2c transfer` from the host |

The status of each client command is in
[docs/capabilities.html](docs/capabilities.html). Open QEMU gaps are in
[docs/gaps.html](docs/gaps.html). What the QEMU model does for each
MPC5744P module is in [docs/peripherals/](docs/peripherals/index.html).

#### GPIO inputs and outputs (SIUL2)

Press a button and check that the firmware reacts on an LED:

```bash
sil pin set net:PB_SW1 high
sil pin get net:LED_RED
sil pin watch net:LED_RED net:LED_GREEN --seconds 2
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
voltages within the 3.3 V I/O supply. QEMU refuses values outside it.

```bash
sil analog set net:ADC1_AN6 2.5V
sil generate ramp net:ADC1_AN6 --from 0V --to 3.3V --duration 100ms --lockstep
sil generate noise net:ADC1_AN6 --offset 1.65V --amplitude 0.1V \
    --duration 200ms --seed 7 --lockstep
```

[examples/analog_control.yaml](examples/analog_control.yaml) steps
`ADC1_AN6` through 1.0 V, 2.5 V and 3.0 V and asserts the duty of the LED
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
pads in virtual time. Its input capture, DMA and CTU triggers are not
modelled.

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

The boot code in the QEMU model stops the SWT with the same register
writes a program would use. Firmware that enables it and then stops
servicing it should reset. Make the firmware stall (for example with a
held input or a fault), then check for the reset with `qmp status` and
for the firmware's start-up signature on its pins (a scenario `setup`
with `wait_until`).

#### UART (LINFlexD)

UART bytes travel on QEMU's `-serial` backend, not on the SIL socket. The
pads of a peripheral-owned pin read `periph`. Check console output from
the serial backend (`-serial file:uart.log`, `-serial stdio`, or a socket),
alongside a pin-level scenario. `decode uart` decodes a captured line from
a GPIO bit-banged UART.

#### CAN (FlexCAN)

There are two paths:

1. **Frame level** (`-M ...,canbus0=vcan0`): QEMU hands whole frames to
   the FlexCAN model. Send with `cansend vcan0 123#DEADBEEF`, log with
   `candump -l vcan0`, then decode:

   ```bash
   target/release/qemu-eabivle-sil decode can candump-*.log --pcap can.pcap
   ```

2. **Pin level** (`can bridge`): the client codes frames as bit streams on
   the controller's TX and RX pads, in lockstep. Use it to test pad mux
   and bit timing as well as message buffers. Do not use both paths on the
   same controller at once. See [docs/can-encoder.html](docs/can-encoder.html).

   ```bash
   sil can bridge --tx PB0 --rx PB1 --interface vcan0 --bitrate 500k
   ```

On Windows both paths use the interfaces of vcan-rs, so `vcand` and
`vcan-gateway` must be running. `vcanctl send vcan0 123#DEADBEEF` and
`vcanctl dump vcan0` stand in for `cansend` and `candump`.

#### SPI (DSPI)

Attach a programmable SPI peripheral to the board nets when QEMU starts,
so the firmware's DSPI talks to it through the routed pads:

```text
-device e200-lab-spi,sck=<net>,mosi=<net>,miso=<net>,cs=<net>,mode=1,bits=16,regs=0x00=0x1234/0x0000
```

Then capture and decode the bus, or inject a line fault during a
transfer:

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
Attach a target with `-device e200-lab-i2c,sda=<net>,scl=<net>,address=0x48,...`.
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
target/release/qemu-eabivle-sil --qmp tcp:127.0.0.1:5746 qmp quit
```

A scenario whose pins or capabilities are missing is skipped
(`on_missing: skip`), not failed. This lets the same file run against a
model that does not yet cover a peripheral.

## Protocol authority

The wire protocol is defined in the QEMU fork, in
[`docs/system/ppc/e200-sil.rst` at commit a68ac77cbb](https://github.com/dapperfu/qemu-powerpc-e200-eabi/blob/a68ac77cbb204632378cef2e5157a70c08fe256a/docs/system/ppc/e200-sil.rst).
[docs/protocol.html](docs/protocol.html) summarises the parts the client uses.
[docs/compatibility.html](docs/compatibility.html) lists the QEMU commits it
has been checked against.

## Quick start

Requirements: Rust 1.83 or later with Cargo, and GNU make. To run against
QEMU, you also need a `qemu-system-e200` (`--target-list=e200-softmmu`) built from the fork's
`e200-vle-mpc5744p` branch (see [docs/building.html](docs/building.html)).

```bash
git clone https://github.com/dapperfu/qemu-eabivle-sil
cd qemu-eabivle-sil
make            # release CLI -> target/release/qemu-eabivle-sil
make check      # unit tests
```

Start QEMU with the SIL bridge on a local port (the same on Linux and
Windows; on Linux `unix:/tmp/sil.sock` works too and is private to you):

```bash
qemu-system-e200 \
  -M devkit-mpc5744p,sil=tcp:127.0.0.1:5744 \
  -qmp tcp:127.0.0.1:5746,server=on,wait=off \
  -icount shift=4,sleep=off \
  -display none -kernel firmware.elf
```

Then drive it from the host:

```bash
target/release/qemu-eabivle-sil --socket tcp:127.0.0.1:5744 info
target/release/qemu-eabivle-sil --socket tcp:127.0.0.1:5744 pin list
target/release/qemu-eabivle-sil --socket tcp:127.0.0.1:5744 pin get net:PB_SW1
target/release/qemu-eabivle-sil --socket tcp:127.0.0.1:5744 \
    capture --pins net:LED_RED,net:LED_GREEN --duration 2s \
    --output run.vcd --lockstep
target/release/qemu-eabivle-sil --socket tcp:127.0.0.1:5744 \
    test run my_scenario.yaml --junit results.xml
target/release/qemu-eabivle-sil --qmp tcp:127.0.0.1:5746 qmp quit
```

`examples/analog_control.yaml` shows the scenario format. Keep analog
stimuli within the board I/O supply (3.3 V on DEVKIT-MPC5744P). See
[docs/capabilities.html](docs/capabilities.html#known-limits).

The default `on_disconnect` behaviour is `release`. Drives made by one
`qemu-eabivle-sil` process are released when that process exits. To hold a
stimulus while checking a response, use a single command (`pin set-many`,
`generate`, `capture`, `test run`).

`make check-sil QEMU_BIN=/path/to/qemu-system-e200` runs an automated smoke
test against a real QEMU binary (see [docs/building.html](docs/building.html)).

## Documentation

Published site (GitHub Pages):
[https://dapperfu.github.io/qemu-eabivle-sil/](https://dapperfu.github.io/qemu-eabivle-sil/)

| Document | Contents |
| --- | --- |
| [docs/index.html](docs/index.html) | What qemu-sil is and what it aims to do |
| [docs/what-it-supports.html](docs/what-it-supports.html) | Boards, lab actions, formats, and stack |
| [docs/status.html](docs/status.html) | Where the client and the QEMU models stand today |
| [docs/getting-started.html](docs/getting-started.html) | Short path to a first SIL session |
| [docs/usecases/duty-cycle.html](docs/usecases/duty-cycle.html) | Measure a signal's duty cycle with a real firmware |
| [docs/usecases/](docs/usecases/index.html) | Use cases |
| [docs/gaps.html](docs/gaps.html) | Open gaps in both repositories |
| [docs/architecture.html](docs/architecture.html) | The two repositories, the crates, and the data path |
| [docs/building.html](docs/building.html) | Building, make targets and path overrides, using the client from a QEMU tree |
| [docs/compatibility.html](docs/compatibility.html) | QEMU commits and protocol version |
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
