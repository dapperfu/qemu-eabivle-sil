// SPDX-License-Identifier: GPL-2.0-or-later
// e200 fork only. Not an upstream QEMU file.

use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControllerState {
    Starting,
    Running,
    Failed,
    Stopped,
}

#[derive(Clone, Debug)]
pub struct ControllerStatus {
    pub id: String,
    pub state: ControllerState,
    pub pid: Option<u32>,
    pub sil_socket: PathBuf,
    pub qmp_socket: PathBuf,
    pub owned: bool,
    pub detail: Option<String>,
}
