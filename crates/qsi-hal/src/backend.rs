// e200 fork only. Not an upstream QEMU file.

//! The [`LabBackend`] trait: connect to a target, discover what it has,
//! claim resources, reset, synchronize and collect observations.
//!
//! Scheduling is part of every stimulus: each operation takes a
//! [`When`](crate::When). Requests for the same target time take effect
//! in the order they were issued; the backend never uses host sleeps to
//! place a stimulus in time.
//!
//! The traits use `async fn`. They are meant to be used through generics
//! on a concrete backend, whose futures carry the auto traits of that
//! backend, so `#[allow(async_fn_in_trait)]` is used instead of spelling
//! out `impl Future + Send` on every method.

use crate::capability::CapabilitySet;
use crate::error::HalError;
use crate::ids::{Signal, SignalName};
use crate::observe::Observation;
use crate::ownership::{Owner, Pin};
use crate::units::{Microvolts, Nanos, SimTime};

/// How the target runs relative to the laboratory.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SessionMode {
    /// The target runs on its own; observations arrive as it runs.
    FreeRunning,
    /// The target stops at boundaries and runs only when told.
    Lockstep,
}

/// Identity of the connected target, from its own inventory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackendInfo {
    /// Machine name.
    pub machine: String,
    /// Board name.
    pub board: String,
    /// Board revision.
    pub revision: String,
    /// SoC name.
    pub soc: String,
    /// Hash of the board netlist the target uses.
    pub map_hash: String,
    /// Session mode.
    pub mode: SessionMode,
    /// I/O supply voltage, the upper bound of analog drives.
    pub io_supply: Microvolts,
    /// How many future requests the target can queue.
    pub max_deferred: u32,
    /// Lockstep quantum, when in lockstep.
    pub quantum: Option<Nanos>,
}

/// Connection, discovery, resources, reset and time of one target.
#[allow(async_fn_in_trait)]
pub trait LabBackend {
    /// What [`LabBackend::connect`] needs.
    type Config;

    /// Connect to the target and discover its inventory.
    ///
    /// # Errors
    ///
    /// Transport errors and inventory mismatches.
    async fn connect(config: Self::Config) -> Result<Self, HalError>
    where
        Self: Sized;

    /// Identity of the target.
    fn info(&self) -> &BackendInfo;

    /// Capabilities derived from the target's own inventory.
    fn capabilities(&self) -> &CapabilitySet;

    /// Resolve a name against the target's inventory.
    ///
    /// # Errors
    ///
    /// [`HalError::Resolve`] for unknown or ambiguous names.
    fn resolve(&self, name: &SignalName) -> Result<Signal, HalError>;

    /// Every pad the target reports, resolved.
    fn pads(&self) -> Vec<Signal>;

    /// A new resource owner.
    fn owner(&self, label: &str) -> Owner;

    /// Claim a signal for an owner.
    ///
    /// # Errors
    ///
    /// [`HalError::Contended`] or [`HalError::NotDrivable`].
    fn claim(&self, owner: &Owner, signal: &Signal) -> Result<Pin, HalError>;

    /// Reset the target. Every stimulus of the laboratory is let go.
    /// Returns the target time after the reset.
    ///
    /// # Errors
    ///
    /// [`HalError::Unsupported`] when the target cannot reset.
    async fn reset(&mut self) -> Result<SimTime, HalError>;

    /// The latest target time the backend knows.
    fn now(&self) -> SimTime;

    /// Let the target run to `until` (or one quantum) and stop there.
    ///
    /// # Errors
    ///
    /// [`HalError::Unsupported`] when the session is not in lockstep.
    async fn synchronize(&mut self, until: Option<SimTime>) -> Result<SimTime, HalError>;

    /// Observations received so far, oldest first; the backend keeps
    /// none of them afterwards.
    fn observe(&mut self) -> Vec<Observation>;
}
