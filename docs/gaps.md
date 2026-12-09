# Open gaps (client SIL, 2026-12-08)

Living list after merging Claude feature branches onto `main`.
Authoritative plan:
[plans/qemu-sil-development-plan.html](https://github.com/dapperfu/qemu-eabivle-sil/blob/main/plans/qemu-sil-development-plan.html).
Requirements: SSS/SRS/STD under `requirements/`.

Status words match [capabilities.md](capabilities.md).

## Already landed (docs/HANDOFF often stale)

| Area | Evidence |
| --- | --- |
| GPL-2.0, README, CI | root `LICENSE`, `README.md`, `.github/workflows/ci.yml` |
| EDGE_BATCH expansion | `qsi-client` `classify` + unit test |
| Virtual-time pulse / fault / generate | `qemu-sil` `generate.rs`, `fault.rs`, `timing.rs` |
| Scenario v2, replay, plant | `qsi-test` schema/runner/replay/plant; CLI `test`, `replay` |
| Capture decode / measure / trigger | `qsi-capture` + CLI `decode` / `measure` / `trigger` |
| Lab HAL crates | `qsi-hal`, `qsi-backend-sil` (not yet used by CLI) |
| StrictDoc SSS/SRS/STD | `requirements/` + `make strictdoc-*` |

## Open in this repository

| Priority | Gap | Plan phase | SRS (approx.) | Notes |
| --- | --- | --- | --- | --- |
| Done | `i2c` / `spi` CLI on HAL | 4–6 | SRS013, SRS016–018 | `qemu-sil i2c|spi transfer|fault` |
| P1 | HAL not used for pin/analog path | 2–3 | SRS001–009 | Still direct `qsi-client` for pin cmds |
| P1 | No scenario bus actions | 13 | SRS046–050 | Extend schema `Action` |
| Done | Phase 18 `check-*` / `check-matrix` | 18 | SRS056–057 | determinism/HIL still exit 77 |
| P1 | Sparse `Implements:` / `Verifies:` | 19 | most UIDs | Link as behavior lands |
| Done | capabilities / HANDOFF refresh | 20 | — | See those files |
| Done | `analog_control.yaml` | 13 | SRS038 | Already ≤3.0 V with PWM asserts |
| P3 | HIL / wall timebase | 15 | SRS050 | Explicitly out of SIL-only scope |
| P3 | I2C/SPI device emulation | 4–6 | SRS014, SRS021 | Backend returns Unsupported |

## External (QEMU fork — not this repo)

Mux enforcement, FlexPWM pad edges, bridge migration, VLE `check-sil` image,
MPC5748G nets. See HANDOFF QEMU section and SSS010–SSS012 / SSS019.

## Next slice

1. `qemu-sil i2c` CLI on `SilBackend` + `SilI2c` (SRS013).
2. `qemu-sil spi` CLI on `SilSpi` (SRS016–SRS018).
3. Scenario actions + examples; then check-* and traceability.
