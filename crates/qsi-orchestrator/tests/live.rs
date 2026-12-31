// SPDX-License-Identifier: GPL-2.0-or-later

//! `up` and `down` against a real simulator, named by `E200_SIM`. Without it the
//! tests say that they were skipped.

use qsi_harness::HarnessConfig;
use qsi_orchestrator::{ControllerState, Orchestrator};

/// Where the MPC5744P looks for a boot header.
const FLASH: u32 = 0x00FA_0000;

/// A 32-bit big-endian PowerPC ELF file: a boot header that starts core 0
/// at the endless loop behind it.
fn write_elf(name: &str) -> String {
    let code = [0x015A_0000u32, FLASH + 8, 0x7800_0000, 0];
    let size = 4 * code.len() as u32;
    let mut elf = b"\x7fELF\x01\x02\x01\0\0\0\0\0\0\0\0\0".to_vec();
    for half in [2u16, 20] {
        elf.extend(half.to_be_bytes());
    }
    for word in [1u32, FLASH + 8, 52, 0, 0] {
        elf.extend(word.to_be_bytes());
    }
    for half in [52u16, 32, 1, 40, 0, 0] {
        elf.extend(half.to_be_bytes());
    }
    for word in [1u32, 84, FLASH, FLASH, size, size, 5, 4] {
        elf.extend(word.to_be_bytes());
    }
    for word in code {
        elf.extend(word.to_be_bytes());
    }
    let path = std::env::temp_dir().join(format!("qsi-{name}-{}.elf", std::process::id()));
    std::fs::write(&path, elf).unwrap();
    path.to_str().unwrap().to_string()
}

async fn up(name: &str, simulation: &str, controller: &str) -> Option<Orchestrator> {
    if std::env::var_os("E200_SIM").is_none() {
        eprintln!("skipped: E200_SIM not set");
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
async fn a_board_with_another_hash_is_refused() {
    let Some(orch) = up("bad", "mode: free", "map_hash: '0000000000000000'").await else {
        return;
    };
    let h = &orch.controllers["ecu_a"];
    assert_eq!(h.state, ControllerState::Failed);
    let detail = h.detail.as_deref().unwrap();
    assert!(detail.contains("map_mismatch"), "{detail}");
    std::fs::remove_dir_all(&orch.paths.root).unwrap();
}
