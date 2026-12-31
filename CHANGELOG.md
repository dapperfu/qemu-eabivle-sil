# Changelog

All notable changes to this repository. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/). Workspace crates
are at version 0.5.2. Annotated tags `v0.0.1` through `v0.5.2` mark the
retrospective releases below. Historical tags point at the trees as they
were; those trees still carry crate version 0.1.0.

## [Unreleased]

### Changed

- The backend is `e200-sim` of [e200-rs](https://github.com/dapperfu/e200-rs) instead
  of the QEMU fork. The client speaks SIL protocol version 1; version 2 of the
  QEMU bridge is no longer supported. `docs/compatibility.html` lists every
  changed command and name.
- `make check-sil`, `make check-determinism`, `Makefile.include`, the harness
  and CI take the simulator from `E200_SIM` (was `QEMU_BIN`).
- Python: `BridgeClient` is now `SimClient`. `path` of it and of
  `ServeClient` is now `address`.
- In Rust, connections take a `qsi_client::Address`.
- `qemu-harness` keeps its files in the temporary folder.
- `serve` no longer replaces a file that is not a socket.
- `--map-hash` checks a hash of the board, jumpers and environment. The values
  differ from those of QEMU.
- The peripheral pages come from the simulator's own list, through
  `tools/peripheral-docs.py`.

### Added

- `sim status` and `sim reset`.
- Windows support. `--socket`, `--via` and `serve --listen` take
  `tcp:HOST:PORT` on every host, and `unix:PATH` or a path where the host
  has Unix sockets. The Linux defaults are unchanged; on Windows they are
  `tcp:127.0.0.1:5744` for `--socket` and `tcp:127.0.0.1:5745` for `serve`.
- `controllers.<id>.map_hash` in a harness file.
- A Windows job in CI.
- `can bridge` on Windows, through the socketcand server of vcan-rs
  (`vcan-gateway`). A stopped interface is refused.

### Removed

- `--qmp`, the `qmp` commands, `speed` and `capture --batch`.
- Faults `contention`, `analog_out_of_range` and `fccu:ncf:N`, and
  `wire add --delay`. They are refused, because the simulator has no
  counterpart.

## [0.5.2] - 2026-12-25

### Added

- Project logos in `docs/logos/`, linked from the bottom of `README.md`
  and `docs/index.html`.
- Retrospective annotated tags from `v0.0.1` through `v0.5.2`.

### Changed

- Workspace crate versions are `0.5.2`.
- Capture CSV keeps `uv` in its own column, so a digital event that also
  carries a voltage no longer counts `uv` as a dropped field.

## [0.5.1] - 2026-12-24

### Added

- `--hold` on `pin set`, `pin set-many`, `analog set` and `replay`, plus
  `pin release --all`.
- `serve` JSON-RPC daemon and CLI `--via`, so a second process can use
  the held QEMU session.
- `generate drive` for timed `T:PIN=V` lists, `wire add|list|rm`,
  `--json`, `time`, `run`, `speed`, `uart`, and `fault types`.
- Python package `qemu_sil` with `ServeClient` and `BridgeClient`.
- Capture CSV and JSONL schema with `id`, digital 0/1, `uv` and
  contention, and zero-padded connector aliases such as `J1-04`.

### Changed

- `make check` runs the Python serve-client unit tests.

## [0.5.0] - 2026-12-24

### Added

- HDF5 capture, convert and replay, with a CSV companion on the same
  sample grid.
- Raw potentiometer inject from an HDF5 trace onto `part:RV1`.
- `test/lib/silrun.py` CSV and HDF5 export and HDF5 stimulus load.

### Changed

- GitHub Pages workflow removed; `docs/` stays plain HTML.

## [0.4.0] - 2026-12-20

### Added

- One HTML page per MPC5744P module under `docs/peripherals/`.
- Scenario fault target `fccu:ncf:N`.
- `periph_selftest` firmware and scenario for eTimer, STM, FCCU, CRC
  and DMA.

## [0.3.0] - 2026-12-19

### Added

- Scenario `i2c` and `spi` stimuli.
- `examples/flexpwm_duty.yaml` against the unmodified NXP FlexPWM ELF.
- Global `--map-hash`, sent in every HELLO for `sil-strict=on`.
- `make check-determinism` lockstep dual-run.

### Changed

- `docs/` is plain HTML served on GitHub Pages.

## [0.2.0] - 2026-12-09

### Added

- Multi-instance `qemu-harness`, with orchestrator, scheduler and
  harness crates.
- Harness demo YAML for GPIO loopback, fanout and CAN heartbeats.
- Harness schema, timing and signal-vocabulary documentation.
- CAN pad decoding and a CAN frame log.

## [0.1.0] - 2026-12-08

### Added

- Virtual-time `generate` and scheduled `fault inject`.
- YAML scenario schema version 2, lockstep engine, and trace `replay`.
- `decode`, `measure` and `trigger`, including I2C, SPI, UART, PWM and
  CAN.
- Laboratory HAL, bit-banged I2C/SPI, host I2C/SPI device models, and
  `i2c` / `spi` CLI.
- Pin-level `can encode` and `can bridge`.
- `generate noise`.
- GitHub Actions CI, `make check-sil`, Debian packaging, and the
  `qemu-eabivle-sil` binary name.
- MkDocs documentation site, later replaced by the HTML docs.

## [0.0.1] - 2026-12-08

### Added

- First working build, split from the QEMU fork `tools/qemu-sil`.
- Protocol v2 client, pin and analog lab, immediate fault inject,
  capture to JSONL/CSV/VCD/`.qsi`/Sigrok, waveform generate, YAML v1
  scenarios and JUnit.
