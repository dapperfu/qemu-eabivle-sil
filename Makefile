# SPDX-License-Identifier: GPL-2.0-or-later
#
# Build and check the qemu-sil laboratory client.
#
# Standalone repository github.com/dapperfu/qemu-eabivle-sil. It drives
# e200-sim, the simulator of the e200-rs repository, but does not need its
# source: building needs only Cargo, and only check-sil and
# check-determinism need a built e200-sim.
#
# Reference: plans/20261231_135615_e200-rs-backend.md, T10
#
#   make                  release CLI -> target/release/qemu-eabivle-sil
#   make release          cargo build --workspace --release
#   make check            cargo test --workspace --all-features
#   make clippy           clippy on all targets, warnings are errors
#   make fmt              rustfmt check; fails on unformatted code
#   make fmt-fix          rustfmt in place
#   make check-sil        smoke test against e200-sim (see below)
#   make format / lint    aliases of fmt / clippy
#   make install          install the CLI to $(LOCAL_BINDIR) (~/.local/bin)
#   make uninstall        remove the CLI from $(LOCAL_BINDIR)
#   make deb              Debian package -> target/dist/
#   make deb-install      sudo dpkg -i of the package built by make deb
#   make clean
#
# Every path below can be overridden on the command line (plan Phase 1),
# for example: make check-sil E200_SIM=/path/to/e200-sim
#
# Exit status of a recipe: 0 pass, 1 test failure, 77 missing dependency
# (a tool, binary or checkout is absent; nothing was tested). make itself
# reports the recipe status as "Error 77".

# This file's directory, captured before any include changes MAKEFILE_LIST.
sil_makefile_dir := $(patsubst %/,%,$(dir $(abspath $(lastword $(MAKEFILE_LIST)))))

SIL_SRC ?= $(sil_makefile_dir)
E200_RS_SRC ?= $(abspath $(SIL_SRC)/../e200-rs)
E200_SIM ?= $(E200_RS_SRC)/target/release/e200-sim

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

# Cargo package (crate) that owns the CLI, and the binary it produces.
CLI_PACKAGE := qemu-sil
ifeq ($(OS),Windows_NT)
EXE := .exe
endif
BIN_NAME := qemu-eabivle-sil$(EXE)
SIL_BIN ?= $(CARGO_TARGET_DIR)/$(PROFILE)/$(BIN_NAME)
BIN := $(SIL_BIN)

# User install layout. make install / uninstall use this directory.
LOCAL_BINDIR ?= $(HOME)/.local/bin

# Package install layout. The .deb installs to /opt/e200_toolchain, beside
# the e200 / VLE compiler toolchain, so one PATH entry covers both.
PREFIX ?= /opt/e200_toolchain
DESTDIR ?=
BINDIR := $(PREFIX)/bin
DOCDIR := $(PREFIX)/share/doc/$(BIN_NAME)
INSTALL ?= install

# Debian package. The artifact filename comes from Git provenance:
# <name>[-<tag>]~git<YYYYMMDD>.<commit>[.dirty].deb
# Control Version stays a Debian field: <crate>~git<YYYYMMDD>.<commit>[.dirty].
# Override DEB_VER on the command line to set the version outright.
# When several tags point at HEAD, pass DEB_TAG=<one of those tags>.
DEB_NAME := $(BIN_NAME)
DEB_TAG ?=
DEB_CARGO_VERSION := $(shell sed -n 's/^version *= *"\(.*\)"/\1/p' \
	$(SIL_SRC)/crates/$(CLI_PACKAGE)/Cargo.toml | head -n 1)
DEB_GIT_DATE := $(shell TZ=UTC git -C $(SIL_SRC) log -1 --date=format:%Y%m%d \
	--format=%cd 2>/dev/null)
DEB_GIT_COMMIT := $(shell git -C $(SIL_SRC) rev-parse --short=12 HEAD 2>/dev/null)
DEB_GIT_STAMP := $(if $(DEB_GIT_DATE),$(if $(DEB_GIT_COMMIT),$(DEB_GIT_DATE).$(DEB_GIT_COMMIT)))
DEB_GIT_DIRTY := $(shell test -n "$$(git -C $(SIL_SRC) status --porcelain 2>/dev/null)" \
	&& echo .dirty)
DEB_VER ?= $(DEB_CARGO_VERSION)$(if $(DEB_GIT_STAMP),~git$(DEB_GIT_STAMP)$(DEB_GIT_DIRTY))
DEB_ARCH ?= $(shell dpkg --print-architecture 2>/dev/null)
DEB_MAINTAINER ?= $(shell git -C $(SIL_SRC) config user.email 2>/dev/null)
DIST_DIR := $(CARGO_TARGET_DIR)/dist
DEB_ROOT := $(CARGO_TARGET_DIR)/deb/$(DEB_NAME)
DEB_FILENAME := $(shell $(SIL_SRC)/tools/deb-filename.sh --repo "$(SIL_SRC)" \
	--name "$(DEB_NAME)" $(if $(DEB_TAG),--tag "$(DEB_TAG)"))
DEB_FILE := $(DIST_DIR)/$(DEB_FILENAME)

# check-sil settings. SIL_TIMEOUT bounds host waits for the socket and
# each client call, in seconds; it is a connection watchdog, not a
# simulation delay. Artifacts (logs, JUnit) go to SIL_ARTIFACTS.
SIL_BOARD ?= DEVKIT-MPC5744P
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

.PHONY: all build qemu-sil release check test clippy lint fmt format \
	fmt-fix check-sil check-protocol check-gpio check-i2c check-spi \
	check-pwm check-analog check-faults check-replay check-determinism \
	check-hil check-matrix check-deb-filename install uninstall \
	install-prefix deb deb-install clean help
all: qemu-sil

# qemu-sil is the target name Makefile.include calls.
build qemu-sil:
	$(require_cargo)
	$(CARGO) build $(MANIFEST) --locked $(CARGO_PROFILE_FLAG) -p $(CLI_PACKAGE)

release:
	$(require_cargo)
	$(CARGO) build $(MANIFEST) --workspace --release

check test:
	$(require_cargo)
	$(CARGO) test $(MANIFEST) --workspace --all-features
	PYTHONPATH=$(SIL_SRC)/python python3 -m unittest qemu_sil.test_client
	sh $(SIL_SRC)/tools/test-deb-filename.sh

# Phase 18 matrix: each target runs real tests. Exit 77 when a dependency
# (e200-sim, HIL fixture) is absent — never a green placeholder.
check-protocol:
	$(require_cargo)
	$(CARGO) test $(MANIFEST) -p qsi-protocol --all-features

check-gpio:
	$(require_cargo)
	$(CARGO) test $(MANIFEST) -p qsi-backend-sil --test digital --all-features

check-i2c:
	$(require_cargo)
	$(CARGO) test $(MANIFEST) -p qsi-backend-sil --test i2c --all-features
	$(CARGO) test $(MANIFEST) -p qemu-sil --bin $(BIN_NAME) -- i2c::

check-spi:
	$(require_cargo)
	$(CARGO) test $(MANIFEST) -p qsi-backend-sil --test spi --all-features
	$(CARGO) test $(MANIFEST) -p qemu-sil --bin $(BIN_NAME) -- spi::

check-pwm:
	$(require_cargo)
	$(CARGO) test $(MANIFEST) -p qsi-signal --all-features
	$(CARGO) test $(MANIFEST) -p qsi-capture -- measure

check-analog:
	$(require_cargo)
	$(CARGO) test $(MANIFEST) -p qsi-protocol -- Microvolts Voltage
	$(CARGO) test $(MANIFEST) -p qsi-backend-sil --test digital -- analog

check-faults:
	$(require_cargo)
	$(CARGO) test $(MANIFEST) -p qemu-sil --bin $(BIN_NAME) -- fault::
	$(CARGO) test $(MANIFEST) -p qsi-backend-sil --test i2c -- stuck_sda
	$(CARGO) test $(MANIFEST) -p qsi-backend-sil --test spi -- miso_stuck

check-replay:
	$(require_cargo)
	$(CARGO) test $(MANIFEST) -p qsi-test -- replay
	$(CARGO) test $(MANIFEST) -p qemu-sil --bin $(BIN_NAME) -- replay::

# Boot DET_ELF twice, capture DET_PINS in lockstep for DET_DURATION of
# virtual time, and require identical captures.
DET_ELF ?= $(SIL_SRC)/third-party/DEVKIT-MPC5744P-Examples/examples/applications/LED_Blink_XCP_MPC5744P/LED_Blink_XCP_MPC5744P.elf
DET_PINS ?= led:LED_RED,led:LED_GREEN,led:LED_BLUE
DET_DURATION ?= 2s
# Configuration hash the board must have. Empty: read it from one boot.
DET_MAP_HASH ?=
check-determinism: $(if $(filter file,$(origin SIL_BIN)),qemu-sil)
	@sh $(SIL_SRC)/tools/check-determinism.sh "$(E200_SIM)" "$(SIL_BIN)" \
	  "$(DET_ELF)" "$(SIL_BOARD)" "$(CARGO_TARGET_DIR)/check-determinism" \
	  "$(DET_PINS)" "$(DET_DURATION)" "$(SIL_TIMEOUT)" "$(DET_MAP_HASH)"

check-hil:
	@if [ -z "$(HIL_CONFIG)" ]; then \
	  echo "check-hil: missing dependency: pass HIL_CONFIG=/path/to/fixture.yaml" \
	       "(Phase 15 HIL backend is not in this tree yet)" >&2; \
	  exit $(SIL_EXIT_MISSING); \
	fi
	@echo "check-hil: missing dependency: no HIL backend in this build (Phase 15)" >&2
	@exit $(SIL_EXIT_MISSING)

# Run every client-side check that does not need e200-sim or HIL.
check-matrix: check-protocol check-gpio check-i2c check-spi check-pwm \
	check-analog check-faults check-replay

check-deb-filename:
	sh $(SIL_SRC)/tools/test-deb-filename.sh

clippy lint:
	$(require_cargo)
	$(CARGO) clippy $(MANIFEST) --workspace --all-targets --all-features \
		-- -D warnings

fmt format:
	$(require_cargo)
	$(CARGO) fmt $(MANIFEST) --all -- --check

fmt-fix:
	$(require_cargo)
	$(CARGO) fmt $(MANIFEST) --all

# Smoke test of the client against e200-sim. It serves $(SIL_BOARD) with
# the firmware $(SIL_ELF)
# and checks over the real socket:
#   hello-ready            the session opens and has a map hash (info)
#   pin-inventory          the names of the board resolve and list
#   unknown-name-rejected  a name the board lacks is an explicit error
#   sim-status             run state and virtual time
#   run-exact              run --for advances by exactly that time
#   sim-reset              the device resets, virtual time goes on
# The socket lives in a short mktemp directory (Unix socket paths must be
# under 108 bytes); on Windows it is a port of 127.0.0.1. There, run it from
# an MSYS2 or Git Bash shell. SIL_TCP=1 takes the port on every host.
# Results: $(SIL_ARTIFACTS)/junit.xml plus logs.
# SIL_BIN given on the command line or environment is used as is;
# otherwise the CLI is built first.
SIL_ELF ?= $(DET_ELF)
check-sil: $(if $(filter file,$(origin SIL_BIN)),qemu-sil)
	@if [ ! -x "$(E200_SIM)" ]; then \
	  echo "check-sil: missing dependency: E200_SIM=$(E200_SIM) is not an executable file" >&2; \
	  echo "check-sil: build e200-rs (cargo build --release), then run" \
	       "make check-sil E200_SIM=/path/to/e200-sim" >&2; \
	  exit $(SIL_EXIT_MISSING); \
	fi; \
	if [ ! -x "$(SIL_BIN)" ]; then \
	  echo "check-sil: missing dependency: SIL_BIN=$(SIL_BIN) is not an executable file;" \
	       "run make qemu-sil or pass SIL_BIN=" >&2; \
	  exit $(SIL_EXIT_MISSING); \
	fi; \
	if [ ! -f "$(SIL_ELF)" ]; then \
	  echo "check-sil: missing dependency: SIL_ELF=$(SIL_ELF) is not a file" >&2; \
	  exit $(SIL_EXIT_MISSING); \
	fi; \
	command -v timeout >/dev/null 2>&1 || { \
	  echo "check-sil: missing dependency: timeout (GNU coreutils)" >&2; \
	  exit $(SIL_EXIT_MISSING); }; \
	art='$(SIL_ARTIFACTS)'; rm -rf "$${art:?}"; mkdir -p "$$art"; \
	run=$$(mktemp -d /tmp/qsil.XXXXXX); spid=; sil_addr=; \
	. "$(SIL_SRC)/tools/sockets.sh"; sil_listen "$$run"; \
	trap 'if [ -n "$$spid" ]; then kill $$spid 2>/dev/null; fi; rm -rf "$${run:?}"' EXIT; \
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
	sil() { timeout $(SIL_TIMEOUT) "$(SIL_BIN)" --socket "$$sil_addr" "$$@"; }; \
	now() { sil time | sed -n 's/^simulation_time_ns //p'; }; \
	"$(E200_SIM)" --version >"$$art/e200-sim-version.txt" 2>&1; \
	timeout $$(($(SIL_TIMEOUT) * 4)) "$(E200_SIM)" serve "$(SIL_ELF)" \
	  --board $(SIL_BOARD) $$sil_flag "$$sil_at" \
	  </dev/null >"$$art/e200-sim.log" 2>&1 & spid=$$!; \
	n=0; up=0; \
	while kill -0 $$spid 2>/dev/null && [ $$n -lt $$(($(SIL_TIMEOUT) * 10)) ]; do \
	  if sil_addr=$$(sil_announced "$$art/e200-sim.log"); then up=1; break; fi; \
	  n=$$((n + 1)); sleep 0.1; \
	done; \
	if [ $$up -ne 1 ]; then \
	  tc sim-start 1 "e200-sim did not open its socket (e200-sim.log)"; \
	  finish; \
	fi; \
	tc sim-start 0; \
	sil info >"$$art/info.txt" 2>&1 && grep -q 'map hash' "$$art/info.txt"; \
	tc hello-ready $$? "the session did not open (info.txt)"; \
	sil pin list >"$$art/pins.txt" 2>&1 && [ -s "$$art/pins.txt" ]; \
	tc pin-inventory $$? "pin list failed or was empty (pins.txt)"; \
	if sil pin get net:QSI_CHECK_NO_SUCH_NET >"$$art/unknown.txt" 2>&1; then r=1; \
	else grep -q 'no signal' "$$art/unknown.txt"; r=$$?; fi; \
	tc unknown-name-rejected $$r "an unknown name was not rejected explicitly (unknown.txt)"; \
	sil sim status >"$$art/sim-status.txt" 2>&1 && grep -q '^state ' "$$art/sim-status.txt"; \
	tc sim-status $$? "sim status failed (sim-status.txt)"; \
	t0=$$(now); sil run --for 5ms >"$$art/run.txt" 2>&1; t1=$$(now); \
	[ "$$((t1 - t0))" -eq 5000000 ]; \
	tc run-exact $$? "run --for 5ms did not advance by 5 ms (run.txt)"; \
	sil sim reset >"$$art/sim-reset.txt" 2>&1 && [ "$$(now)" = "$$t1" ]; \
	tc sim-reset $$? "sim reset failed or moved the time (sim-reset.txt)"; \
	finish

install: build
	$(INSTALL) -d $(LOCAL_BINDIR)
	$(INSTALL) -m 0755 $(BIN) $(LOCAL_BINDIR)/$(BIN_NAME)

uninstall:
	rm -f $(LOCAL_BINDIR)/$(BIN_NAME)

# Stage the package tree under $(DESTDIR)$(PREFIX). Used by make deb.
install-prefix: build
	$(INSTALL) -d $(DESTDIR)$(BINDIR) $(DESTDIR)$(DOCDIR)/examples
	$(INSTALL) -m 0755 $(BIN) $(DESTDIR)$(BINDIR)/$(BIN_NAME)
	$(INSTALL) -m 0644 $(SIL_SRC)/LICENSE $(DESTDIR)$(DOCDIR)/copyright
	$(INSTALL) -m 0644 $(SIL_SRC)/docs/protocol.html $(DESTDIR)$(DOCDIR)/
	$(INSTALL) -m 0644 $(SIL_SRC)/examples/*.yaml \
		$(DESTDIR)$(DOCDIR)/examples/

# Always a release build, staged under target/deb and packed with
# dpkg-deb. --root-owner-group makes the files root-owned without
# fakeroot.
deb:
	@command -v dpkg-deb >/dev/null || \
		{ echo 'make deb: dpkg-deb not found (install dpkg)' >&2; exit 1; }
	@test -n '$(DEB_VER)' || \
		{ echo 'make deb: empty DEB_VER (set DEB_VER= or fix crates/$(CLI_PACKAGE)/Cargo.toml)' >&2; exit 1; }
	@test -n '$(DEB_FILENAME)' || \
		{ echo 'make deb: empty Debian filename (Git metadata missing or tags unresolved)' >&2; exit 1; }
	rm -rf $(DEB_ROOT)
	$(MAKE) -f $(SIL_SRC)/Makefile install-prefix PROFILE=release \
		PREFIX=$(PREFIX) DESTDIR=$(DEB_ROOT)
	strip --strip-unneeded $(DEB_ROOT)$(BINDIR)/$(BIN_NAME)
	$(INSTALL) -d $(DEB_ROOT)/DEBIAN $(DIST_DIR)
	{ \
		echo 'Package: $(DEB_NAME)'; \
		echo 'Version: $(DEB_VER)'; \
		echo 'Architecture: $(DEB_ARCH)'; \
		echo 'Maintainer: $(DEB_MAINTAINER)'; \
		echo "Installed-Size: $$(du -sk --apparent-size --exclude=DEBIAN $(DEB_ROOT) | cut -f1)"; \
		echo 'Depends: libc6'; \
		echo 'Section: devel'; \
		echo 'Priority: optional'; \
		echo 'Description: CLI laboratory instrument for the e200 simulator'; \
		echo ' Drives pins, captures signals and runs YAML test scenarios'; \
		echo ' against e200-sim, software in the loop.'; \
		echo ' Installs under $(PREFIX).'; \
	} > $(DEB_ROOT)/DEBIAN/control
	dpkg-deb --build --root-owner-group $(DEB_ROOT) $(DEB_FILE)
	@echo "package: $(DEB_FILE)"

deb-install: deb
	@command -v sudo >/dev/null || \
		{ echo 'make deb-install: sudo not found' >&2; exit 1; }
	sudo dpkg -i $(DEB_FILE)

clean:
	$(require_cargo)
	$(CARGO) clean $(MANIFEST)
	rm -rf "$(CARGO_TARGET_DIR)"

help:
	@echo 'targets: all (qemu-sil), release, check, clippy (lint), fmt (format),'
	@echo '         fmt-fix, check-sil, check-matrix, install, uninstall, deb,'
	@echo '         deb-install, clean'
	@echo '         check-protocol, check-gpio, check-i2c, check-spi, check-pwm,'
	@echo '         check-analog, check-faults, check-replay, check-determinism, check-hil'
	@echo '         check-deb-filename'
	@echo '         strictdoc-init, strictdoc-validate, strictdoc-generate,'
	@echo '         strictdoc-export, strictdoc-serve, strictdoc-tree, strictdoc-help'
	@echo "package: $(DEB_FILE)  DEB_VER=$(DEB_VER)  PREFIX=$(PREFIX)"
	@echo "LOCAL_BINDIR=$(LOCAL_BINDIR)"
	@echo "SIL_SRC=$(SIL_SRC)"
	@echo "SIL_BIN=$(SIL_BIN)  PROFILE=$(PROFILE)"
	@echo "E200_SIM=$(E200_SIM)"
	@echo 'check-*: 0 pass, 1 failure, 77 missing dependency'

include $(SIL_SRC)/strictdoc.mk
