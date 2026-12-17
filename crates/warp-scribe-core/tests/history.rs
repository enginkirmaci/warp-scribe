//! The JSON history file: round trip, permissions, corruption and retention.

use std::time::Duration;

use warp_scribe_core::history::{Entry, History, format_timestamp, now_ms};

fn temp_path() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("scribe/history.json");
    (dir, path)
}

#[cfg(unix)]
fn mode(path: &std::path::Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn append_writes_one_private_file_and_reloads() {
    let (_dir, path) = temp_path();
    let (mut history, warnings) = History::open(&path);
    assert!(warnings.is_empty());
    assert!(history.is_empty());

    let ended_at = now_ms();
    history
        .append(Entry::finished(
            "scribe_v3_live",
            "tr",
            "  merhaba   dünya ",
            Duration::from_millis(2_500),
            ended_at,
        ))
        .unwrap();

    #[cfg(unix)]
    {
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(path.parent().unwrap()), 0o700);
    }
    #[cfg(windows)]
    {
        assert!(
            warp_scribe_core::windows_support::has_owner_only_acl(&path, false),
            "history file ACL: {:?}",
            warp_scribe_core::windows_support::acl_sddl(&path)
        );
        assert!(warp_scribe_core::windows_support::has_owner_only_acl(
            path.parent().unwrap(),
            true
        ));
    }
    assert!(!path.with_extension("json.tmp").exists());

    let (reloaded, warnings) = History::open(&path);
    assert!(warnings.is_empty());
    assert_eq!(reloaded.len(), 1);
    let entry = &reloaded.entries()[0];
    assert_eq!(entry.text, "  merhaba   dünya ");
    assert_eq!(entry.duration_ms, 2_500);
    assert_eq!(entry.ended_at, ended_at);
    assert_eq!(entry.started_at, ended_at - 2_500);
    assert_eq!(entry.model, "scribe_v3_live");
    assert_eq!(entry.language, "tr");
    assert_eq!(entry.outcome, None);
    assert_eq!(entry.source, None);
}

#[test]
fn history_never_contains_an_audio_path() {
    let (_dir, path) = temp_path();
    let (mut history, _) = History::open(&path);
    history
        .append(Entry::finished(
            "m",
            "tr",
            "metin",
            Duration::from_secs(1),
            now_ms(),
        ))
        .unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(!text.contains(".wav"));
    assert!(!text.contains("recordings"));
    assert!(text.contains("\"schema_version\": 1"));
}

#[test]
fn recovered_entries_carry_optional_metadata() {
    let (_dir, path) = temp_path();
    let (mut history, _) = History::open(&path);
    let entry = Entry::finished("m", "tr", "kurtarıldı", Duration::from_secs(2), now_ms())
        .recovered("retry-last");
    history.append(entry).unwrap();
    let (reloaded, _) = History::open(&path);
    let entry = &reloaded.entries()[0];
    assert_eq!(entry.outcome.as_deref(), Some("recovered"));
    assert_eq!(entry.source.as_deref(), Some("retry-last"));
    assert_eq!(entry.error, None);
}

#[test]
fn corrupt_file_is_kept_as_bak_and_replaced() {
    let (_dir, path) = temp_path();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"{not json").unwrap();

    let (history, warnings) = History::open(&path);
    assert!(history.is_empty());
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains(".bak"));
    assert_eq!(
        std::fs::read(path.with_extension("json.bak")).unwrap(),
        b"{not json"
    );
}

#[test]
fn json_parse_warnings_never_echo_transcript_values() {
    // serde echoes wrong-typed string values in its Display; neither the open
    // warning nor inspect's error may carry transcript text.
    let sentinel = "SECRET_SENTINEL";
    for document in [
        format!(r#"{{"schema_version":1,"entries":"{sentinel}"}}"#),
        format!(
            r#"{{"schema_version":1,"entries":[{{"id":"x","started_at":"{sentinel}","ended_at":2,"model":"m","language":"tr","text":"t","duration_ms":1}}]}}"#
        ),
        format!(
            r#"{{"schema_version":1,"entries":[{{"id":"x","started_at":1,"ended_at":2,"model":"m","language":"tr","text":"{sentinel}","duration_ms":"x"}}]}}"#
        ),
    ] {
        let (_dir, path) = temp_path();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &document).unwrap();

        let (history, warnings) = History::open(&path);
        assert!(history.is_empty());
        assert_eq!(warnings.len(), 1);
        let warning = &warnings[0];
        assert!(
            !warning.contains(sentinel),
            "warning leaked transcript: {warning}"
        );
        assert!(
            warning.contains("not valid history JSON at line 1, column"),
            "{warning}"
        );
        assert!(warning.contains(".bak"), "{warning}");

        let error = warp_scribe_core::history::inspect(&path).unwrap_err();
        assert!(
            !error.contains(sentinel),
            "inspect leaked transcript: {error}"
        );
        assert!(
            error.contains("not valid history JSON at line 1, column"),
            "{error}"
        );
    }
}

#[test]
fn unknown_version_is_kept_as_bak() {
    let (_dir, path) = temp_path();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        br#"{"schema_version": 99, "entries": [{"id":"x","started_at":1,"ended_at":2,"model":"m","language":"tr","text":"t","duration_ms":1}]}"#,
    )
    .unwrap();

    let (history, warnings) = History::open(&path);
    assert!(history.is_empty());
    assert!(warnings[0].contains("schema_version 99"));
    assert!(path.with_extension("json.bak").exists());
}

#[test]
fn append_skips_empty_text_and_disabled_writes() {
    let (_dir, path) = temp_path();
    let (mut history, _) = History::open(&path);
    history
        .append(Entry::finished(
            "m",
            "tr",
            "   ",
            Duration::from_secs(1),
            now_ms(),
        ))
        .unwrap();
    assert!(!path.exists());

    history
        .append(Entry::finished(
            "m",
            "tr",
            "bir",
            Duration::from_secs(1),
            now_ms(),
        ))
        .unwrap();
    let before = std::fs::read(&path).unwrap();
    history.set_writes_enabled(false);
    history
        .append(Entry::finished(
            "m",
            "tr",
            "iki",
            Duration::from_secs(1),
            now_ms(),
        ))
        .unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert_eq!(history.len(), 1);
}

#[test]
fn append_trims_by_retention_and_count() {
    let (_dir, path) = temp_path();
    let (mut history, _) = History::open(&path);
    let now = 50 * 86_400_000;
    for index in 0..5u64 {
        history
            .append_with(
                Entry::finished("m", "tr", "x", Duration::from_secs(1), now - index * 1000),
                30,
                3,
                now,
            )
            .unwrap();
    }
    assert_eq!(history.len(), 3);
    // Round trip keeps the trim.
    let (reloaded, _) = History::open(&path);
    assert_eq!(reloaded.len(), 3);

    history
        .append_with(
            Entry::finished("m", "tr", "old", Duration::from_secs(1), 0),
            30,
            3,
            now,
        )
        .unwrap();
    assert_eq!(history.len(), 3);
    assert!(history.entries().iter().all(|entry| entry.text != "old"));
}

#[test]
fn clear_empties_the_file() {
    let (_dir, path) = temp_path();
    let (mut history, _) = History::open(&path);
    history
        .append(Entry::finished(
            "m",
            "tr",
            "bir",
            Duration::from_secs(1),
            now_ms(),
        ))
        .unwrap();
    history.clear().unwrap();

    let (reloaded, _) = History::open(&path);
    assert!(reloaded.is_empty());
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("\"entries\": []"));
}

#[test]
fn search_is_turkish_lenient_and_newest_first() {
    let (_dir, path) = temp_path();
    let (mut history, _) = History::open(&path);
    let now = now_ms();
    history
        .append(Entry::finished(
            "m",
            "tr",
            "İstanbul'da yağmur",
            Duration::from_secs(1),
            now - 1_000,
        ))
        .unwrap();
    history
        .append(Entry::finished(
            "m",
            "tr",
            "ılık bir gün",
            Duration::from_secs(1),
            now,
        ))
        .unwrap();

    let found: Vec<&str> = history
        .search("istanbul")
        .iter()
        .map(|e| e.text.as_str())
        .collect();
    assert_eq!(found, vec!["İstanbul'da yağmur"]);
    let found: Vec<&str> = history
        .search("ILIK")
        .iter()
        .map(|e| e.text.as_str())
        .collect();
    assert_eq!(found, vec!["ılık bir gün"]);
    assert_eq!(history.search("").len(), 2);
}

#[test]
fn inspect_does_not_repair_or_create() {
    let (_dir, path) = temp_path();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"{not json").unwrap();
    assert!(warp_scribe_core::history::inspect(&path).is_err());
    assert!(!path.with_extension("json.bak").exists());
}

#[test]
fn render_line_is_one_line_with_a_utc_date() {
    let entry = Entry::finished(
        "scribe_v3_live",
        "tr",
        "satır\nbir   iki",
        Duration::from_millis(12_400),
        1_796_947_200_000,
    );
    let line = warp_scribe_core::history::render_line(&entry);
    assert!(line.starts_with("2026-12-11 00:00"));
    assert!(line.contains("scribe_v3_live"));
    assert!(line.contains("12.4s"));
    assert!(line.contains("satır bir iki"));
    assert!(!line.contains('\n'));
}

#[test]
fn now_is_after_the_epoch() {
    assert!(now_ms() > 1_700_000_000_000);
    assert_eq!(format_timestamp(1_796_947_200_000), "2026-12-11 00:00");
}
