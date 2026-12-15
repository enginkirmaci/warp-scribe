//! Usage aggregation over history entries.

use std::time::Duration;

use warp_scribe_core::history::{Entry, month_start};
use warp_scribe_core::usage::{Report, Window, span};

fn entry(ended_at: u64, seconds: u64) -> Entry {
    Entry::finished(
        "scribe_v3_live",
        "tr",
        "merhaba",
        Duration::from_secs(seconds),
        ended_at,
    )
}

// 2026-12-11T09:00:00Z, mid-month.
const NOW: u64 = 1_796_979_600_000;

#[test]
fn the_month_window_starts_at_the_utc_month() {
    let start = month_start(NOW);
    assert_eq!(
        warp_scribe_core::history::format_timestamp(start),
        "2026-12-01 00:00"
    );
    assert_eq!(month_start(start), start);
    assert_eq!(
        warp_scribe_core::history::format_timestamp(month_start(start - 1)),
        "2026-11-01 00:00"
    );
}

#[test]
fn only_entries_after_the_month_start_count_into_the_month() {
    let start = month_start(NOW);
    let entries = [entry(start - 1_000, 1), entry(start, 2), entry(NOW, 3)];
    let report = Report::from_entries(&entries, NOW);
    assert_eq!(
        report.month,
        Window {
            dictations: 2,
            duration_ms: 5_000
        }
    );
    assert_eq!(
        report.all,
        Window {
            dictations: 3,
            duration_ms: 6_000
        }
    );
}

#[test]
fn an_empty_history_has_no_dictations() {
    let report = Report::from_entries(&[], NOW);
    assert_eq!(report.month, Window::default());
    assert_eq!(report.all, Window::default());
    assert!(report.render().contains("no dictations yet"));
}

#[test]
fn spans_read_like_a_clock() {
    assert_eq!(span(0), "0 s");
    assert_eq!(span(48_000), "48 s");
    assert_eq!(span(120_000), "2 min");
    assert_eq!(span(134_000), "2 min 14 s");
    assert_eq!(span(3_600_000), "1 h");
    assert_eq!(span(4_320_000), "1 h 12 min");
    assert_eq!(span(4_330_000), "1 h 12 min");
}

#[test]
fn json_carries_both_windows() {
    let report = Report::from_entries(&[entry(NOW, 90)], NOW);
    let json = report.to_json().unwrap();
    assert_eq!(
        json,
        "{\n  \"month\": {\n    \"dictations\": 1,\n    \"duration_ms\": 90000\n  },\n  \"all\": {\n    \"dictations\": 1,\n    \"duration_ms\": 90000\n  }\n}"
    );
}
