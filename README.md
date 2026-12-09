# qemu-eabivle-sil

`qemu-sil` is a host-side laboratory client for the e200
software-in-the-loop (SIL) bridge in the
[e200 QEMU fork](https://github.com/dapperfu/qemu/tree/e200-vle-mpc5744p).
It treats an emulated NXP DEVKIT-MPC5744P like bench equipment. You can
list the board's pins, drive and sample nets, inject faults, generate
stimuli, capture signals and run YAML test scenarios. QEMU runs the
firmware ELF you would flash to the board.

The client talks JSON Lines protocol version 2 to the bridge over a Unix
socket. It never reads or writes guest memory or registers: stimuli go
through the board nets and the MCU pads, as a fixture would. Pin names
come only from the `READY` inventory that QEMU sends. There is no pin
database in this repository. QMP is used for machine lifecycle only.

This is fork-adjacent laboratory software. It is not part of upstream QEMU
and must not be submitted there.

## Protocol authority

The wire protocol is defined in the QEMU fork, in
[`docs/system/ppc/e200-sil.rst` at commit 9dea69cf2b](https://github.com/dapperfu/qemu/blob/9dea69cf2b6a79e272747a6e078de7c7adc479b9/docs/system/ppc/e200-sil.rst).
[docs/protocol.md](docs/protocol.md) summarises the parts the client uses.
[docs/compatibility.md](docs/compatibility.md) lists the QEMU commits it
has been checked against.

## Quick start

Requirements: Rust 1.83 or later with Cargo, and GNU make. To run against
QEMU, you also need a `qemu-system-ppc` built from the fork's
`e200-vle-mpc5744p` branch (see [docs/building.md](docs/building.md)).

```bash
git clone https://github.com/dapperfu/qemu-eabivle-sil
cd qemu-eabivle-sil
make            # release CLI -> target/release/qemu-eabivle-sil
make check      # unit tests
```

Start QEMU with the SIL bridge on a Unix socket:

```bash
qemu-system-ppc \
  -M devkit-mpc5744p,sil=sil \
  -chardev socket,id=sil,path=/tmp/sil.sock,server=on,wait=off \
  -qmp unix:/tmp/qmp.sock,server=on,wait=off \
  -icount shift=4,sleep=off \
  -display none -kernel firmware.elf
```

Then drive it from the host:

```bash
target/release/qemu-eabivle-sil --socket /tmp/sil.sock info
target/release/qemu-eabivle-sil --socket /tmp/sil.sock pin list
target/release/qemu-eabivle-sil --socket /tmp/sil.sock pin get net:PB_SW1
target/release/qemu-eabivle-sil --socket /tmp/sil.sock \
    capture --pins net:LED_RED,net:LED_GREEN --duration 2s \
    --output run.vcd --lockstep
target/release/qemu-eabivle-sil --socket /tmp/sil.sock \
    test run my_scenario.yaml --junit results.xml
target/release/qemu-eabivle-sil --qmp /tmp/qmp.sock qmp quit
```

`examples/analog_control.yaml` shows the scenario format. Keep analog
stimuli within the board I/O supply (3.3 V on DEVKIT-MPC5744P). See
[docs/capabilities.md](docs/capabilities.md#known-issues).

The default `on_disconnect` behaviour is `release`. Drives made by one
`qemu-eabivle-sil` process are released when that process exits. To hold a
stimulus while checking a response, use a single command (`pin set-many`,
`generate`, `capture`, `test run`).

`make check-sil QEMU_BIN=/path/to/qemu-system-ppc` runs an automated smoke
test against a real QEMU binary (see [docs/building.md](docs/building.md)).

## Documentation

Published site (GitHub Pages):
[https://dapperfu.github.io/qemu-eabivle-sil/](https://dapperfu.github.io/qemu-eabivle-sil/)

| Document | Contents |
| --- | --- |
| [docs/index.md](docs/index.md) | What qemu-sil is and what it aims to do |
| [docs/what-it-supports.md](docs/what-it-supports.md) | Boards, lab actions, formats, and stack |
| [docs/getting-started.md](docs/getting-started.md) | Short path to a first SIL session |
| [docs/usecases/](docs/usecases/index.md) | Use cases (added as they land) |
| [docs/architecture.md](docs/architecture.md) | The two repositories, the crates, and the data path |
| [docs/building.md](docs/building.md) | Building, make targets and path overrides, using the client from a QEMU tree |
| [docs/compatibility.md](docs/compatibility.md) | QEMU commits and protocol version |
| [docs/capabilities.md](docs/capabilities.md) | Status of each CLI command: implemented, verified, partial, planned |
| [docs/fidelity.md](docs/fidelity.md) | Model limits that results inherit |
| [docs/protocol.md](docs/protocol.md) | The protocol as the client uses it |
| [docs/development.md](docs/development.md) | Commit rules, CI, licensing |
| [CHANGELOG.md](CHANGELOG.md) | Changes |
| [HANDOFF.md](HANDOFF.md) | Handoff notes and the open-item list (items 1-19) |
| [plans/qemu-sil-development-plan.html](plans/qemu-sil-development-plan.html) | Development plan, Phases 0-20 |

## License

GPL-2.0-or-later. See [LICENSE](LICENSE) and
[docs/development.md](docs/development.md#license) for its provenance.
