// SPDX-License-Identifier: GPL-2.0-or-later
// e200 fork only. Not an upstream QEMU file.

use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(
    name = "qemu-harness",
    about = "Virtual wiring harness for multi-instance e200 SIL",
    long_about = "Connects multiple QEMU controllers through a YAML netlist. \
Pin names come from each instance's READY inventory. e200 fork only."
)]
pub struct Cli {
    #[command(subcommand)]
    pub cmd: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Validate a harness YAML without starting QEMU.
    Validate { config: PathBuf },
    /// Launch or attach controllers and run the scheduler until Ctrl-C.
    Up { config: PathBuf },
    /// Stop owned controllers for this harness name.
    Down { config: PathBuf },
    /// List configured controllers.
    Ps { config: PathBuf },
    /// Reset one controller or all (live session).
    Reset {
        config: PathBuf,
        /// Reset every controller.
        #[arg(long)]
        all: bool,
        /// Controller id when not using --all.
        id: Option<String>,
    },
    /// Inspect virtual nets.
    Net {
        config: PathBuf,
        #[command(subcommand)]
        cmd: NetCmd,
    },
    /// Pause the scheduler (live session).
    Pause { config: PathBuf },
    /// Resume the scheduler (live session).
    Resume { config: PathBuf },
    /// Advance simulation time by a duration (live session).
    Step { config: PathBuf, duration: String },
    /// Write system capture (live session).
    Capture {
        config: PathBuf,
        #[arg(long)]
        output: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
pub enum NetCmd {
    List,
    Inspect { name: String },
    Watch { name: String },
}
