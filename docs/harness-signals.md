# Signal-only breadboard vocabulary

How to describe harness connections the way an engineer talks about a
breadboard with jumper wires: **what shares the same conductor**, not ohms,
rise time, or drive strength. Firmware still owns direction, muxing and
protocol. The harness only records ties.

> A **signal** is a named shared conductor. Anything **joined** to it sees
> the same logical state. There is no circuit—only connectivity.

The machine schema today remains [harness schema version 1](harness-schema.md)
(`controllers`, `nets`, `buses`). This page is the human vocabulary and the
documentation shape for a future schema v2. It is not parsed yet.

## Vocabulary

| Term | Meaning | Breadboard analogue | Not this |
| --- | --- | --- | --- |
| **Board** | One independently running controller / DEVKIT / QEMU instance | A PCB on the bench | MCU architecture, register map |
| **Terminal** | A named attach point from that board's `READY` inventory | A header pin you clip onto | Pad mux / MSCR |
| **Signal** | A named shared conductor with one logical state at a time | A breadboard strip, or one jumper net | A SPICE netlist, a wire gauge |
| **Join** | The set of terminals that share a signal | Plugging several pins into the same strip | Point-to-point message routes |
| **Kind** | How that state is represented: `logic` or `value` | Digital strip vs “ideal volts” strip | Electrical domain (V / I / R / C) |
| **Medium** | A shared bus that is *not* a single jumper (for example CAN on `vcan0`) | A ribbon / bus bar with its own rules | A GPIO net |

### Kind

| Kind | State space | Notes |
| --- | --- | --- |
| `logic` | `0` / `1` / `Z` / `X` | Same resolution as the harness digital engine |
| `value` | One ideal scalar (µV today) | Still not a circuit—no RLC |

### Rules

1. **Direction is not part of the wire.** Do not encode `out→in` in the
   netlist; only joins. Firmware configures GPIO direction at run time.
2. **Fan-out is one signal.** Many terminals on one `join` share one state
   (one strip), not a list of peer-to-peer forwards.
3. **Contention is runtime.** Multiple strong drivers on one `logic` signal
   resolve to `X` and a diagnostic; the netlist does not pick a winner.
4. **Media are not signals.** CAN (and later UART/SPI/I²C as media) use
   `media` / host backends; they are not jumper strips.
5. **No electrical parameters.** No resistance, capacitance, pull values or
   wire delay in this vocabulary.

## Idiomatic YAML shape (documentation form)

Terminal spelling here uses a **dot**: `board.READY_NAME`.  
Version 1 of the parser still uses `board:net:NAME`.

```yaml
version: 2          # documentation target; not parsed yet
name: gpio-fanout

boards:
  ecu_a:
    machine: devkit-mpc5744p
    firmware: firmware/driver.elf
  ecu_b:
    machine: devkit-mpc5744p
    firmware: firmware/listener_b.elf

# Named conductors — the breadboard strips / jumper nets
signals:
  broadcast:
    kind: logic
    join:
      - ecu_a.GPIO_OUT
      - ecu_b.GPIO_IN
      - ecu_c.GPIO_IN

  throttle:
    kind: value
    join:
      - pot.wiper          # future device terminal
      - ecu_a.ADC_IN

# Shared media (not jumper strips)
media:
  powertrain:
    kind: can
    on: vcan0
    join:
      - ecu_a.can0
      - ecu_b.can0
```

### Optional jumper sugar

Pure 1:1 jumpers can be written as pairs. They still desugar to one signal
(`kind: logic` by default). Overlapping jumpers that share a terminal become
**one** signal (same strip)—the breadboard rule. Union-find desugaring is
deferred to schema v2.

```yaml
jumpers:
  - [ecu_a.ACK_OUT, ecu_b.ACK_IN]
```

## Worked examples

### Loopback (one jumper)

Two boards, one logic signal.

```yaml
signals:
  wire0:
    kind: logic
    join:
      - ecu_a.GPIO_OUT
      - ecu_b.GPIO_IN
```

Equivalent v1: `nets.wire0` with `type: digital` and
`ecu_a:net:GPIO_OUT` / `ecu_b:net:GPIO_IN`
([`examples/harness/gpio-loopback`](../examples/harness/gpio-loopback/harness.yaml)).

### Fan-out (one strip, many plugs)

```yaml
signals:
  broadcast:
    kind: logic
    join:
      - ecu_a.GPIO_OUT
      - ecu_b.GPIO_IN
      - ecu_c.GPIO_IN
      - ecu_d.GPIO_IN
      - ecu_e.GPIO_IN
```

Same state at every joined terminal after resolve—not four separate wires
from A to each listener.

### Ideal value (analog strip)

```yaml
signals:
  throttle:
    kind: value
    join:
      - pot.wiper
      - ecu_a.ADC_IN
```

One scalar on the signal; no potentiometer resistance model.

### CAN medium

```yaml
media:
  powertrain:
    kind: can
    on: vcan0
    join:
      - ecu_a.can0
      - ecu_b.can0
      - ecu_c.can0
```

Host SocketCAN interface must already exist and be up. This is a **medium**,
not a `logic`/`value` signal.

## Mapping to schema version 1

| Today ([harness-schema.md](harness-schema.md)) | Vocabulary |
| --- | --- |
| `controllers` | `boards` |
| `nets.<id>` + `type: digital` + `endpoints` | `signals.<id>` + `kind: logic` + `join` |
| `nets.<id>` + `type: analog` | `signals.<id>` + `kind: value` |
| `ecu_a:net:GPIO_OUT` | `ecu_a.GPIO_OUT` |
| `buses` + `type: socketcan` | `media` + `kind: can` + `on: vcan0` |
| `ecu_a:can0` | `ecu_a.can0` |

Translate either way with that table. Until schema v2 exists, commit and run
only the version 1 field names; keep the signal view in comments or docs.

## Related

- [harness.md](harness.md) — overview and crates
- [harness-schema.md](harness-schema.md) — machine-readable version 1
- [harness-timing.md](harness-timing.md) — free-running vs fixed-step
