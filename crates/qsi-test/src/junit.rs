// SPDX-License-Identifier: GPL-2.0-or-later
// e200 fork only. Not an upstream QEMU file.

//! JUnit XML for CI. A failed assertion is a `<failure>`; a scenario that
//! could not run or could not decide (a refusal, a lost connection, no
//! backend for its timebase, an inconclusive assertion) is an `<error>`;
//! a scenario whose requirements READY does not meet is `<skipped>`.
//! Each case lists its assertions, seed and parameters in `<system-out>`.

use crate::check::Outcome;
use crate::runner::ScenarioReport;
use std::fmt::Write as _;
use std::path::Path;

/// Write `reports` as one JUnit test suite to `path`.
///
/// # Errors
///
/// Creating or writing the file.
pub fn write_junit(path: impl AsRef<Path>, reports: &[ScenarioReport]) -> std::io::Result<()> {
    std::fs::write(path, junit_xml(reports))
}

/// `reports` as one JUnit test suite.
pub fn junit_xml(reports: &[ScenarioReport]) -> String {
    let count = |o: Outcome| reports.iter().filter(|r| r.outcome == o).count();
    // Inconclusive is an assertion verdict; a case with one is Error.
    let failures = count(Outcome::Fail);
    let errors = count(Outcome::Error) + count(Outcome::Inconclusive);
    let skipped = count(Outcome::Skipped);
    let mut x = String::new();
    let _ = writeln!(x, r#"<?xml version="1.0" encoding="UTF-8"?>"#);
    let _ = writeln!(
        x,
        r#"<testsuite name="qemu-sil" tests="{}" failures="{failures}" errors="{errors}" skipped="{skipped}">"#,
        reports.len()
    );
    for r in reports {
        let classname = r
            .file
            .as_deref()
            .and_then(|p| p.file_stem())
            .and_then(|s| s.to_str())
            .map(|s| format!("qsi.{s}"))
            .unwrap_or_else(|| "qsi".into());
        let _ = writeln!(
            x,
            r#"  <testcase classname="{}" name="{}">"#,
            esc(&classname),
            esc(&r.name)
        );
        let reason = r.reason.clone().unwrap_or_default();
        match r.outcome {
            Outcome::Pass => {}
            Outcome::Fail => {
                let failed: Vec<String> = r
                    .assertions
                    .iter()
                    .filter(|a| a.outcome == Outcome::Fail)
                    .map(|a| format!("{} ({} {}): {}", a.name, a.kind, a.pin, a.detail))
                    .collect();
                let msg = if failed.is_empty() {
                    reason.clone()
                } else {
                    failed.join("; ")
                };
                let _ = writeln!(
                    x,
                    r#"    <failure message="{}" type="assertion">{}</failure>"#,
                    esc(&msg),
                    esc(&msg)
                );
            }
            Outcome::Error | Outcome::Inconclusive => {
                let _ = writeln!(
                    x,
                    r#"    <error message="{}" type="error">{}</error>"#,
                    esc(&reason),
                    esc(&reason)
                );
            }
            Outcome::Skipped => {
                let _ = writeln!(x, r#"    <skipped message="{}"/>"#, esc(&reason));
            }
        }
        let mut out = format!("seed {}\n", r.seed);
        for (k, v) in &r.parameters {
            let _ = writeln!(out, "param {k} = {v}");
        }
        for a in &r.assertions {
            let _ = writeln!(
                out,
                "{} {} ({} {}): {}",
                a.outcome.label(),
                a.name,
                a.kind,
                a.pin,
                a.detail
            );
        }
        if let Some(p) = &r.capture_path {
            let _ = writeln!(out, "capture {}", p.display());
        }
        let _ = writeln!(x, "    <system-out>{}</system-out>", esc(&out));
        let _ = writeln!(x, "  </testcase>");
    }
    let _ = writeln!(x, "</testsuite>");
    x
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::check::AssertionResult;

    fn report(name: &str, outcome: Outcome, reason: Option<&str>) -> ScenarioReport {
        ScenarioReport {
            name: name.into(),
            file: Some("examples/x.yaml".into()),
            repetition: 0,
            seed: 3,
            parameters: vec![("pin".into(), "net:PA3".into())],
            outcome,
            reason: reason.map(str::to_string),
            assertions: vec![AssertionResult {
                name: "duty".into(),
                kind: "pwm".into(),
                pin: "OUT".into(),
                outcome: if outcome == Outcome::Fail {
                    Outcome::Fail
                } else {
                    Outcome::Pass
                },
                detail: "duty 30% < 40%".into(),
            }],
            events: vec![],
            capture_path: None,
            t0: 0,
        }
    }

    #[test]
    fn outcomes_are_distinct() {
        let xml = junit_xml(&[
            report("ok", Outcome::Pass, None),
            report("bad", Outcome::Fail, Some("1 assertion(s) failed")),
            report("broken", Outcome::Error, Some("no HIL backend")),
            report(
                "absent",
                Outcome::Skipped,
                Some("machine devkit-mpc5748g required"),
            ),
        ]);
        assert!(
            xml.contains(r#"tests="4" failures="1" errors="1" skipped="1""#),
            "{xml}"
        );
        assert!(xml.contains(r#"<failure message="duty (pwm OUT): duty 30% &lt; 40%""#));
        assert!(xml.contains(r#"<error message="no HIL backend""#));
        assert!(xml.contains(r#"<skipped message="machine devkit-mpc5748g required"/>"#));
        assert!(xml.contains(r#"classname="qsi.x""#));
        assert!(xml.contains("param pin = net:PA3"));
        assert_eq!(xml.matches("<testcase").count(), 4);
        assert_eq!(xml.matches("</testcase>").count(), 4);
    }
}
