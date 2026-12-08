# Compatibility

## Protocol

| Item | Value |
| --- | --- |
| Protocol | e200 SIL JSON Lines, version 2 (`qsi_protocol::VERSION`) |
| Maximum line | 65536 bytes including the newline |
| Authority | [`docs/system/ppc/e200-sil.rst` at dapperfu/qemu `9dea69cf2b`](https://github.com/dapperfu/qemu/blob/9dea69cf2b6a79e272747a6e078de7c7adc479b9/docs/system/ppc/e200-sil.rst) |

QEMU answers a `HELLO` with any other version with
`ERROR version_mismatch`. There is no version negotiation.

## QEMU fork commits

All commits are on branch `e200-vle-mpc5744p` of
[dapperfu/qemu](https://github.com/dapperfu/qemu).

| Commit | Relevance |
| --- | --- |
| `2c6f03aaa0` | First SIL bridge (`hw/misc: Add the e200 software-in-the-loop bridge`). Earlier protocol, not supported by this client |
| `cb7ae092b0` | Board nets and protocol version 2 (`hw/misc: Model the DEVKIT's nets and speak harness protocol 2`). Oldest commit that speaks version 2 |
| `76697269af` | `WAVE`, pad map in `READY`, `on_disconnect` hold. Needed for compact `WAVE` schedules and for `pads` in `READY` |
| `d22d5028f6` | `tools/qemu-sil` added in-tree. This repository was split out from that code |
| `9dea69cf2b` | Branch head when this document was written. The protocol authority links pin to it |

## What was checked

| Date | QEMU binary | Machine | Result |
| --- | --- | --- | --- |
| 2026-12-08 | QEMU 11.1.92, built from a working tree at `9dea69cf2b` with uncommitted local changes (`/projects/qemu/build-e200`) | `devkit-mpc5744p` (DEVKIT-MPC5744P Rev. E1, map hash `48d297295f277825`) | `make check-sil`: 7 of 7 cases pass |

The checked binary included uncommitted changes, so the check does not
certify any exact commit. Repeat `make check-sil QEMU_BIN=…` against the
QEMU revision you use, and record the result here.

`devkit-mpc5748g` exists in the fork, but this client has not been checked
against it. SIL support on that machine is handoff item 19, which is still
open.

## Rust

The MSRV is 1.83 (the workspace `rust-version`). CI builds and tests on
1.83 and on stable. For the lockfile caveat, see
[building.md](building.md#requirements).
