# Architecture

## Two repositories

| Piece | Repository |
| --- | --- |
| SIL bridge, board nets, protocol authority, Python reference client | [dapperfu/qemu](https://github.com/dapperfu/qemu/tree/e200-vle-mpc5744p), branch `e200-vle-mpc5744p` |
| Rust laboratory client (`qemu-sil` and its crates) | this repository, [dapperfu/qemu-eabivle-sil](https://github.com/dapperfu/qemu-eabivle-sil) |

Each repository builds on its own. A QEMU build does not need Rust, and
this client does not need QEMU source. The only link between them is the
protocol on a Unix socket. Integration tests take an explicit QEMU
executable (`QEMU_BIN`), so no submodule is needed. See
[building.md](building.md).

## Data path

```
Firmware ELF (the image you would flash)
    │
    ▼
QEMU e200 fork
  MCU pads (SIUL2: MSCR / IMCR, GPDO / GPDI)
      ↕
  Board nets (hw/misc/e200_board.c, netlist plans/devkit-*-nets.tsv)
      ↕
  e200-sil-bridge (hw/misc/e200_sil.c), JSON Lines v2
      ↕  Unix socket chardev  (-M …,sil=<id>)
    │
    ▼
qemu-eabivle-sil (this repository)
  qsi-protocol → qsi-client → qemu-sil CLI
                 ↘ qsi-signal   (waveforms)
                 ↘ qsi-capture  (JSONL / CSV / VCD / .qsi / Sigrok .sr)
                 ↘ qsi-test     (YAML scenarios, JUnit)
```

QMP runs on its own socket and is used only for lifecycle (`status`,
`reset`, `cont`, `quit`).

## Boundaries

- The client never reads or writes guest memory or chip registers.
  Stimuli go through the board nets and then the SIUL2 pad mux, the same
  path a fixture uses.
- QEMU's `READY` inventory (`conns`, `nets`, `parts`, `pads`) is the only
  source of pin names. There is no second pin database in Rust.
- UART, CAN and network traffic stay on their QEMU backends.
- Timed stimuli use QEMU virtual time, not host sleeps. Host timers are
  allowed only for connection timeouts, watchdogs and UI (for example
  `pin watch --seconds`). See [capabilities.md](capabilities.md).

## Crates

All crates use edition 2021 and `rust-version = "1.83"`, and forbid
`unsafe` code.

| Crate | Role | Depends on |
| --- | --- | --- |
| `qsi-protocol` | Wire codec: frame parsing, request builders, integer units (ns, µV). No I/O. | `serde_json`, `thiserror` |
| `qsi-client` | Async Unix-socket client (tokio), `READY` inventory and name resolution, a small QMP client | `qsi-protocol`, `tokio` |
| `qsi-signal` | Expands square / PWM, pulse, sine, triangle, sawtooth and ramp into timed `DRIVE`s; chooses compact `WAVE` when expansion would exceed the bridge's deferred queue (4096) | `qsi-protocol` |
| `qsi-capture` | Writes captures as JSONL, CSV (event or fixed-interval), VCD, native `.qsi`, Sigrok `.sr`; edge measurements (period, duty, frequency, jitter) | `qsi-protocol`, `csv`, `vcd`, `zip` |
| `qsi-test` | Loads YAML scenarios (v1 migrate + v2, `timebase: simulation`), lockstep runner, JUnit, replay, plant API | `qsi-client`, `qsi-capture`, `serde_yaml` |
| `qsi-hal` | Backend-independent laboratory HAL traits (digital, analog, PWM, I2C, SPI) | — |
| `qsi-backend-sil` | SIL socket backend for `qsi-hal` (bit-bang I2C/SPI on nets) | `qsi-hal`, `qsi-client` |
| `qsi-can` | Pin-level Classic CAN encoder / SocketCAN bridge | `qsi-client` |
| `qemu-sil` | CLI (`qemu-eabivle-sil`) that wires the crates together | the crates above |
| `qsi-harness` | Multi-instance netlist, digital 0/1/Z/X resolve, READY resolve | `qsi-client`, `serde_yaml` |
| `qsi-orchestrator` | Spawn/attach QEMU, SocketCAN checks, reset, failure isolation | `qsi-client`, `qsi-harness` |
| `qsi-scheduler` | Free-running and fixed-step barriers, namespaced system capture | `qsi-orchestrator`, `qsi-capture` |
| `qemu-harness` | CLI for the virtual wiring harness | the harness crates above |

Multi-instance wiring is documented in [harness.md](harness.md),
[harness-schema.md](harness-schema.md) and [harness-timing.md](harness-timing.md).

A physical HIL backend is deferred; `timebase: wall` / `hil` are refused.

## Python reference client

`scripts/e200_sil.py` in the QEMU tree is an independent reference client.
`tests/e200/sil_harness.py` uses it for the fork's own end-to-end
`check-sil`. It is kept as a reference implementation, not as a competing
architecture.
