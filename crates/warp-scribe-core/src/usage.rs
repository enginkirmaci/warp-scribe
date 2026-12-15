// SPDX-License-Identifier: MIT
//
// Portions of this module are derived from omarchy-scribe (MIT,
// Copyright (c) 2026 Scribe contributors).
//! Usage measured from the local history, without a network call or a key.

use serde::Serialize;

use crate::history::{Entry, month_start};

/// Dictations and audio length in one window.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Window {
    pub dictations: usize,
    /// Total audio, in milliseconds.
    pub duration_ms: u64,
}

impl Window {
    fn add(&mut self, entry: &Entry) {
        self.dictations += 1;
        self.duration_ms = self.duration_ms.saturating_add(entry.duration_ms);
    }
}

/// This month and all time.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Report {
    pub month: Window,
    pub all: Window,
}

impl Report {
    /// Sum `entries`, counting into `month` those that ended at or after the
    /// first instant of `now`'s month.
    pub fn from_entries(entries: &[Entry], now_ms: u64) -> Self {
        let start = month_start(now_ms);
        let mut report = Self::default();
        for entry in entries {
            report.all.add(entry);
            if entry.ended_at >= start {
                report.month.add(entry);
            }
        }
        report
    }

    /// Two lines for the human CLI.
    pub fn render(&self) -> String {
        format!(
            "this month (UTC): {}\nall time:         {}",
            describe(self.month),
            describe(self.all)
        )
    }

    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }
}

fn describe(window: Window) -> String {
    if window.dictations == 0 {
        return "no dictations yet".to_string();
    }
    format!(
        "{} in {}",
        span(window.duration_ms),
        takes(window.dictations)
    )
}

/// `1 h 12 min`, `2 min 14 s`, `48 s`. Seconds are dropped once there is an
/// hour to read, and a whole minute is not written as `2 min 0 s`.
pub fn span(duration_ms: u64) -> String {
    let total = duration_ms / 1_000;
    if total < 60 {
        return format!("{total} s");
    }
    let minutes = total / 60;
    let seconds = total % 60;
    if minutes < 60 {
        return if seconds == 0 {
            format!("{minutes} min")
        } else {
            format!("{minutes} min {seconds} s")
        };
    }
    let hours = minutes / 60;
    let minutes = minutes % 60;
    if minutes == 0 {
        format!("{hours} h")
    } else {
        format!("{hours} h {minutes} min")
    }
}

fn takes(dictations: usize) -> String {
    if dictations == 1 {
        "1 take".to_string()
    } else {
        format!("{dictations} takes")
    }
}
