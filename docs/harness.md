# qemu-harness

Virtual wiring harness and breadboard for multi-instance e200 SIL.

Where [`qemu-sil`](architecture.md) is laboratory equipment for one controller,
`qemu-harness` connects several QEMU instances through a YAML netlist. Each
controller keeps its own firmware ELF, machine and SIL socket. Pin names come
only from each instance's `READY` inventory.

## Crates

| Crate | Role |
| --- | --- |
| `qsi-harness` | YAML schema, endpoint parse, digital 0/1/Z/X resolve, READY resolve |
| `qsi-orchestrator` | Spawn or attach QEMU, SocketCAN iface checks, reset, failure isolation |
| `qsi-scheduler` | Free-running and fixed-step barriers, namespaced capture |
| `qemu-harness` | CLI (`validate`, `up`, `down`, `ps`, `net`, …) |

## Quick start

```bash
cargo build -p qemu-harness
qemu-harness validate examples/harness/gpio-loopback/harness.yaml
# with QEMU_BIN and firmware ELFs:
qemu-harness up examples/harness/gpio-loopback/harness.yaml
```

See [harness-schema.md](harness-schema.md) and [harness-timing.md](harness-timing.md).

## Boundaries

- No guest memory or register poke path for coupling.
- No second pin database.
- No `sudo`: SocketCAN interfaces must already exist and be up.
- Event-synchronized mode and LIN/UART/SPI/I²C harness buses are refused explicitly.
- Electrical circuit simulation is out of scope (logical nets and ideal volts only).
