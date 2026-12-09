# Building and testing

## Requirements

- Rust 1.83 or later (the workspace `rust-version`) with Cargo,
  `rustfmt` and `clippy`.
- GNU make.
- For `check-sil` only: GNU coreutils `timeout`, and a `qemu-system-ppc`
  built from the e200 fork (below).

The committed `Cargo.lock` currently resolves some dependencies to
versions that need a newer Rust than 1.83 (`indexmap 2.14.2`, for
example). With Rust 1.83's Cargo, re-resolve first by running
`CARGO_RESOLVER_INCOMPATIBLE_RUST_VERSIONS=fallback cargo generate-lockfile`
with any Cargo 1.84 or later. CI does this in its MSRV job.

## Make targets

| Target | Runs |
| --- | --- |
| `make` / `make qemu-sil` | `cargo build --release -p qemu-sil` → `target/release/qemu-sil` |
| `make release` | `cargo build --workspace --release` |
| `make check` (or `test`) | `cargo test --workspace --all-features` |
| `make clippy` | `cargo clippy --workspace --all-targets --all-features -- -D warnings` |
| `make fmt` | `cargo fmt --all -- --check`: checks formatting and fails on any difference; changes nothing |
| `make fmt-fix` | `cargo fmt --all`: formats in place |
| `make check-sil` | Smoke test against a real QEMU (below) |
| `make clean` | `cargo clean` and removes `target/` |
| `make help` | Prints the targets and the resolved paths |

Cargo output always goes to `target/` in this checkout. The Makefile
overrides any `CARGO_TARGET_DIR` from the environment. `PROFILE=debug`
builds the CLI without `--release`.

### Exit status

A recipe exits with 0 on pass, 1 on a test failure, and 77 when a
dependency is missing (no `cargo`, no `QEMU_BIN`, no `SIL_BIN`, no
`timeout`). With 77, nothing was tested. `make` itself always exits with 2
on a failed recipe and prints the recipe's status as `Error 77` or
`Error 1`.

### Path overrides

These follow plan Phase 1. Any of them can be set on the command line.

| Variable | Default |
| --- | --- |
| `SIL_SRC` | the directory that contains the Makefile |
| `SIL_BIN` | `$(SIL_SRC)/target/$(PROFILE)/qemu-sil` |
| `QEMU_SRC` | `/projects/qemu` |
| `QEMU_BUILD` | `$(QEMU_SRC)/build-e200` |
| `QEMU_BIN` | `$(QEMU_BUILD)/qemu-system-ppc` |
| `SIL_MACHINE` | `devkit-mpc5744p` (`check-sil`) |
| `SIL_TIMEOUT` | `30` seconds (`check-sil`): a host watchdog for socket setup and each client call, not a simulated delay |
| `SIL_ARTIFACTS` | `$(SIL_SRC)/target/check-sil` |
| `CARGO` | `cargo` (for example `CARGO="cargo +1.83.0"`) |

## Building QEMU

```bash
git clone -b e200-vle-mpc5744p https://github.com/dapperfu/qemu
cd qemu
mkdir -p build-e200 && cd build-e200
../configure --target-list=ppc-softmmu
make -j"$(nproc)"
```

## `make check-sil`

```bash
make check-sil QEMU_BIN=/path/to/qemu-system-ppc
```

This boots `$(SIL_MACHINE)` without firmware. The core stays halted, but
the bridge and the board nets still answer. Over the real sockets, it
checks:

| Case | Passes when |
| --- | --- |
| `qemu-start` | QEMU opens its SIL and QMP sockets |
| `hello-ready` | `qemu-sil info` gets a `READY` summary |
| `pin-inventory` | `qemu-sil pin list` lists the `READY` inventory |
| `unknown-name-rejected` | a name that `READY` does not list fails with an explicit error |
| `qmp-status` | `qemu-sil qmp status` answers |
| `qmp-quit` | `qemu-sil qmp quit` succeeds |
| `qemu-exit` | QEMU then exits with status 0 |

The results are in `$(SIL_ARTIFACTS)/junit.xml`, with the QEMU log, the
QEMU version and each command's output. The sockets are created in a
short `mktemp -d /tmp/qsil.XXXXXX` directory, because Unix socket paths
must be shorter than 108 bytes.

`check-sil` does not run firmware, so it does not exercise stimuli,
capture or scenarios. Firmware end-to-end checks are still in the QEMU
tree (`make -C tests/e200 check-sil`, which uses the Python reference
client).

### Phase 18 check targets

Each target runs real unit or integration tests. Exit status is 0 on
pass, 1 on failure, and **77** when a dependency is missing (never a
green placeholder).

| Target | What it runs |
| --- | --- |
| `check-protocol` | `qsi-protocol` tests |
| `check-gpio` | `qsi-backend-sil` digital HAL tests |
| `check-i2c` | `SilI2c` fake-bridge tests + CLI parse tests |
| `check-spi` | `SilSpi` fake-bridge tests + CLI parse tests |
| `check-pwm` | `qsi-signal` + capture measure tests |
| `check-analog` | protocol voltage units + analog-related HAL tests |
| `check-faults` | CLI fault scheduling + stuck-line bus tests |
| `check-replay` | `qsi-test` replay + e2e |
| `check-matrix` | all of the above (no QEMU required) |
| `check-determinism` | **77** until a client dual-run harness exists (use QEMU `tests/e200`) |
| `check-hil HIL_CONFIG=…` | **77** — Phase 15 HIL backend not in this tree |

`make check-sil` remains the smoke test against a live `qemu-system-ppc`.

## Using the client from the QEMU tree

`Makefile.include` lets a QEMU fork tree build and test this client
without vendoring it. In the QEMU top-level Makefile, point `SIL_SRC` at
an absolute path to a checkout of this repository:

```make
SIL_SRC ?= /projects/qemu-eabivle-sil
-include $(SIL_SRC)/Makefile.include
```

| QEMU-tree target | Runs here |
| --- | --- |
| `qemu-sil` | `make qemu-sil PROFILE=release` |
| `check-qemu-sil` | `make check` |
| `qemu-sil-clippy` | `make clippy` |
| `qemu-sil-fmt` | `make fmt` |
| `qemu-sil-clean` | `make clean` |
| `check-qemu-sil-smoke` | `make check-sil QEMU_BIN=$(BUILD_DIR)/qemu-system-ppc` |

A relative `SIL_SRC`, an `SIL_SRC` that is not a checkout of this
repository, or a missing `cargo` (`SIL_CARGO`) stops the target with a
message saying what to install or pass, and recipe status 77. Cargo
output stays in `$(SIL_SRC)/target`.

With `-include`, a missing checkout leaves these targets undefined
(`No rule to make target 'qemu-sil'`). To report that case explicitly
instead, the QEMU Makefile can add a fallback:

```make
ifeq ($(wildcard $(SIL_SRC)/Makefile.include),)
qemu-sil check-qemu-sil qemu-sil-clippy qemu-sil-fmt qemu-sil-clean check-qemu-sil-smoke:
	@echo "$@: missing dependency: no qemu-eabivle-sil checkout at SIL_SRC=$(SIL_SRC)" >&2
	@echo "$@: git clone https://github.com/dapperfu/qemu-eabivle-sil and pass SIL_SRC=/absolute/path" >&2
	@exit 77
endif
```

Those QEMU-side edits belong to the QEMU fork (handoff item 2). At commit
`9dea69cf2b`, the fork still carries the old in-tree copy in
`tools/qemu-sil`, and its Makefile includes it unconditionally
(`include $(SRC_PATH)/tools/qemu-sil/Makefile.include`). When that copy is
removed, `make` in the QEMU tree fails until the include is replaced as
shown above.
