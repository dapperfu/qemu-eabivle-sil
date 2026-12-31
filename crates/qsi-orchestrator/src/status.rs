// SPDX-License-Identifier: GPL-2.0-or-later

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
    /// Unknown when the simulator never listened.
    pub sil: Option<Address>,
    pub owned: bool,
    pub detail: Option<String>,
}
