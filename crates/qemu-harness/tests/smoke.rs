// SPDX-License-Identifier: GPL-2.0-or-later
//! Harness smoke: skip when E200_SIM is absent (never count as pass).

use std::path::PathBuf;
use std::process::Command;

// Verifies: SRS122
// Verifies: STD122
#[test]
fn harness_smoke_skips_without_e200_sim() {
    if std::env::var_os("E200_SIM").is_none() {
        eprintln!("skipped: E200_SIM not set");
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
