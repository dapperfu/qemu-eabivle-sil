# Open gaps (client SIL)

Living list after the feature-complete SIL plan (both repos, SIL-only).
Authoritative plan:
[plans/qemu-sil-development-plan.html](https://github.com/dapperfu/qemu-eabivle-sil/blob/main/plans/qemu-sil-development-plan.html).
Requirements: SSS/SRS/STD under `requirements/`.

Status words match [capabilities.md](capabilities.md).

## Landed

| Area | Evidence |
| --- | --- |
| GPL-2.0, README, CI | root `LICENSE`, `README.md`, `.github/workflows/ci.yml` |
| EDGE_BATCH expansion | `qsi-client` `classify` + `Verifies: SRS029` |
| Virtual-time pulse / fault / generate / noise | `generate.rs`, `fault.rs`, `plan_noise` |
| Scenario v2, replay, plant | `qsi-test`; CLI `test`, `replay`; `examples/plant_heater` |
| Capture decode / measure / trigger | `qsi-capture` + CLI |
| Lab HAL + SIL backend | `qsi-hal`, `qsi-backend-sil` |
| Pin/analog CLI on HAL | `qemu-sil` `main.rs` via `SilBackend` |
| I2C/SPI CLI + host device models | `i2c`/`spi` CLI; `attach_device` serves transfers |
| Phase 18 `check-matrix` | Makefile `check-*` |
| StrictDoc SSS/SRS/STD | `requirements/` + `make strictdoc-*` |
| QEMU SIL_SRC include + docs | QEMU `Makefile`, `e200-sil.rst`, `sil.html` |
| FlexPWM pads, mux, 5748G, VLE, bridge | Merged QEMU feature branches on `e200-vle-mpc5744p` |

## Still open

| Priority | Gap | Plan phase | Notes |
| --- | --- | --- | --- |
| P1 | Scenario YAML I2C/SPI bus actions | 13 | CLI transfers exist; schema `Action` for buses still thin |
| P1 | Broader `Implements:` / `Verifies:` coverage | 19 | Partial; expand as tests grow |
| P2 | Capture validation with PulseView / GTKWave | 12 | Formats implemented, not externally validated |
| P2 | `check-determinism` dual-run in this repo | 18 | Exits 77; use QEMU `tests/e200 check-sil` |
| P3 | Physical HIL / wall timebase | 15 | Deferred; refused with clear errors |
| P3 | Remaining SoC gaps (ADC/CTU/…), some `periph` pads | 10–11 | UART/CAN stay on QEMU transports (SSS019) |

## Next slice (post SIL-only)

1. Scenario YAML bus actions + examples.
2. Expand UID comments across remaining STD cases.
3. HIL backend when hardware adapters are in scope.
