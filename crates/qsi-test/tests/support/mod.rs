//! The board and firmware the end-to-end tests run against: pads of the
//! DEVKIT-MPC5744P on the shared stand-in for e200-sim, driven by a small
//! model in virtual time.
//!
//! The model, after the firmware it imitates:
//!
//! - `J1-2` (pad `PA3`) follows `J1-4` (pad `PA4`, pull-down), as
//!   `devkit_sil.c`; a fault `open` on `PA4` leaves the pad its pull-down.
//! - `LED_GREEN` (pad `PC12`, active low) is a 100 Hz software PWM whose
//!   duty is `(code >> 4) / 255` of the ideal 12-bit conversion of `RV1`
//!   against 3.3 V, taken at each period start, as
//!   `Buttons_Pot_CAN_MPC5744P` (the real one has a 99.98 Hz period from
//!   255 PIT steps of 1569 counts at 40 MHz; this model uses 10 ms).
//! - `LED_RED` (pad `PC11`) toggles every 50 ms.

use qsi_fake_sim::{Config, Drives, FakeSim, Idle, Levels, Model, Pad, IO_UV};

pub const PWM_PERIOD_NS: i64 = 10_000_000;
pub const BLINK_NS: i64 = 50_000_000;

/// Which simulator to stand in for.
#[derive(Clone, Debug)]
pub struct Profile {
    pub board: String,
    /// Operations it does not have.
    pub missing: Vec<String>,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            board: "DEVKIT-MPC5744P-rev-E1".into(),
            missing: Vec::new(),
        }
    }
}

/// Duty steps (0..=255) of the PWM for a voltage on RV1.
pub fn duty_steps(uv: i64) -> i64 {
    let code = if uv <= 0 {
        0
    } else {
        (uv * 4096 / IO_UV).min(4095)
    };
    code >> 4
}

/// Nanoseconds the LED is on (pad low) per period.
pub fn on_ns(uv: i64) -> i64 {
    (PWM_PERIOD_NS * duty_steps(uv) + 127) / 255
}

struct Firmware {
    now: i64,
    period_start: i64,
    on: Option<i64>,
    red: bool,
    blink_at: i64,
}

impl Firmware {
    fn started(now: i64) -> Self {
        Self {
            now,
            period_start: now,
            on: None,
            red: true,
            blink_at: now + BLINK_NS,
        }
    }
}

impl Model for Firmware {
    fn react(&mut self, now: i64, levels: &Levels) -> Drives {
        self.now = now;
        if now >= self.period_start + PWM_PERIOD_NS {
            self.period_start += PWM_PERIOD_NS;
            self.on = None;
        }
        let on = *self.on.get_or_insert_with(|| {
            let pot = levels["PE12"];
            on_ns(match (pot.uv, pot.logic) {
                (Some(uv), _) => uv,
                (None, Some(true)) => IO_UV,
                (None, _) => 0,
            })
        });
        if now >= self.blink_at {
            self.red = !self.red;
            self.blink_at += BLINK_NS;
        }
        vec![
            ("PA3".into(), Some(levels["PA4"].logic == Some(true))),
            ("PC12".into(), Some(now >= self.period_start + on)),
            ("PC11".into(), Some(self.red)),
        ]
    }

    fn next(&self) -> Option<i64> {
        let off = self.period_start + self.on.unwrap_or(0);
        [off, self.period_start + PWM_PERIOD_NS, self.blink_at]
            .into_iter()
            .filter(|t| *t > self.now)
            .min()
    }

    fn reset(&mut self, now: i64) {
        *self = Self::started(now);
    }
}

pub fn spawn(profile: Profile) -> FakeSim {
    let mut config = Config::new(vec![
        Pad::new("PA3", Idle::Float).name("J1-2"),
        Pad::new("PA4", Idle::Low).name("J1-4"),
        Pad::new("PC11", Idle::High).led("LED_RED"),
        Pad::new("PC12", Idle::High).led("LED_GREEN"),
        Pad::new("PE12", Idle::Analog(0)).name("RV1"),
        Pad::new("PF12", Idle::Low).name("SW1"),
    ])
    .model(Firmware::started(0));
    config.board = profile.board;
    config.missing = profile.missing;
    FakeSim::spawn(config)
}
