// SPDX-License-Identifier: GPL-2.0-or-later
// e200 fork only. Not an upstream QEMU file.

use qsi_client::Address;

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
    pub sil: Option<Address>,
    pub qmp: Option<Address>,
    pub owned: bool,
    pub detail: Option<String>,
}
