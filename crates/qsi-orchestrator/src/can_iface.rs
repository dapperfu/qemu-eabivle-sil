// SPDX-License-Identifier: GPL-2.0-or-later
// e200 fork only. Not an upstream QEMU file.

//! Validate host CAN interfaces. Never create or delete them.
//!
//! Linux has SocketCAN interfaces to look at. Elsewhere the channel belongs
//! to vcan-rs, and QEMU is what finds out: it exits and names the channel
//! when it cannot join it.

use crate::OrchestratorError;
#[cfg(target_os = "linux")]
use std::process::Command;

#[cfg(target_os = "linux")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SocketCanStatus {
    pub name: String,
    pub exists: bool,
    pub up: bool,
}

/// Check that a SocketCAN interface exists and is UP (userspace; no sudo).
// Implements: SRS111
#[cfg(target_os = "linux")]
pub fn check_socketcan_up(iface: &str) -> Result<SocketCanStatus, OrchestratorError> {
    if iface.trim().is_empty() {
        return Err(OrchestratorError::Message(
            "SocketCAN interface name must not be empty".into(),
        ));
    }
    // Prefer `ip -j link show` when available; fall back to /sys.
    if let Ok(status) = check_via_ip(iface) {
        return Ok(status);
    }
    check_via_sysfs(iface)
}

#[cfg(target_os = "linux")]
fn check_via_ip(iface: &str) -> Result<SocketCanStatus, OrchestratorError> {
    let output = Command::new("ip")
        .args(["-j", "link", "show", "dev", iface])
        .output()
        .map_err(|e| OrchestratorError::Message(format!("failed to run ip: {e}")))?;
    if !output.status.success() {
        return Ok(SocketCanStatus {
            name: iface.to_string(),
            exists: false,
            up: false,
        });
    }
    let text = String::from_utf8_lossy(&output.stdout);
    // Minimal parse: look for "UP" in flags without full JSON dependency.
    let exists = !text.trim().is_empty();
    let up = text.contains("\"UP\"") || text.contains(",UP") || text.contains("[UP");
    Ok(SocketCanStatus {
        name: iface.to_string(),
        exists,
        up: exists && up,
    })
}

#[cfg(target_os = "linux")]
fn check_via_sysfs(iface: &str) -> Result<SocketCanStatus, OrchestratorError> {
    let path = format!("/sys/class/net/{iface}");
    let exists = std::path::Path::new(&path).exists();
    if !exists {
        return Ok(SocketCanStatus {
            name: iface.to_string(),
            exists: false,
            up: false,
        });
    }
    let operstate = std::fs::read_to_string(format!("{path}/operstate")).unwrap_or_default();
    let flags = std::fs::read_to_string(format!("{path}/flags")).unwrap_or_default();
    // IFF_UP is bit 0.
    let up_flag = flags
        .trim()
        .strip_prefix("0x")
        .and_then(|h| u32::from_str_radix(h, 16).ok())
        .map(|f| f & 1 != 0)
        .unwrap_or(false);
    let up = up_flag || operstate.trim() == "up";
    Ok(SocketCanStatus {
        name: iface.to_string(),
        exists: true,
        up,
    })
}

/// QEMU reports a channel it cannot join; see the module's text.
#[cfg(not(target_os = "linux"))]
pub fn require_socketcan_up(_iface: &str) -> Result<(), OrchestratorError> {
    Ok(())
}

/// Require the interface to exist and be up; return a clear error otherwise.
#[cfg(target_os = "linux")]
pub fn require_socketcan_up(iface: &str) -> Result<(), OrchestratorError> {
    let st = check_socketcan_up(iface)?;
    if !st.exists {
        return Err(OrchestratorError::Message(format!(
            "SocketCAN interface `{iface}` does not exist; create it on the host \
             (for example `ip link add dev {iface} type vcan && ip link set up {iface}`) \
             before running the harness; the harness never creates interfaces"
        )));
    }
    if !st.up {
        return Err(OrchestratorError::Message(format!(
            "SocketCAN interface `{iface}` exists but is not up; run \
             `ip link set up {iface}` on the host; the harness never modifies interfaces"
        )));
    }
    Ok(())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    // Verifies: SRS111
    // Verifies: STD111
    #[test]
    fn missing_interface_is_reported() {
        let st = check_socketcan_up("vcan_qsi_harness_missing_xyz").unwrap();
        assert!(!st.exists);
        assert!(!st.up);
        let err = require_socketcan_up("vcan_qsi_harness_missing_xyz")
            .unwrap_err()
            .to_string();
        assert!(err.contains("does not exist"), "{err}");
    }
}
