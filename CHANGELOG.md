# Changelog

All notable changes to this repository. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/). The crates are
at version 0.1.0 and unpublished. Nothing has been released or tagged.

## [Unreleased]

### Added

- `README.md` and `docs/`: architecture, building, compatibility,
  capabilities, fidelity and development documentation.
- `make check-sil QEMU_BIN=…`: a smoke test against a real e200 fork
  QEMU. It checks HELLO/READY, the pin inventory, explicit rejection of
  unknown names, and QMP status and quit, and writes JUnit and logs to
  `target/check-sil`.
- `make release` (workspace release build) and `make fmt-fix`.
- `Makefile` path overrides `SIL_SRC`, `QEMU_SRC`, `QEMU_BUILD`,
  `QEMU_BIN` and `SIL_BIN`. A missing dependency now stops the target
  with recipe status 77.
- `Makefile.include` targets `qemu-sil-fmt` and `check-qemu-sil-smoke`.
- GitHub Actions CI: fmt, clippy, test and release build on Rust 1.83
  and stable, with log and JUnit artifacts. The QEMU smoke job runs only
  when a QEMU binary is provided, and is otherwise reported as skipped.
- SPDX `GPL-2.0-or-later` lines in every Rust source file.

### Changed

- `LICENSE` is now the GNU GPL version 2 text. It replaces the MIT
  template, matching the `GPL-2.0-or-later` license the code was first
  published under. For the evidence, see `docs/development.md`.
- `Makefile.include` no longer assumes `tools/qemu-sil` in a QEMU tree.
  It defaults `SIL_SRC` to its own directory and accepts an absolute
  override.
- `make check` and `make clippy` pass `--all-features`.

### Fixed

- `docs/protocol.md` linked to the protocol authority by a relative path
  that only worked inside the QEMU tree. It now links to GitHub, pinned
  to dapperfu/qemu `9dea69cf2b`.

## 2026-12-08: split from the QEMU fork

- The workspace (`qsi-protocol`, `qsi-client`, `qsi-signal`,
  `qsi-capture`, `qsi-test`, `qemu-sil`) was imported unchanged from
  dapperfu/qemu `d22d5028f6` (`tools/qemu-sil`).
- rustfmt and clippy fixes, `CLAUDE.md`, `HANDOFF.md`, the development
  plan, and the shared Cursor rules submodule were added.
