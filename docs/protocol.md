# e200 SIL protocol (qemu-sil)

Not an upstream QEMU document.

The authoritative protocol reference is
[`docs/system/ppc/e200-sil.rst`](https://github.com/dapperfu/qemu/blob/9dea69cf2b6a79e272747a6e078de7c7adc479b9/docs/system/ppc/e200-sil.rst)
in the e200 QEMU fork, pinned here to commit `9dea69cf2b`. If this note and
that file disagree, that file is correct. This note describes the Rust
client's view of the same JSON Lines version 2 codec.
[compatibility.md](compatibility.md) lists the QEMU commits it was checked
against.

## Transport

- Hardware: a Unix domain socket chardev named by `-M …,sil=<chardev>`.
  All pin traffic uses it.
- Management: QMP on a separate socket (optional). It is used for
  lifecycle only: `status`, `reset`, `cont`, `quit`.
- UART, CAN and network: the existing QEMU backends (`-serial`,
  `canbusN`, SocketCAN, candump). They are not on the SIL socket.

## Framing

Each message is one UTF-8 JSON object on one line, at most 65536 bytes
including the newline (`qsi_protocol::MAX_LINE`). Every message has `v`
(2), `type` and `seq`. QEMU stamps `t` in virtual nanoseconds. Replies
carry `ref`, the `seq` of the request.

## Messages

| Direction | Types |
| --- | --- |
| Harness → QEMU | `HELLO`, `RESET`, `DRIVE`, `SAMPLE`, `FAULT`, `CONTINUE`, `WAVE` |
| QEMU → harness | `READY`, `RESET_DONE`, `OBSERVE`, `EDGE_BATCH`, `SYNC`, `SAMPLE_RESULT`, `DIAG`, `ACK`, `ERROR` |

`PWM_CONFIG` is known to the protocol, and QEMU refuses it as
`unsupported`.

The client decodes `EDGE_BATCH` frames and checks their sequence numbers.
It does not yet expand them into individual edges (see
[capabilities.md](capabilities.md)).

## Discovery

`HELLO` → `READY`. `READY` lists `conns`, `nets`, `parts` and `pads`
(with `lqfp` and `ball` when the pad is bonded), plus `features`,
`unsupported`, `map_hash`, `max_deferred` and `on_disconnect`. The client
resolves names only against this inventory: a name that `READY` does not
list is an error. There is no pin database in Rust.

## Modes

- `free`: the machine runs, and the harness observes asynchronously.
- `lockstep`: virtual time advances only on `CONTINUE`, by `quantum_ns`.
  `observe=batch` optionally batches edges.
- `sil-strict=on` (a machine property): the machine waits for a `HELLO`
  with a matching `map_hash` and for the first `CONTINUE`, and stops if
  the harness disconnects.

## Build

See [building.md](building.md). The binary is `target/release/qemu-sil`.
