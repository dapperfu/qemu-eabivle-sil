// SPDX-License-Identifier: GPL-2.0-or-later
// e200 fork only. Not an upstream QEMU file.

//! `up` and `down` against a real QEMU, named by `QEMU_BIN`. Without it the
//! tests say that they were skipped.

use qsi_harness::HarnessConfig;
use qsi_orchestrator::{ControllerState, Orchestrator};

/// The netlist of the DEVKIT-MPC5744P (`info` prints it).
const MAP_HASH: &str = "5ba9b98e6deaec93";

/// A 32-bit big-endian PowerPC ELF file with four zero words in SRAM. The
/// core stays halted without a boot header, and the board nets answer.
fn write_elf(name: &str) -> String {
    let mut elf = b"\x7fELF\x01\x02\x01\0\0\0\0\0\0\0\0\0".to_vec();
    for half in [2u16, 20] {
        elf.extend(half.to_be_bytes());
    }
    for word in [1u32, 0x4000_0000, 52, 0, 0] {
        elf.extend(word.to_be_bytes());
    }
    for half in [52u16, 32, 1, 40, 0, 0] {
        elf.extend(half.to_be_bytes());
    }
    for word in [1u32, 84, 0x4000_0000, 0x4000_0000, 16, 16, 7, 4] {
        elf.extend(word.to_be_bytes());
    }
    elf.extend([0; 16]);
    let path = std::env::temp_dir().join(format!("qsi-{name}-{}.elf", std::process::id()));
    std::fs::write(&path, elf).unwrap();
    path.to_str().unwrap().to_string()
}

async fn up(name: &str, simulation: &str, controller: &str) -> Option<Orchestrator> {
    if std::env::var_os("QEMU_BIN").is_none() {
        eprintln!("skipped: QEMU_BIN not set");
        return None;
    }
    let elf = write_elf(name);
    let yaml = format!(
        "version: 1\nname: {name}-{}\nsimulation: {{{simulation}}}\ncontrollers:\n  ecu_a:\n    \
         machine: devkit-mpc5744p\n    firmware: '{elf}'\n    {controller}\n",
        std::process::id()
    );
    let cfg: HarnessConfig = serde_yaml::from_str(&yaml).unwrap();
    let mut orch = Orchestrator::new(cfg);
    orch.up().await.unwrap();
    std::fs::remove_file(elf).unwrap();
    Some(orch)
}

async fn check_runs(name: &str, simulation: &str, controller: &str) {
    let Some(mut orch) = up(name, simulation, controller).await else {
        return;
    };
    let h = &orch.controllers["ecu_a"];
    assert_eq!(h.state, ControllerState::Running, "{:?}", h.detail);
    assert!(h.qmp.is_some(), "no QMP");
    assert!(!h.client.as_ref().unwrap().ready().unwrap().nets.is_empty());
    let root = orch.paths.root.clone();
    orch.down().await.unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn up_running_freely() {
    check_runs("defaults", "mode: free", "").await;
}

#[tokio::test]
async fn up_in_lockstep() {
    check_runs("lockstep", "mode: fixed_step, on_disconnect: ignore", "").await;
}

#[tokio::test]
async fn up_in_strict_lockstep() {
    let hash = format!("map_hash: {MAP_HASH}");
    check_runs("strict", "mode: fixed_step", &hash).await;
}

#[tokio::test]
async fn a_failed_start_says_what_qemu_said() {
    let Some(orch) = up("bad", "mode: free", "map_hash: '0000000000000000'").await else {
        return;
    };
    let h = &orch.controllers["ecu_a"];
    assert_eq!(h.state, ControllerState::Failed);
    let detail = h.detail.as_deref().unwrap();
    assert!(detail.contains("map_mismatch"), "{detail}");
    std::fs::remove_dir_all(&orch.paths.root).unwrap();
}
