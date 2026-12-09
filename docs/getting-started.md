# Getting started

Short path from a clean tree to a first SIL session. Full build options,
path overrides, and `make check-sil` are in [Building](building.md).

## Requirements

- Rust 1.83 or later with Cargo, and GNU make
- A `qemu-system-ppc` built from the e200 fork’s `e200-vle-mpc5744p` branch
- A firmware ELF for the DEVKIT-MPC5744P (the image you would flash)

## Build the client

```bash
git clone https://github.com/dapperfu/qemu-eabivle-sil
cd qemu-eabivle-sil
make            # release CLI -> target/release/qemu-eabivle-sil
make check      # unit tests
```

## Start QEMU with the SIL bridge

```bash
qemu-system-ppc \
  -M devkit-mpc5744p,sil=sil \
  -chardev socket,id=sil,path=/tmp/sil.sock,server=on,wait=off \
  -qmp unix:/tmp/qmp.sock,server=on,wait=off \
  -icount shift=4,sleep=off \
  -display none -kernel firmware.elf
```

## Drive it from the host

```bash
target/release/qemu-eabivle-sil --socket /tmp/sil.sock info
target/release/qemu-eabivle-sil --socket /tmp/sil.sock pin list
target/release/qemu-eabivle-sil --socket /tmp/sil.sock pin get net:PB_SW1
```

Capture, scenarios, and QMP lifecycle:

```bash
target/release/qemu-eabivle-sil --socket /tmp/sil.sock \
    capture --pins net:LED_RED,net:LED_GREEN --duration 2s \
    --output run.vcd --lockstep
target/release/qemu-eabivle-sil --socket /tmp/sil.sock \
    test run examples/gpio_blink.yaml --junit results.xml
target/release/qemu-eabivle-sil --qmp /tmp/qmp.sock qmp quit
```

Example scenarios live under `examples/`. Keep analog stimuli within the board
I/O supply (3.3 V on DEVKIT-MPC5744P).

## Next steps

- [What it supports](what-it-supports.md) — lab actions and formats
- [Building](building.md) — make targets and QEMU smoke test
- [Capabilities](capabilities.md) — command-by-command status
- [Use cases](usecases/index.md) — documented scenarios as they are added
