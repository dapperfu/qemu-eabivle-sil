// SPDX-License-Identifier: GPL-2.0-or-later
//! Closed-loop plant co-simulation sketch (SRS052).
//!
//! The full lockstep heater loop lives in `tests/e2e.rs`
//! (`plant_cosimulates_a_heater_loop`). This example only prints how to
//! structure a plant against a live SIL socket.
//!
//! ```text
//! cargo run -p qsi-test --example plant_heater
//! ```

fn main() {
    println!(
        "\
Plant API (qsi_test::Plant):
  1. Plant::start(client, quantum_ns, observe_pins)
  2. Each step: read controller outputs with plant.level(..)
  3. Compute the plant response in the host
  4. plant.apply(&[SensorValue::volts(..)]) then advance_by / cosimulate
  5. plant.release_all() on teardown

timebase: wall|hil is refused (no HIL backend yet). Use simulation only.
See crates/qsi-test/tests/e2e.rs::plant_cosimulates_a_heater_loop."
    );
}
