# CAN encoder (pin-level CAN)

e200 fork only. Not an upstream QEMU document.

The CAN encoder is a second CAN path, beside QEMU's own. The two do not
share code and are not meant to be used on the same controller at once.

| | QEMU's CAN path | CAN encoder |
| --- | --- | --- |
| Where | `-M …,canbusN=vcan0`, `can-bus`, `can-host-socketcan` | `qemu-eabivle-sil can bridge` |
| Unit of exchange | Whole frames handed to the controller model | Levels on the controller's TX and RX pads |
| What the firmware must get right | Message buffers | Message buffers, pad mux, bit timing |
| Transport | QEMU's CAN core | The SIL harness socket, in lockstep |

## What it does

The encoder takes two pads, the controller's CAN TX and CAN RX, and binds
one Linux SocketCAN interface (`can0`, `vcan0`). It stands where the
transceiver and the rest of the bus would be:

```
SocketCAN interface          CAN encoder                       QEMU
(can0 / vcan0)
     frame  ───────────►  soft CAN node  ──┐
                          (arbitrates,     ├─ virtual bus ──►  RX pad  (timed DRIVE)
     frame  ◄───────────   acknowledges) ◄─┘   wired-AND
                                 ▲
                                 └──────────────────────────  TX pad  (OBSERVE)
```

- A frame read from the interface is coded as a bit stream (start of
  frame, identifier, control, data, CRC-15, bit stuffing, CRC delimiter,
  ACK slot, ACK delimiter, end of frame) and driven on the RX pad.
- The TX pad is sampled once per bit. A frame decoded from it, with a good
  CRC, is acknowledged in its ACK slot and written to the interface.
- The virtual bus is dominant while the TX pad or the encoder's node is
  dominant. The RX pad follows the bus after the loop delay, so the
  controller reads its own bits back as it does through a transceiver.
- Both directions arbitrate bit by bit. The loser backs off and sends again.
- On a stuff, form, CRC or bit error the node sends an active error flag.

Classic CAN 2.0A and 2.0B, data and remote frames. No CAN FD. The node
keeps no error counters: it never goes error-passive or bus-off.

## Running it

```bash
ip link add dev vcan0 type vcan
```

```bash
ip link set vcan0 up
```

```bash
qemu-eabivle-sil --socket /tmp/sil.sock can bridge \
    --tx PB0 --rx PB1 --interface vcan0 --bitrate 500k
```

`--tx` and `--rx` take any name the READY inventory resolves (pad, net,
connector pin). Leave `canbusN` off the QEMU command line for a controller
the encoder serves.

| Option | Default | Meaning |
| --- | --- | --- |
| `--bitrate` | `500k` | Nominal bit rate; must match the firmware's |
| `--sample-point` | `75` | Sample point, percent of the bit |
| `--quantum` | bit / 8 | Lockstep quantum |
| `--loop-delay` | 2 quanta | Bus to RX pad; at least one quantum, before the sample point |
| `--no-echo` | | The controller does not read its own TX back |
| `--no-ack` | | Do not acknowledge the controller's frames |
| `--no-ack-required` | | A host frame counts as sent without the controller's ACK |
| `--no-error-flags` | | Detect errors without signalling them |
| `--listen-only` | | Decode the TX pad; never drive RX dominant |
| `--duration` | until the machine stops | Virtual time to run |
| `--log FILE` | | Log every bridged frame in `candump -l` format |

`qemu-eabivle-sil can encode 123#DEADBEEF` prints the levels of one frame without
a machine.

### Frame log

`--log` writes one `candump -l` line for each frame that crosses the
bridge. The time stamp is virtual time, not host time, and a last field
says which way the frame went, seen from the controller: `T` it sent the
frame, `R` it received it.

```text
(0.000195) vcan0 123#DEADBEEF T
(0.001402) vcan0 18FF0001#01 R
```

`canplayer` and `decode can` read the file; they ignore the last field.

### Decoding a recorded pad

`decode can --pin` reads the bits on one CAN pad of a capture (`.jsonl`,
`.qsi`, `.vcd`) and prints each frame, and each bus error, as a JSON line
with its virtual time. It runs the encoder's node as a listener, so a
frame decodes only when another node acknowledged it on that pad.

```bash
qemu-eabivle-sil decode can run.jsonl --pin PB0 --bitrate 500k
```

Without `--pin`, `decode can` reads a `candump -l` log as before.

## Timing

The encoder owns the machine's clock: it runs QEMU in lockstep, one
quantum at a time. After each quantum it knows every TX pad edge up to the
boundary, simulates the bus up to the boundary, and schedules the RX pad
edges one loop delay later as timed `DRIVE`s. A loop delay of at least one
quantum keeps every edge in the machine's future; a loop delay short of
the sample point keeps it inside the bit it belongs to. The command
refuses settings that break either rule.

Virtual time is exact; host time is not. One quantum is one round trip on
the harness socket, so at 500 kbit/s a virtual second is 4 000 000 round
trips. Frames from a real interface enter the virtual bus when the host
reads them, not at a host time the guest can see. Use a lower bit rate for
long runs.

## What QEMU must provide

The encoder needs two things from the machine, and the fork has neither
yet (`docs/system/ppc/e200-sil.rst`, fidelity limits):

1. **A level on the TX pad.** A pad owned by FlexCAN reads `periph` today:
   the controller model hands frames to a `can-bus` and drives no pad. The
   encoder reports such a pad as unreadable and treats it as recessive.
2. **A controller that reads the RX pad.** FlexCAN must sample the pad at
   its bit timing, destuff, check the CRC, acknowledge, and fill its
   message buffers and status registers from what it sampled.

Until then the encoder works against anything that does drive and sample
the two pads bit by bit: firmware bit-banging CAN on GPIO, or the test
stand-in in `crates/qsi-can/tests/bridge.rs`.

## Crate

`crates/qsi-can`:

| Module | Role |
| --- | --- |
| `frame` | `CanFrame`, candump spelling |
| `bits` | Field layout, CRC-15, stuffing, destuffing, frame parser |
| `node` | Bit-level CAN node: receive, ACK, transmit, arbitration, error flag |
| `transceiver` | TX pad waveform + node on a wired-AND bus → RX pad edges |
| `socket` | SocketCAN port (`FramePort`) |
| `bridge` | Lockstep duplexer on a `qsi-client` session, with a frame log hook |
| `decode` | Frames from a recorded pad waveform |

## Requirements

SSS024 (replacing SSS019) admits CAN as pad levels on the SIL socket.
SRS060 to SRS065 specify the encoder; STD060 to STD065 are their tests.
