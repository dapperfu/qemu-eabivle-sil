// e200 fork only. Not an upstream QEMU file.

//! Lossy-conversion reports.
//!
//! Every exporter returns an [`ExportReport`] that says what the target
//! format could not hold: dropped channels or fields, values it cannot
//! represent, edges merged by resampling. An empty loss list means the
//! conversion kept everything the format was asked to carry.

use serde::Serialize;
use std::fmt;

/// What kind of information an export lost.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LossKind {
    /// Analog (microvolt) samples not written.
    AnalogDropped,
    /// A value that is not a logic level was written as something else.
    NonLogicValue,
    /// A channel not written because the format or options cannot hold it.
    ChannelDropped,
    /// Several changes in one sample period; only the last survives.
    SameBinEdges,
    /// Event times moved onto a sample grid.
    Resampled,
    /// Event fields the format has no place for.
    FieldsDropped,
    /// Numeric precision reduced (for example microvolts to float32).
    Precision,
    /// Protocol detail the packet format cannot carry (ACK/NACK, timing).
    ProtocolDetail,
}

impl LossKind {
    pub fn as_str(self) -> &'static str {
        match self {
            LossKind::AnalogDropped => "analog dropped",
            LossKind::NonLogicValue => "non-logic value",
            LossKind::ChannelDropped => "channel dropped",
            LossKind::SameBinEdges => "same-bin edges",
            LossKind::Resampled => "resampled",
            LossKind::FieldsDropped => "fields dropped",
            LossKind::Precision => "precision",
            LossKind::ProtocolDetail => "protocol detail",
        }
    }
}

/// One loss: what, where, how many, and a sentence for a person.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Loss {
    pub kind: LossKind,
    /// Channel the loss applies to; `None` for the whole export.
    pub channel: Option<String>,
    /// Number of affected events, samples or records.
    pub count: u64,
    pub detail: String,
}

/// What an exporter wrote and what it lost.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ExportReport {
    /// Format name, for example `vcd` or `sigrok`.
    pub format: String,
    /// Records written in the format's own unit (events, samples, packets).
    pub records: u64,
    pub losses: Vec<Loss>,
}

impl ExportReport {
    pub fn new(format: &str) -> Self {
        Self {
            format: format.into(),
            records: 0,
            losses: Vec::new(),
        }
    }

    /// Record a loss. A zero count is ignored, so callers can add
    /// counters unconditionally.
    pub fn add(
        &mut self,
        kind: LossKind,
        channel: Option<&str>,
        count: u64,
        detail: impl Into<String>,
    ) {
        if count == 0 {
            return;
        }
        self.losses.push(Loss {
            kind,
            channel: channel.map(str::to_string),
            count,
            detail: detail.into(),
        });
    }

    pub fn is_lossless(&self) -> bool {
        self.losses.is_empty()
    }

    /// Total count of one kind of loss.
    pub fn count(&self, kind: LossKind) -> u64 {
        self.losses
            .iter()
            .filter(|l| l.kind == kind)
            .map(|l| l.count)
            .sum()
    }

    /// One line per loss, for a CLI to print.
    pub fn lines(&self) -> Vec<String> {
        self.losses
            .iter()
            .map(|l| match &l.channel {
                Some(ch) => format!(
                    "{}: {} on {ch}: {} ({})",
                    self.format,
                    l.kind.as_str(),
                    l.detail,
                    l.count
                ),
                None => format!(
                    "{}: {}: {} ({})",
                    self.format,
                    l.kind.as_str(),
                    l.detail,
                    l.count
                ),
            })
            .collect()
    }
}

impl fmt::Display for ExportReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_lossless() {
            return write!(f, "{}: {} records, lossless", self.format, self.records);
        }
        write!(
            f,
            "{}: {} records, {} lossy conversions",
            self.format,
            self.records,
            self.losses.len()
        )?;
        for line in self.lines() {
            write!(f, "\n  {line}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_counts_ignored_and_display() {
        let mut r = ExportReport::new("vcd");
        r.records = 3;
        r.add(LossKind::AnalogDropped, Some("ADC0"), 0, "nothing");
        assert!(r.is_lossless());
        assert_eq!(r.to_string(), "vcd: 3 records, lossless");
        r.add(
            LossKind::AnalogDropped,
            Some("ADC0"),
            2,
            "analog samples not written",
        );
        r.add(LossKind::FieldsDropped, None, 3, "seq not written");
        assert_eq!(r.count(LossKind::AnalogDropped), 2);
        let s = r.to_string();
        assert!(s.contains("analog dropped on ADC0"));
        assert!(s.contains("fields dropped: seq not written (3)"));
    }
}
