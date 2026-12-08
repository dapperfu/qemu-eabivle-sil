# SPDX-License-Identifier: GPL-2.0-or-later
#
# Build and check the qemu-sil laboratory client.
#
# Standalone repository github.com/dapperfu/qemu-eabivle-sil. It pairs
# with the e200 QEMU fork (github.com/dapperfu/qemu, branch
# e200-vle-mpc5744p) but does not need its source: building needs only
# Cargo, and only check-sil needs a built qemu-system-ppc.
#
#   make                  release CLI -> target/release/qemu-sil
#   make release          cargo build --workspace --release
#   make check            cargo test --workspace --all-features
#   make clippy           clippy on all targets, warnings are errors
#   make fmt              rustfmt check; fails on unformatted code
#   make fmt-fix          rustfmt in place
#   make check-sil        smoke test against a running QEMU (see below)
#   make clean
#
# Every path below can be overridden on the command line (plan Phase 1),
# for example: make check-sil QEMU_BIN=/path/to/qemu-system-ppc
#
# Exit status of a recipe: 0 pass, 1 test failure, 77 missing dependency
# (a tool, binary or checkout is absent; nothing was tested). make itself
# reports the recipe status as "Error 77".

# This file's directory, captured before any include changes MAKEFILE_LIST.
sil_makefile_dir := $(patsubst %/,%,$(dir $(abspath $(lastword $(MAKEFILE_LIST)))))

SIL_SRC ?= $(sil_makefile_dir)
QEMU_SRC ?= /projects/qemu
QEMU_BUILD ?= $(QEMU_SRC)/build-e200
QEMU_BIN ?= $(QEMU_BUILD)/qemu-system-ppc

CARGO ?= cargo
# Keep Cargo output in this checkout even when the environment exports
# another CARGO_TARGET_DIR (for example a CI or sandbox cache).
override CARGO_TARGET_DIR := $(SIL_SRC)/target
export CARGO_TARGET_DIR

# release is the default for the CLI people run.
PROFILE ?= release
ifeq ($(PROFILE),release)
CARGO_PROFILE_FLAG := --release
else
CARGO_PROFILE_FLAG :=
endif

SIL_BIN ?= $(CARGO_TARGET_DIR)/$(PROFILE)/qemu-sil

# check-sil settings. SIL_TIMEOUT bounds host waits for QEMU's sockets and
# each client call, in seconds; it is a connection watchdog, not a
# simulation delay. Artifacts (logs, JUnit) go to SIL_ARTIFACTS.
SIL_MACHINE ?= devkit-mpc5744p
SIL_TIMEOUT ?= 30
SIL_ARTIFACTS ?= $(CARGO_TARGET_DIR)/check-sil

SIL_EXIT_MISSING := 77
MANIFEST := --manifest-path $(SIL_SRC)/Cargo.toml

# First recipe line of every Cargo target.
define require_cargo
@command -v $(firstword $(CARGO)) >/dev/null 2>&1 || { \
  echo "$@: missing dependency: '$(firstword $(CARGO))' not found;" \
       "install Rust 1.83 or later (https://rustup.rs) or pass CARGO=" >&2; \
  exit $(SIL_EXIT_MISSING); }
endef

.PHONY: all qemu-sil release check test clippy fmt fmt-fix check-sil \
	clean help
all: qemu-sil

qemu-sil:
	$(require_cargo)
	$(CARGO) build $(MANIFEST) $(CARGO_PROFILE_FLAG) -p qemu-sil

release:
	$(require_cargo)
	$(CARGO) build $(MANIFEST) --workspace --release

check test:
	$(require_cargo)
	$(CARGO) test $(MANIFEST) --workspace --all-features

clippy:
	$(require_cargo)
	$(CARGO) clippy $(MANIFEST) --workspace --all-targets --all-features \
		-- -D warnings

fmt:
	$(require_cargo)
	$(CARGO) fmt $(MANIFEST) --all -- --check

fmt-fix:
	$(require_cargo)
	$(CARGO) fmt $(MANIFEST) --all

# Smoke test of the client against the e200 fork's SIL bridge. It boots
# $(SIL_MACHINE) without firmware (the core stays halted; the bridge and
# board nets still answer), then checks over the real sockets:
#   hello-ready            HELLO returns a READY summary (info)
#   pin-inventory          READY names resolve and list (pin list)
#   unknown-name-rejected  a name READY does not list is an explicit error
#   qmp-status, qmp-quit   QMP lifecycle; QEMU then exits with status 0
# Sockets live in a short mktemp directory (Unix socket paths must be
# under 108 bytes). Results: $(SIL_ARTIFACTS)/junit.xml plus logs.
# SIL_BIN given on the command line or environment is used as is;
# otherwise the CLI is built first.
check-sil: $(if $(filter file,$(origin SIL_BIN)),qemu-sil)
	@if [ ! -x "$(QEMU_BIN)" ]; then \
	  echo "check-sil: missing dependency: QEMU_BIN=$(QEMU_BIN) is not an executable file" >&2; \
	  echo "check-sil: build qemu-system-ppc from github.com/dapperfu/qemu" \
	       "(branch e200-vle-mpc5744p; docs/building.md), then run" \
	       "make check-sil QEMU_BIN=/path/to/qemu-system-ppc" >&2; \
	  exit $(SIL_EXIT_MISSING); \
	fi; \
	if [ ! -x "$(SIL_BIN)" ]; then \
	  echo "check-sil: missing dependency: SIL_BIN=$(SIL_BIN) is not an executable file;" \
	       "run make qemu-sil or pass SIL_BIN=" >&2; \
	  exit $(SIL_EXIT_MISSING); \
	fi; \
	command -v timeout >/dev/null 2>&1 || { \
	  echo "check-sil: missing dependency: timeout (GNU coreutils)" >&2; \
	  exit $(SIL_EXIT_MISSING); }; \
	art='$(SIL_ARTIFACTS)'; rm -rf "$${art:?}"; mkdir -p "$$art"; \
	run=$$(mktemp -d /tmp/qsil.XXXXXX); qpid=; \
	trap 'if [ -n "$$qpid" ]; then kill $$qpid 2>/dev/null; fi; rm -rf "$${run:?}"' EXIT; \
	pass=0; nfail=0; : >"$$art/cases.xml"; \
	tc() { \
	  if [ "$$2" -eq 0 ]; then \
	    echo "  <testcase classname=\"check-sil\" name=\"$$1\"/>" >>"$$art/cases.xml"; \
	    pass=$$((pass + 1)); echo "PASS: $$1"; \
	  else \
	    echo "  <testcase classname=\"check-sil\" name=\"$$1\"><failure message=\"$$3\"/></testcase>" >>"$$art/cases.xml"; \
	    nfail=$$((nfail + 1)); echo "FAIL: $$1: $$3"; \
	  fi; }; \
	finish() { \
	  { echo '<?xml version="1.0" encoding="UTF-8"?>'; \
	    echo "<testsuite name=\"check-sil\" tests=\"$$((pass + nfail))\" failures=\"$$nfail\">"; \
	    cat "$$art/cases.xml"; echo '</testsuite>'; } >"$$art/junit.xml"; \
	  rm -f "$$art/cases.xml"; \
	  echo "check-sil: $$pass passed, $$nfail failed; artifacts in $$art"; \
	  [ "$$nfail" -eq 0 ]; exit $$?; }; \
	sil() { timeout $(SIL_TIMEOUT) "$(SIL_BIN)" --socket "$$run/sil.sock" \
	  --qmp "$$run/qmp.sock" "$$@"; }; \
	"$(QEMU_BIN)" --version >"$$art/qemu-version.txt" 2>&1; \
	timeout $$(($(SIL_TIMEOUT) * 4)) "$(QEMU_BIN)" \
	  -M $(SIL_MACHINE),sil=sil \
	  -chardev socket,id=sil,path="$$run/sil.sock",server=on,wait=off \
	  -qmp unix:"$$run/qmp.sock",server=on,wait=off \
	  -icount shift=4,sleep=off -display none \
	  </dev/null >"$$art/qemu.log" 2>&1 & qpid=$$!; \
	n=0; up=0; \
	while kill -0 $$qpid 2>/dev/null && [ $$n -lt $$(($(SIL_TIMEOUT) * 10)) ]; do \
	  if [ -S "$$run/sil.sock" ] && [ -S "$$run/qmp.sock" ]; then up=1; break; fi; \
	  n=$$((n + 1)); sleep 0.1; \
	done; \
	if [ $$up -ne 1 ]; then \
	  tc qemu-start 1 "QEMU did not open its SIL and QMP sockets (qemu.log)"; \
	  finish; \
	fi; \
	tc qemu-start 0; \
	sil info >"$$art/info.txt" 2>&1 && grep -q 'map hash' "$$art/info.txt"; \
	tc hello-ready $$? "HELLO did not produce a READY summary (info.txt)"; \
	sil pin list >"$$art/pins.txt" 2>&1 && [ -s "$$art/pins.txt" ]; \
	tc pin-inventory $$? "pin list failed or was empty (pins.txt)"; \
	if sil pin get net:QSI_CHECK_NO_SUCH_NET >"$$art/unknown.txt" 2>&1; then r=1; \
	else grep -q 'no signal' "$$art/unknown.txt"; r=$$?; fi; \
	tc unknown-name-rejected $$r "an unknown name was not rejected explicitly (unknown.txt)"; \
	sil qmp status >"$$art/qmp-status.txt" 2>&1 && [ -s "$$art/qmp-status.txt" ]; \
	tc qmp-status $$? "QMP status failed (qmp-status.txt)"; \
	sil qmp quit >"$$art/qmp-quit.txt" 2>&1; \
	tc qmp-quit $$? "QMP quit failed (qmp-quit.txt)"; \
	wait $$qpid; r=$$?; qpid=; \
	tc qemu-exit $$r "QEMU did not exit with status 0 after quit (qemu.log)"; \
	finish

clean:
	$(require_cargo)
	$(CARGO) clean $(MANIFEST)
	rm -rf "$(CARGO_TARGET_DIR)"

help:
	@echo 'targets: all (qemu-sil), release, check, clippy, fmt, fmt-fix,'
	@echo '         check-sil, clean'
	@echo "SIL_SRC=$(SIL_SRC)"
	@echo "SIL_BIN=$(SIL_BIN)  PROFILE=$(PROFILE)"
	@echo "QEMU_SRC=$(QEMU_SRC)"
	@echo "QEMU_BUILD=$(QEMU_BUILD)"
	@echo "QEMU_BIN=$(QEMU_BIN)"
	@echo 'check-sil: 0 pass, 1 failure, 77 missing dependency'
