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

FlexCAN must put its frames on its pins, and the e200 fork does that
when no `can-bus` is linked to the controller (fork branch
`claude/flexcan-bits`, `hw/net/can/mpc5744p_flexcan.c`):

1. **A level on the TX pad.** Each bit, FlexCAN drives CAN Tx from a
   bit-level CAN node (`hw/net/can/can_bit.c`): stuffing, CRC-15, ACK
   slot, arbitration, active error flag. Through the SIUL2 the level
   reaches the pad the firmware muxed (PB0 for CAN0), and the harness
   reports it as a module-driven pad.
2. **A controller that reads the RX pad.** The SIUL2 module input of
   CAN Rx (PB1 for CAN0) feeds FlexCAN, which samples it at the bit
   timing of `CTRL1` (PRESDIV, PROPSEG, PSEG1, PSEG2, RJW on the 40 MHz
   crystal, or CAN_PLL_CLK with CLKSRC), synchronises on falling edges,
   and fills its message buffers, `IFLAG` and `ESR1` from what it
   sampled.

So for a controller the encoder serves, leave `canbusN` off:

```bash
qemu-system-ppc -M devkit-mpc5744p,sil=sil \
    -chardev socket,id=sil,path=/tmp/sil.sock,server=on,wait=off \
    -icount shift=4,sleep=off -display none -kernel firmware.elf
```

With `canbusN` set, FlexCAN goes back to whole frames on QEMU's CAN
core and its TX pad stays recessive.

Not modelled on the pins: error counters, error-passive and bus-off,
triple sampling (`CTRL1[SMP]`), loop-back (`CTRL1[LPB]`).

Checked with `Buttons_Pot_CAN_MPC5744P` from the DEVKIT examples, 30 ms
of virtual time on `vcan0`: its `120#00000000` frames reach `candump`,
and `cansend vcan0 7FF#0102` reaches the controller with its ACK. No bus
errors.

Any other node that drives and samples the two pads bit by bit works
too: firmware bit-banging CAN on GPIO, or the test stand-in in
`crates/qsi-can/tests/bridge.rs`.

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
