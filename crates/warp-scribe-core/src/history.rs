// SPDX-License-Identifier: MIT
//
// Portions of this module are derived from omarchy-scribe (MIT,
// Copyright (c) 2026 Scribe contributors). The behaviour is kept compatible;
// the envelope follows the Warp Scribe schema_version contract and adds
// optional outcome/source metadata.
//! The dictation history file: one versioned JSON document, text + metadata.
//!
//! Audio never enters an entry. A take is stored as text with its timestamps,
//! model, language and duration, plus optional outcome/error/source metadata
//! for recovered takes. The controller is the only writer: it appends one
//! entry and writes the whole document atomically through a private temporary
//! file and rename, so a crash leaves the old or the new file, never a torn
//! one.

use std::fs;
use std::io::{self, Write};
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// The only history document version this build writes or reads.
pub const VERSION: u32 = 1;
/// Default retention: entries older than this are dropped on write.
pub const DEFAULT_RETENTION_DAYS: u64 = 30;
/// Default retention: at most this many entries are kept.
pub const DEFAULT_RETENTION_ENTRIES: usize = 1_000;
/// File name inside the data directory.
pub const FILE_NAME: &str = "history.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// Stable per entry; epoch milliseconds plus the process id.
    pub id: String,
    /// When the dictation started, epoch milliseconds (UTC).
    pub started_at: u64,
    /// When the dictation finished, epoch milliseconds (UTC).
    pub ended_at: u64,
    pub model: String,
    pub language: String,
    pub text: String,
    pub duration_ms: u64,
    /// Optional result marker, e.g. `ok` or `recovered`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    /// Optional error sentence from a recovered take (never transcript text).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Optional source marker, e.g. `retry-last`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

impl Entry {
    /// Build an entry for a session that ended at `ended_at` and lasted
    /// `duration`.
    pub fn finished(
        model: impl Into<String>,
        language: impl Into<String>,
        text: impl Into<String>,
        duration: Duration,
        ended_at: u64,
    ) -> Self {
        let duration_ms = duration.as_millis().min(u128::from(u64::MAX)) as u64;
        Self {
            id: format!("{ended_at}-{}", std::process::id()),
            started_at: ended_at.saturating_sub(duration_ms),
            ended_at,
            model: model.into(),
            language: language.into(),
            text: text.into(),
            duration_ms,
            outcome: None,
            error: None,
            source: None,
        }
    }

    /// Mark the entry as recovered from a failed take.
    pub fn recovered(mut self, source: impl Into<String>) -> Self {
        self.outcome = Some("recovered".to_string());
        self.source = Some(source.into());
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Document {
    schema_version: u32,
    entries: Vec<Entry>,
}

impl Default for Document {
    fn default() -> Self {
        Self {
            schema_version: VERSION,
            entries: Vec::new(),
        }
    }
}

/// The loaded history and the file it came from.
#[derive(Debug, Clone)]
pub struct History {
    path: PathBuf,
    doc: Document,
    writes_enabled: bool,
}

impl History {
    /// Read the file at `path`. A missing file is an empty history.
    ///
    /// A corrupt file or an unknown `schema_version` is copied aside to
    /// `history.json.bak` and replaced by an empty history; warnings say so
    /// and never contain transcript text (a JSON parse warning carries only
    /// the line and column, never serde's type/value message). The old file is
    /// not destroyed, so a future build can still read it.
    pub fn open(path: impl Into<PathBuf>) -> (Self, Vec<String>) {
        let path = path.into();
        let mut warnings = Vec::new();
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) => {
                if error.kind() != io::ErrorKind::NotFound {
                    warnings.push(format!("cannot read {}: {error}", path.display()));
                }
                return (
                    Self {
                        path,
                        doc: Document::default(),
                        writes_enabled: true,
                    },
                    warnings,
                );
            }
        };

        match serde_json::from_slice::<Document>(&bytes) {
            Ok(doc) if doc.schema_version == VERSION => (
                Self {
                    path,
                    doc,
                    writes_enabled: true,
                },
                warnings,
            ),
            Ok(doc) => {
                let reason = format!("schema_version {} is not {VERSION}", doc.schema_version);
                warnings.push(backup_warning(&path, &reason));
                (
                    Self {
                        path,
                        doc: Document::default(),
                        writes_enabled: true,
                    },
                    warnings,
                )
            }
            Err(error) => {
                // Never embed serde's Display here: it echoes wrong-typed
                // values (a corrupt history must not put transcript text into
                // a warning or log). Position only is safe.
                let reason = format!(
                    "not valid history JSON at line {}, column {}",
                    error.line(),
                    error.column()
                );
                warnings.push(backup_warning(&path, &reason));
                (
                    Self {
                        path,
                        doc: Document::default(),
                        writes_enabled: true,
                    },
                    warnings,
                )
            }
        }
    }

    /// The file this history reads and writes.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Entries, oldest first.
    pub fn entries(&self) -> &[Entry] {
        &self.doc.entries
    }

    pub fn len(&self) -> usize {
        self.doc.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.doc.entries.is_empty()
    }

    /// Whether new entries are persisted. Turning writes off leaves the
    /// existing file untouched; an explicit [`History::clear`] still clears.
    pub fn set_writes_enabled(&mut self, enabled: bool) {
        self.writes_enabled = enabled;
    }

    pub fn writes_enabled(&self) -> bool {
        self.writes_enabled
    }

    /// Entries whose text contains `needle`, newest first.
    ///
    /// Matching is case-insensitive and Turkish-lenient: `İ`, `I`, `ı` and `i`
    /// all compare as `i`, and the combining dot that `İ` lowercases to is
    /// ignored. So `istanbul` finds `İstanbul` and `ILIK` finds `ılık`.
    pub fn search(&self, needle: &str) -> Vec<&Entry> {
        let needle = fold(needle.trim());
        if needle.is_empty() {
            return self.doc.entries.iter().rev().collect();
        }
        self.doc
            .entries
            .iter()
            .rev()
            .filter(|entry| fold(&entry.text).contains(&needle))
            .collect()
    }

    /// Append one entry, trim by the default retention and write the file.
    pub fn append(&mut self, entry: Entry) -> io::Result<()> {
        self.append_with(
            entry,
            DEFAULT_RETENTION_DAYS,
            DEFAULT_RETENTION_ENTRIES,
            now_ms(),
        )
    }

    /// Append with explicit retention, used by the controller's settings.
    ///
    /// An entry with empty text is never stored. Disabled writes leave the
    /// document and the file untouched.
    pub fn append_with(
        &mut self,
        entry: Entry,
        retention_days: u64,
        max_entries: usize,
        now_ms: u64,
    ) -> io::Result<()> {
        if entry.text.trim().is_empty() || !self.writes_enabled {
            return Ok(());
        }
        self.doc.entries.push(entry);
        self.trim(retention_days, max_entries, now_ms);
        self.save()
    }

    /// Drop entries older than `retention_days` and keep at most
    /// `max_entries` newest. Returns true when anything was dropped.
    pub fn trim(&mut self, retention_days: u64, max_entries: usize, now_ms: u64) -> bool {
        let before = self.doc.entries.len();
        let cutoff = now_ms.saturating_sub(retention_days.saturating_mul(86_400_000));
        self.doc.entries.retain(|entry| entry.ended_at >= cutoff);
        if max_entries > 0 && self.doc.entries.len() > max_entries {
            let excess = self.doc.entries.len() - max_entries;
            self.doc.entries.drain(..excess);
        }
        self.doc.entries.len() != before
    }

    /// Remove every entry and write the empty document.
    pub fn clear(&mut self) -> io::Result<()> {
        self.doc.entries.clear();
        self.save()
    }

    /// Remove the entry with `id` and save the document atomically.
    ///
    /// Returns `true` when an entry was removed and `false` when no entry
    /// matched (the file is left untouched in that case). If the save fails,
    /// the in-memory entry is restored before the error is returned. For the
    /// T25 History view's Delete row action; callers hold the same lock as the
    /// controller so no concurrent write can race it.
    pub fn remove(&mut self, id: &str) -> io::Result<bool> {
        let Some(index) = self.doc.entries.iter().position(|entry| entry.id == id) else {
            return Ok(false);
        };
        let removed = self.doc.entries.remove(index);
        match self.save() {
            Ok(()) => Ok(true),
            Err(error) => {
                self.doc.entries.insert(index, removed);
                Err(error)
            }
        }
    }

    /// Write the document atomically: a 0600 temporary file in the same
    /// directory, then `rename` over the target.
    pub fn save(&self) -> io::Result<()> {
        let parent = self
            .path
            .parent()
            .ok_or_else(|| io::Error::other("history path has no parent"))?;
        fs::create_dir_all(parent)?;
        restrict_dir(parent)?;

        let temp = self.path.with_extension("json.tmp");
        let _ = fs::remove_file(&temp);
        let bytes = serde_json::to_vec_pretty(&self.doc).map_err(io::Error::other)?;
        {
            let mut options = fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                options.mode(0o600);
            }
            let mut file = options.open(&temp)?;
            #[cfg(windows)]
            crate::paths::tighten_private_file(&temp)?;
            file.write_all(&bytes)?;
            file.write_all(b"\n")?;
            file.sync_all()?;
        }
        fs::rename(&temp, &self.path)?;
        restrict_file(&self.path)?;
        Ok(())
    }
}

/// Entry count of the file at `path` without changing anything, for doctor.
///
/// Unlike [`History::open`] this never renames or creates a file: a broken
/// history is reported, not repaired.
pub fn inspect(path: &Path) -> Result<usize, String> {
    let bytes = fs::read(path).map_err(|error| error.to_string())?;
    // Position only: serde's Display can echo a wrong-typed value, which may
    // be transcript text in a hand-corrupted file.
    let doc: Document = serde_json::from_slice(&bytes).map_err(|error| {
        format!(
            "not valid history JSON at line {}, column {}",
            error.line(),
            error.column()
        )
    })?;
    if doc.schema_version != VERSION {
        return Err(format!(
            "schema_version {} is not {VERSION}; the app will keep it as .bak",
            doc.schema_version
        ));
    }
    Ok(doc.entries.len())
}

/// Build the warning after a corrupt/unknown-version history was found. The
/// backup is best effort; the claim is only made when the copy succeeded.
fn backup_warning(path: &Path, reason: &str) -> String {
    match backup(path) {
        Ok(()) => format!(
            "{}: {reason}; kept as .bak and started fresh",
            path.display()
        ),
        Err(error) => format!(
            "{}: {reason}; could not write .bak ({error}); starting with an empty history",
            path.display()
        ),
    }
}

/// Copy a file that could not be read to `<name>.bak`, replacing an older
/// backup. Best effort: the caller only needs the warning.
fn backup(path: &Path) -> io::Result<()> {
    let backup = path.with_extension("json.bak");
    fs::copy(path, &backup)?;
    // The backup is a copy of transcript history, so it must carry the same
    // private policy as the history file itself on Windows.
    #[cfg(windows)]
    crate::paths::tighten_private_file(&backup)?;
    Ok(())
}

#[cfg(unix)]
fn restrict_dir(path: &Path) -> io::Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
}

#[cfg(windows)]
fn restrict_dir(path: &Path) -> io::Result<()> {
    crate::paths::ensure_private_dir(path)
}

#[cfg(not(any(unix, windows)))]
fn restrict_dir(_path: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn restrict_file(path: &Path) -> io::Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
}

#[cfg(windows)]
fn restrict_file(path: &Path) -> io::Result<()> {
    crate::paths::tighten_private_file(path)
}

#[cfg(not(any(unix, windows)))]
fn restrict_file(_path: &Path) -> io::Result<()> {
    Ok(())
}

/// Epoch milliseconds, or 0 if the clock is before the Unix epoch.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

/// Case-fold one string for search: `İ`, `I`, `ı`, `i` all become `i`, and
/// combining marks are dropped.
pub fn fold(text: &str) -> String {
    let mut folded = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            'İ' | 'I' | 'ı' | 'i' => folded.push('i'),
            '\u{0307}' => {}
            other => {
                for lower in other.to_lowercase() {
                    if lower != '\u{0307}' {
                        folded.push(lower);
                    }
                }
            }
        }
    }
    folded
}

/// Format epoch milliseconds as `YYYY-MM-DD HH:MM` in UTC.
pub fn format_timestamp(ms: u64) -> String {
    let seconds = ms / 1_000;
    let days = (seconds / 86_400) as i64;
    let rem = seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}",
        rem / 3_600,
        (rem % 3_600) / 60
    )
}

/// Howard Hinnant's `civil_from_days`: days since 1970-01-01 to a date.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m as u32, d as u32)
}

/// Howard Hinnant's `days_from_civil`, the inverse of [`civil_from_days`].
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = i64::from(month);
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The first instant of the UTC month that `ms` falls in, epoch milliseconds.
///
/// Usage is reported per calendar month; UTC keeps the window independent of
/// the reader's timezone, the same clock the stored timestamps use.
pub fn month_start(ms: u64) -> u64 {
    let days = (ms / 1_000 / 86_400) as i64;
    let (year, month, _) = civil_from_days(days);
    let start = days_from_civil(year, month, 1);
    (start.max(0) as u64) * 86_400_000
}

/// One line for the human CLI: date, model, duration, then the text with
/// whitespace collapsed.
pub fn render_line(entry: &Entry) -> String {
    let text = entry.text.split_whitespace().collect::<Vec<_>>().join(" ");
    format!(
        "{}  {:<16} {:>6.1}s  {}",
        format_timestamp(entry.ended_at),
        entry.model,
        entry.duration_ms as f64 / 1_000.0,
        text
    )
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use crate::windows_support::has_owner_only_acl;

    #[test]
    fn history_and_its_backup_receive_owner_only_acls() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("scribe").join("history.json");
        let (mut history, warnings) = History::open(&path);
        assert!(warnings.is_empty());
        history
            .append(Entry::finished(
                "m",
                "tr",
                "private history sample",
                Duration::from_secs(1),
                now_ms(),
            ))
            .unwrap();
        assert!(
            has_owner_only_acl(&path, false),
            "history file ACL: {:?}",
            crate::windows_support::acl_sddl(&path)
        );
        assert!(
            has_owner_only_acl(path.parent().unwrap(), true),
            "history dir ACL: {:?}",
            crate::windows_support::acl_sddl(path.parent().unwrap())
        );

        // A corrupt history is kept as .bak; the backup must be private too.
        fs::write(&path, b"{not json").unwrap();
        let (fresh, warnings) = History::open(&path);
        assert!(fresh.is_empty());
        assert!(warnings.iter().any(|warning| warning.contains(".bak")));
        let backup = path.with_extension("json.bak");
        assert!(
            has_owner_only_acl(&backup, false),
            "history backup ACL: {:?}",
            crate::windows_support::acl_sddl(&backup)
        );
    }
}
