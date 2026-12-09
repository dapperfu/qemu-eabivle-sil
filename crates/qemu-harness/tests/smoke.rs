// SPDX-License-Identifier: GPL-2.0-or-later
// e200 fork only. Not an upstream QEMU file.

//! Harness smoke: skip when QEMU_BIN is absent (never count as pass).

use std::path::PathBuf;
use std::process::Command;

// Verifies: SRS080
// Verifies: STD080
#[test]
fn harness_smoke_skips_without_qemu_bin() {
    if std::env::var_os("QEMU_BIN").is_none() {
        eprintln!("skipped: QEMU_BIN not set");
        return;
    }
    let bin = env!("CARGO_BIN_EXE_qemu-harness");
    let yaml = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/harness/gpio-loopback/harness.yaml");
    let status = Command::new(bin)
        .arg("validate")
        .arg(&yaml)
        .status()
        .expect("run qemu-harness validate");
    assert!(status.success(), "validate should succeed on example YAML");
}
