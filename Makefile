# SPDX-License-Identifier: GPL-2.0-or-later
#
# Build and package the e200 SIL laboratory client (qemu-eabivle-sil).
#
#   make                 release binary -> target/release/qemu-eabivle-sil
#   make check           workspace tests
#   make format          cargo fmt --check (fails on unformatted code)
#   make lint            cargo clippy -D warnings
#   make deb             Debian package -> target/dist/, installs under PREFIX
#   make install         stage or install under $(DESTDIR)$(PREFIX)
#   make clean           remove build output and packages
#
# The package installs to /opt/e200_toolchain, beside the e200 / VLE
# compiler toolchain, so one PATH entry covers both.

SIL_DIR := $(abspath $(dir $(lastword $(MAKEFILE_LIST))))
CARGO ?= cargo
# Keep the binary in-tree even when the environment exports another
# CARGO_TARGET_DIR (for example a CI or sandbox cache).
override CARGO_TARGET_DIR := $(SIL_DIR)/target
export CARGO_TARGET_DIR

# release is the default for the CLI people run; check uses debug.
PROFILE ?= release
ifeq ($(PROFILE),release)
CARGO_PROFILE_FLAG := --release
else
CARGO_PROFILE_FLAG :=
endif

# Cargo package (crate) that owns the CLI, and the binary it produces.
CLI_PACKAGE := qemu-sil
BIN_NAME := qemu-eabivle-sil
BIN := $(CARGO_TARGET_DIR)/$(PROFILE)/$(BIN_NAME)

# Install layout.
PREFIX ?= /opt/e200_toolchain
DESTDIR ?=
BINDIR := $(PREFIX)/bin
DOCDIR := $(PREFIX)/share/doc/$(BIN_NAME)
INSTALL ?= install

# Debian package. The version comes from the CLI crate's Cargo.toml.
DEB_NAME := $(BIN_NAME)
DEB_VERSION := $(shell sed -n 's/^version *= *"\(.*\)"/\1/p' \
	$(SIL_DIR)/crates/$(CLI_PACKAGE)/Cargo.toml | head -n 1)
DEB_REVISION ?= 1
DEB_ARCH ?= $(shell dpkg --print-architecture 2>/dev/null)
DEB_MAINTAINER ?= $(shell git -C $(SIL_DIR) config user.email 2>/dev/null)
DIST_DIR := $(CARGO_TARGET_DIR)/dist
DEB_ROOT := $(CARGO_TARGET_DIR)/deb/$(DEB_NAME)
DEB_FILE := $(DIST_DIR)/$(DEB_NAME)_$(DEB_VERSION)-$(DEB_REVISION)_$(DEB_ARCH).deb

.PHONY: all build qemu-sil check test clippy lint fmt format install deb \
	clean help
all: build

# qemu-sil is the target name the QEMU tree's Makefile.include calls.
build qemu-sil:
	$(CARGO) build --manifest-path $(SIL_DIR)/Cargo.toml --locked \
		$(CARGO_PROFILE_FLAG) -p $(CLI_PACKAGE)

check test:
	$(CARGO) test --manifest-path $(SIL_DIR)/Cargo.toml --workspace

clippy lint:
	$(CARGO) clippy --manifest-path $(SIL_DIR)/Cargo.toml \
		--workspace --all-targets -- -D warnings

# Checks only; does not rewrite files.
fmt format:
	$(CARGO) fmt --manifest-path $(SIL_DIR)/Cargo.toml --all -- --check

install: build
	$(INSTALL) -d $(DESTDIR)$(BINDIR) $(DESTDIR)$(DOCDIR)/examples
	$(INSTALL) -m 0755 $(BIN) $(DESTDIR)$(BINDIR)/$(BIN_NAME)
	$(INSTALL) -m 0644 $(SIL_DIR)/LICENSE $(DESTDIR)$(DOCDIR)/copyright
	$(INSTALL) -m 0644 $(SIL_DIR)/docs/protocol.md $(DESTDIR)$(DOCDIR)/
	$(INSTALL) -m 0644 $(SIL_DIR)/examples/*.yaml \
		$(DESTDIR)$(DOCDIR)/examples/

# Always a release build, staged under target/deb and packed with
# dpkg-deb. --root-owner-group makes the files root-owned without
# fakeroot.
deb:
	@command -v dpkg-deb >/dev/null || \
		{ echo 'make deb: dpkg-deb not found (install dpkg)' >&2; exit 1; }
	@test -n '$(DEB_VERSION)' || \
		{ echo 'make deb: no version in crates/$(CLI_PACKAGE)/Cargo.toml' >&2; exit 1; }
	rm -rf $(DEB_ROOT)
	$(MAKE) -f $(SIL_DIR)/Makefile install PROFILE=release \
		PREFIX=$(PREFIX) DESTDIR=$(DEB_ROOT)
	strip --strip-unneeded $(DEB_ROOT)$(BINDIR)/$(BIN_NAME)
	$(INSTALL) -d $(DEB_ROOT)/DEBIAN $(DIST_DIR)
	{ \
		echo 'Package: $(DEB_NAME)'; \
		echo 'Version: $(DEB_VERSION)-$(DEB_REVISION)'; \
		echo 'Architecture: $(DEB_ARCH)'; \
		echo 'Maintainer: $(DEB_MAINTAINER)'; \
		echo "Installed-Size: $$(du -sk --apparent-size --exclude=DEBIAN $(DEB_ROOT) | cut -f1)"; \
		echo 'Depends: libc6'; \
		echo 'Section: devel'; \
		echo 'Priority: optional'; \
		echo 'Description: CLI laboratory instrument for the e200 SIL harness'; \
		echo ' Drives pins, captures signals and runs YAML test scenarios'; \
		echo ' against the e200 QEMU software-in-the-loop bridge.'; \
		echo ' Installs under $(PREFIX).'; \
	} > $(DEB_ROOT)/DEBIAN/control
	dpkg-deb --build --root-owner-group $(DEB_ROOT) $(DEB_FILE)
	@echo "package: $(DEB_FILE)"

clean:
	$(CARGO) clean --manifest-path $(SIL_DIR)/Cargo.toml
	rm -rf $(CARGO_TARGET_DIR)

help:
	@echo 'targets: all (build), check, format, lint, install, deb, clean'
	@echo "binary:  $(BIN)"
	@echo "package: $(DEB_FILE)"
	@echo "PROFILE=$(PROFILE)  PREFIX=$(PREFIX)  DESTDIR=$(DESTDIR)"
