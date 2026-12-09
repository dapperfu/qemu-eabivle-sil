# qemu-sil

Software-in-the-loop checkout for MPC5744P firmware — on your desk, without a rack of hardware.

**qemu-sil** is the host-side laboratory client for the e200 SIL bridge in the
[e200 QEMU fork](https://github.com/dapperfu/qemu/tree/e200-vle-mpc5744p).
It treats an emulated NXP DEVKIT-MPC5744P like bench equipment: discover pins,
drive and sample nets, inject faults, generate stimuli, capture signals, and
run scenario checks against the same ELF you would flash to the board.

## What it is

A free, scriptable laboratory instrument for embedded checkout.

- Runs against QEMU’s model of the DEVKIT-MPC5744P over a Unix socket
- Speaks JSON Lines protocol version 2 to the SIL bridge
- Never reads or writes guest memory or chip registers — stimuli go through
  board nets and MCU pads, as a fixture would
- Takes pin and net names only from the emulator’s inventory (no second pin
  database in this repository)

This is fork-adjacent laboratory software. It is not part of upstream QEMU.

## What it aims to do

| Aim | Why it matters |
| --- | --- |
| Pin-level checkout, not only UART “hello” | Real checkout presses buttons, watches LEDs, sets sensor voltages, and injects the faults requirements mention |
| Repeatable timing | Lockstep and QEMU virtual time so two runs can be compared and mean it |
| CI without waiting for a bench | Pull requests get an unattended target instead of “someone had the board that day” |
| Same claims later on hardware | Stimuli and assertions are meant to reuse on the real DEVKIT (HIL path reserved; SIL is the current focus) |

## How a checkout loop looks

1. **Build** the unmodified firmware ELF (the image you would flash).
2. **SIL** — boot that ELF in QEMU with the SIL bridge; drive, capture, and
   assert from `qemu-eabivle-sil` in lockstep virtual time.
3. **HIL** (later) — flash the same image and keep the same claims; a pass in
   one place and a fail in the other is a finding about the model or the
   silicon, not a rewrite of the test.

## Start here

- [What it supports](what-it-supports.md) — boards, lab actions, formats, stack
- [Getting started](getting-started.md) — build the client and run a first session
- [Use cases](usecases/index.md) — documented scenarios (added as they land)
- [Architecture](architecture.md) — two repositories, crates, and data path

## Boundaries (plain language)

- QMP is for machine lifecycle only (status, reset, continue, quit). Pin traffic
  stays on the SIL socket.
- UART, network, and the usual QEMU CAN backends stay on their own paths; the
  optional CAN encoder is a separate pin-level path (see [CAN encoder](can-encoder.md)).
- Results inherit the limits of the QEMU models behind the bridge
  ([Fidelity](fidelity.md)).
