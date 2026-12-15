//! T33: standalone config/history/usage/copy-last/media/transcribe CLI tests
//! against scratch HOME trees, fake `wl-copy`, a scratch MPRIS ticket and a
//! fake door. No live API, microphone, player, fcitx5, compositor or app
//! process is contacted; no test launches or requires the GUI.

#![cfg(target_os = "linux")]

use std::fs;
use std::io::{BufRead, BufReader, Write as _};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::thread;

use serde_json::{Value, json};
use warp_scribe_core::door::{self, Command as DoorCommand, Request, Response, StatusSnapshot};
use warp_scribe_core::history::{month_start, now_ms};
use warp_scribe_core::media::{HeldPlayer, HeldPlayerSummary, Hold, TICKET_VERSION, Ticket};
use warp_scribe_core::provider::BATCH_MODEL;

const CLI: &str = env!("CARGO_BIN_EXE_warp-scribe-cli");
const SECRET: &str = "test-key-cli-parity-do-not-print-1a2b";

fn run(home: Option<&Path>, args: &[&str], extra: &[(&str, &str)]) -> Output {
    let mut command = Command::new(CLI);
    command.args(args).env_clear();
    if let Some(home) = home {
        command.env("HOME", home);
    }
    for (key, value) in extra {
        command.env(key, value);
    }
    command.output().expect("spawn warp-scribe-cli")
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("UTF-8 stdout")
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("UTF-8 stderr")
}

fn write_file(path: &Path, contents: &str, mode: u32) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, contents).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

fn config_dir(home: &Path) -> PathBuf {
    home.join(".warp/scribe")
}

fn write_history(home: &Path, entries: &[Value]) {
    let document = json!({
        "schema_version": 1,
        "entries": entries,
    });
    write_file(
        &config_dir(home).join("history.json"),
        &serde_json::to_string_pretty(&document).unwrap(),
        0o600,
    );
}

fn entry(id: &str, text: &str, ended_at: u64, duration_ms: u64) -> Value {
    json!({
        "id": id,
        "started_at": ended_at.saturating_sub(duration_ms),
        "ended_at": ended_at,
        "model": "scribe_v3_live",
        "language": "tr",
        "text": text,
        "duration_ms": duration_ms,
    })
}

fn mono_wav(samples: &[i16]) -> Vec<u8> {
    let data: Vec<u8> = samples
        .iter()
        .flat_map(|sample| sample.to_le_bytes())
        .collect();
    let mut bytes = Vec::with_capacity(44 + data.len());
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    bytes.extend_from_slice(b"WAVE");
    bytes.extend_from_slice(b"fmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&16_000u32.to_le_bytes());
    bytes.extend_from_slice(&32_000u32.to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&(data.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&data);
    bytes
}

// ---------------------------------------------------------------------------
// config path|check
// ---------------------------------------------------------------------------

#[test]
fn config_path_and_check_work_without_the_app() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let output = run(Some(home), &["config", "path"], &[]);
    assert!(output.status.success(), "{output:?}");
    let text = stdout(&output);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 6, "{text}");
    assert_eq!(
        lines[0],
        format!(
            "config={}",
            home.join(".warp/scribe/settings.json").display()
        )
    );
    assert_eq!(
        lines[1],
        format!("key={}", home.join(".warp/scribe/api-key").display())
    );
    assert!(lines[2].starts_with("history="));
    assert!(lines[3].starts_with("recordings="));
    assert!(lines[4].starts_with("logs="));
    assert!(lines[5].starts_with("import_report="));
    assert!(!text.contains("legacy_key"), "{text}");
    assert!(!text.contains("old_config"), "{text}");
    assert!(
        !text.contains(".config/omarchy-scribe"),
        "old legacy paths are import sources only: {text}"
    );
    assert!(!text.contains(SECRET));

    // Usage errors are exit 2; --help is exit 0.
    for args in [
        &["config"][..],
        &["config", "nope"][..],
        &["config", "path", "extra"][..],
    ] {
        let output = run(Some(home), args, &[]);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        assert!(!stderr(&output).is_empty());
    }
    let output = run(Some(home), &["config", "--help"], &[]);
    assert!(output.status.success());
    assert!(stdout(&output).contains("config path|check"));

    // Missing settings and key: config is valid defaults and key is reported
    // missing; exit 0 and no state is created by reading.
    let output = run(Some(home), &["config", "check"], &[]);
    assert!(output.status.success(), "{output:?}");
    let text = stdout(&output);
    assert!(text.contains("config: ok ("), "{text}");
    assert!(text.contains("key: missing"), "{text}");
    assert!(stderr(&output).is_empty());
    assert!(
        !home.join(".warp").exists(),
        "config check must not create settings/key state"
    );

    // Present file key (0600): source named, value never printed.
    write_file(
        &config_dir(home).join("settings.json"),
        r#"{"schema_version":1}"#,
        0o600,
    );
    write_file(
        &config_dir(home).join("api-key"),
        &format!("{SECRET}\n"),
        0o600,
    );
    let output = run(Some(home), &["config", "check"], &[]);
    assert!(output.status.success(), "{output:?}");
    let text = stdout(&output);
    assert!(text.contains("config: ok ("), "{text}");
    assert!(
        text.contains(&format!(
            "key: present (key file {})",
            config_dir(home).join("api-key").display()
        )),
        "{text}"
    );
    assert!(!text.contains(SECRET));
    assert!(!stderr(&output).contains(SECRET));

    // Group/other-readable key file warns with chmod; never prints the key.
    fs::set_permissions(
        config_dir(home).join("api-key"),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    let output = run(Some(home), &["config", "check"], &[]);
    assert!(output.status.success(), "{output:?}");
    let err = stderr(&output);
    assert!(err.contains("warning:"), "{err}");
    assert!(err.contains("0600"), "{err}");
    assert!(!err.contains(SECRET));
    assert!(!stdout(&output).contains(SECRET));

    // Environment key wins, needs no file, and is named without its value.
    fs::remove_file(config_dir(home).join("api-key")).unwrap();
    let output = run(
        Some(home),
        &["config", "check"],
        &[("ELEVENLABS_API_KEY", SECRET)],
    );
    assert!(output.status.success(), "{output:?}");
    let text = stdout(&output);
    assert!(
        text.contains("key: present (ELEVENLABS_API_KEY (environment))"),
        "{text}"
    );
    assert!(!text.contains(SECRET));
    assert!(!stderr(&output).contains(SECRET));
    assert!(!config_dir(home).join("api-key").exists());

    // Invalid language and secondary-language sanitization are surfaced as
    // warnings; config remains a readable success.
    write_file(
        &config_dir(home).join("settings.json"),
        r#"{"schema_version":1,"language":"turkish","secondary_languages":["toolong"]}"#,
        0o600,
    );
    let output = run(Some(home), &["config", "check"], &[]);
    assert!(output.status.success(), "{output:?}");
    let err = stderr(&output);
    assert!(err.contains("language"), "{err}");
    assert!(err.contains("secondary language"), "{err}");
    assert!(stdout(&output).contains("config: ok ("));

    // Malformed settings fail with exit 1 before key reporting and stay unchanged.
    let bad = r#"{"schema_version":1,"model":"#;
    write_file(&config_dir(home).join("settings.json"), bad, 0o600);
    let output = run(Some(home), &["config", "check"], &[]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty());
    let err = stderr(&output);
    assert!(err.contains("invalid settings"), "{err}");
    assert_eq!(
        fs::read_to_string(config_dir(home).join("settings.json")).unwrap(),
        bad
    );
}

// ---------------------------------------------------------------------------
// history list/search
// ---------------------------------------------------------------------------

#[test]
fn history_lists_newest_first_with_limits_and_json_shape() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let entries: Vec<Value> = (0..25)
        .map(|index| {
            entry(
                &format!("id-{index}"),
                &format!("entry {index}"),
                1_700_000_000_000 + index as u64 * 1_000,
                1_000,
            )
        })
        .collect();
    write_history(home, &entries);

    let output = run(Some(home), &["history"], &[]);
    assert!(output.status.success(), "{output:?}");
    let text = stdout(&output);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 20, "default limit is 20: {text}");
    assert!(lines[0].contains("entry 24"), "newest first: {text}");
    assert!(!text.contains("entry 0"), "{text}");

    let output = run(Some(home), &["history", "--limit", "2"], &[]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(stdout(&output).lines().count(), 2);
    assert!(stdout(&output).lines().next().unwrap().contains("entry 24"));

    let output = run(Some(home), &["history", "--limit", "0"], &[]);
    assert!(output.status.success(), "{output:?}");
    let lines: Vec<&str> = stdout(&output)
        .lines()
        .map(str::to_owned)
        .collect::<Vec<_>>()
        .leak()
        .iter()
        .map(String::as_str)
        .collect();
    assert_eq!(lines.len(), 25, "limit 0 means all");
    assert!(lines[0].contains("entry 24"));
    assert!(lines[24].contains("entry 0"));

    let output = run(Some(home), &["history", "--json", "--limit", "0"], &[]);
    assert!(output.status.success(), "{output:?}");
    let text = stdout(&output);
    assert!(
        text.starts_with("[\n"),
        "pretty JSON array expected: {text}"
    );
    let parsed: Vec<Value> = serde_json::from_str(&text).unwrap();
    assert_eq!(parsed.len(), 25);
    assert_eq!(parsed[0]["id"], "id-24");
    assert_eq!(parsed[0]["text"], "entry 24");
    assert_eq!(parsed[0]["model"], "scribe_v3_live");
    assert_eq!(parsed[0]["language"], "tr");
    assert!(parsed[0].get("started_at").is_some());
    assert!(parsed[0].get("ended_at").is_some());
    assert!(parsed[0].get("duration_ms").is_some());
    assert!(parsed[0].get("error").is_none());
    assert!(parsed[24].get("outcome").is_none());

    // Empty and missing histories are empty successes.
    let empty = tempfile::tempdir().unwrap();
    let output = run(Some(empty.path()), &["history"], &[]);
    assert!(output.status.success());
    assert_eq!(stdout(&output).trim(), "no dictations yet");
    let output = run(Some(empty.path()), &["history", "--json"], &[]);
    assert!(output.status.success());
    assert_eq!(stdout(&output).trim(), "[]");
    assert!(!empty.path().join(".warp").exists());
}

#[test]
fn history_search_is_turkish_lenient_and_joins_words() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    write_history(
        home,
        &[
            entry("old", "ILIK bir şey", 1_700_000_000_000, 1_000),
            entry("mid", "İstanbul manzarası", 1_700_000_001_000, 1_000),
            entry("new", "merhaba dünya", 1_700_000_002_000, 1_000),
        ],
    );

    let output = run(Some(home), &["history", "search", "istanbul"], &[]);
    assert!(output.status.success(), "{output:?}");
    let text = stdout(&output);
    assert!(text.contains("İstanbul manzarası"), "{text}");
    assert!(!text.contains("ILIK"), "{text}");
    assert!(!text.contains("merhaba"), "{text}");

    let output = run(Some(home), &["history", "search", "ilik"], &[]);
    assert!(output.status.success());
    let text = stdout(&output);
    assert!(text.contains("ILIK bir şey"), "{text}");
    assert!(!text.contains("İstanbul"), "{text}");

    let output = run(
        Some(home),
        &["history", "search", "merhaba", "dünya", "--json"],
        &[],
    );
    assert!(output.status.success());
    let parsed: Vec<Value> = serde_json::from_str(&stdout(&output)).unwrap();
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0]["id"], "new");

    for args in [
        &["history", "search"][..],
        &["history", "search", "   "][..],
        &["history", "--limit"][..],
        &["history", "--limit", "nope"][..],
        &["history", "bogus"][..],
        &["history", "clear"][..],
    ] {
        let output = run(Some(home), args, &[]);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        assert!(!stderr(&output).is_empty(), "{args:?}");
    }
    let output = run(Some(home), &["history", "--help"], &[]);
    assert!(output.status.success());
    let text = stdout(&output);
    assert!(text.contains("--limit N"), "{text}");
    assert!(text.contains("history search <text>"), "{text}");
    assert!(text.contains("--json"), "{text}");
}

#[test]
fn corrupt_history_warns_without_echoing_transcript_text() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let sentinel = "SECRET_TRANSCRIPT_SENTINEL";
    let content = format!(r#"{{"schema_version":1,"entries":[{{"text":"{sentinel}"}}"}}"#);
    write_file(&config_dir(home).join("history.json"), &content, 0o600);
    let output = run(Some(home), &["history"], &[]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(stdout(&output).trim(), "no dictations yet");
    let err = stderr(&output);
    assert!(err.contains("not valid history JSON"), "{err}");
    assert!(err.contains(".bak"), "{err}");
    assert!(!err.contains(sentinel), "history warning leaked: {err}");
    assert!(config_dir(home).join("history.json.bak").exists());
}

// ---------------------------------------------------------------------------
// usage
// ---------------------------------------------------------------------------

#[test]
fn usage_sums_this_month_and_all_time_without_network() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let now = now_ms();
    let start = month_start(now);
    write_history(
        home,
        &[
            entry("old", "eski", start.saturating_sub(1_000), 30_000),
            entry("now", "yeni", now, 60_000),
        ],
    );

    let output = run(Some(home), &["usage"], &[]);
    assert!(output.status.success(), "{output:?}");
    let text = stdout(&output);
    assert!(text.contains("this month (UTC): 1 min in 1 take"), "{text}");
    assert!(text.contains("all time:"), "{text}");
    assert!(text.contains("1 min 30 s in 2 takes"), "{text}");

    let output = run(Some(home), &["usage", "--json"], &[]);
    assert!(output.status.success(), "{output:?}");
    let text = stdout(&output);
    assert!(text.starts_with("{\n"), "pretty JSON expected: {text}");
    let value: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["month"]["dictations"], 1);
    assert_eq!(value["month"]["duration_ms"], 60_000);
    assert_eq!(value["all"]["dictations"], 2);
    assert_eq!(value["all"]["duration_ms"], 90_000);

    let empty = tempfile::tempdir().unwrap();
    let output = run(Some(empty.path()), &["usage"], &[]);
    assert!(output.status.success());
    assert!(stdout(&output).contains("no dictations yet"));
    let output = run(Some(empty.path()), &["usage", "--json"], &[]);
    assert!(output.status.success());
    let value: Value = serde_json::from_str(&stdout(&output)).unwrap();
    assert_eq!(value["month"]["dictations"], 0);
    assert_eq!(value["all"]["duration_ms"], 0);
    assert!(!empty.path().join(".warp").exists());

    let output = run(Some(home), &["usage", "--nope"], &[]);
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).contains("unknown usage argument"));
    let output = run(Some(home), &["usage", "--help"], &[]);
    assert!(output.status.success());
    assert!(stdout(&output).contains("usage [--json]"));
}

// ---------------------------------------------------------------------------
// copy-last
// ---------------------------------------------------------------------------

struct CopyFixture {
    dir: tempfile::TempDir,
    home: PathBuf,
    bin: PathBuf,
    clip: PathBuf,
}

impl CopyFixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_path_buf();
        let bin = dir.path().join("bin");
        let clip = dir.path().join("clipboard.txt");
        fs::create_dir_all(&bin).unwrap();
        let script = bin.join("wl-copy");
        fs::write(
            &script,
            "#!/bin/sh\n/bin/cat > \"$WARP_SCRIBE_TEST_CLIP\"\n",
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        Self {
            home,
            bin,
            clip,
            dir,
        }
    }

    fn history(&self, entries: &[Value]) {
        write_history(&self.home, entries);
    }

    fn run(&self, args: &[&str]) -> Output {
        let bin = self.bin.to_string_lossy().into_owned();
        let clip = self.clip.to_string_lossy().into_owned();
        run(
            Some(&self.home),
            args,
            &[
                ("PATH", bin.as_str()),
                ("WARP_SCRIBE_TEST_CLIP", clip.as_str()),
            ],
        )
    }

    fn clip(&self) -> Option<String> {
        fs::read_to_string(&self.clip).ok()
    }
}

#[test]
fn copy_last_copies_newest_or_selected_entry_with_wl_copy() {
    let fixture = CopyFixture::new();
    fixture.history(&[
        entry("old", "birinci metin", 1_700_000_000_000, 1_000),
        entry("new", "merhaba dünya", 1_700_000_001_000, 1_000),
    ]);

    let output = fixture.run(&["copy-last"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(fixture.clip().as_deref(), Some("merhaba dünya"));
    assert!(!fixture.home.join(".warp").join("ipc.port").exists());

    let _ = fs::remove_file(&fixture.clip);
    let output = fixture.run(&["copy-last", "--id", "old"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(fixture.clip().as_deref(), Some("birinci metin"));

    let _ = fs::remove_file(&fixture.clip);
    let output = fixture.run(&["copy-last", "--id=new"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(fixture.clip().as_deref(), Some("merhaba dünya"));

    // Empty history / unknown id / empty text are clear exit-1 failures.
    let empty = CopyFixture::new();
    let output = empty.run(&["copy-last"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let err = stderr(&output);
    assert!(err.contains("no transcript in the history yet"), "{err}");
    let output = empty.run(&["copy-last", "--id", "yok"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        fixture.run(&["copy-last", "--id", "yok"]).status.code(),
        Some(1)
    );

    fixture.history(&[entry("empty", "   ", 1_700_000_000_000, 1_000)]);
    let output = fixture.run(&["copy-last"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(stderr(&output).contains("has no text to copy"));

    // Old flag parsing and usage errors.
    fixture.history(&[entry("new", "metin", 1_700_000_001_000, 1_000)]);
    for args in [
        &["copy-last", "--id"][..],
        &["copy-last", "--id", "  "][..],
        &["copy-last", "--bogus"][..],
    ] {
        let output = fixture.run(args);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
    }
    let output = fixture.run(&["copy-last", "--help"]);
    assert!(output.status.success());
    assert!(stdout(&output).contains("--id <entry>"));
    assert!(stdout(&output).contains("copy-last"));
}

#[test]
fn copy_last_reports_a_missing_wl_copy_clearly() {
    let fixture = CopyFixture::new();
    fixture.history(&[entry("new", "metin", 1_700_000_001_000, 1_000)]);
    let empty_bin = fixture.dir.path().join("empty-bin");
    fs::create_dir_all(&empty_bin).unwrap();
    let empty_bin = empty_bin.to_string_lossy().into_owned();
    let output = run(
        Some(&fixture.home),
        &["copy-last"],
        &[("PATH", empty_bin.as_str())],
    );
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let err = stderr(&output);
    assert!(err.contains("wl-copy"), "{err}");
    assert!(output.stdout.is_empty());
}

// ---------------------------------------------------------------------------
// media status / resume
// ---------------------------------------------------------------------------

fn ticket_with_two_players() -> Ticket {
    Ticket {
        version: TICKET_VERSION,
        id: "ticket-1".to_string(),
        players: vec![
            HeldPlayer {
                bus: "org.mpris.MediaPlayer2.spotify".to_string(),
                identity: "Spotify".to_string(),
                title: Some("Song".to_string()),
                hold: Hold::Paused,
            },
            HeldPlayer {
                bus: "org.mpris.MediaPlayer2.vlc".to_string(),
                identity: "VLC".to_string(),
                title: None,
                hold: Hold::Muted { volume: 0.4 },
            },
        ],
    }
}

fn write_ticket(home: &Path, ticket: &Ticket) {
    write_file(
        &config_dir(home).join("media-pause.json"),
        &serde_json::to_string(ticket).unwrap(),
        0o600,
    );
}

#[test]
fn media_status_reads_the_passive_ticket_and_missing_is_empty_success() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();

    let output = run(Some(home), &["media", "status", "--json"], &[]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(stdout(&output).trim(), "[]");
    let output = run(Some(home), &["media"], &[]);
    assert!(output.status.success());
    assert_eq!(stdout(&output).trim(), "Media: nothing paused by Scribe.");
    assert!(!home.join(".warp").exists());

    let ticket = ticket_with_two_players();
    write_ticket(home, &ticket);
    let ticket_json = fs::read_to_string(config_dir(home).join("media-pause.json")).unwrap();

    let output = run(Some(home), &["media", "status", "--json"], &[]);
    assert!(output.status.success(), "{output:?}");
    let value: Value = serde_json::from_str(&stdout(&output)).unwrap();
    let array = value.as_array().unwrap();
    assert_eq!(array.len(), 2);
    assert_eq!(array[0]["bus"], "org.mpris.MediaPlayer2.spotify");
    assert_eq!(array[0]["identity"], "Spotify");
    assert_eq!(array[0]["title"], "Song");
    assert_eq!(array[0]["hold"]["mode"], "paused");
    assert_eq!(array[1]["identity"], "VLC");
    assert_eq!(array[1]["hold"]["mode"], "muted");
    assert_eq!(array[1]["hold"]["volume"], 0.4);
    assert_eq!(
        fs::read_to_string(config_dir(home).join("media-pause.json")).unwrap(),
        ticket_json,
        "media status must not alter the passive ticket"
    );

    let output = run(Some(home), &["media", "status"], &[]);
    assert!(output.status.success());
    let text = stdout(&output);
    assert!(text.contains("paused: Spotify — Song"), "{text}");
    assert!(text.contains("muted: VLC"), "{text}");

    // Corrupt and future-version tickets are empty successes, untouched.
    for bad in ["{not json", r#"{"version":2,"id":"future","players":[]}"#] {
        write_file(&config_dir(home).join("media-pause.json"), bad, 0o600);
        let output = run(Some(home), &["media", "status", "--json"], &[]);
        assert!(output.status.success(), "{bad}: {output:?}");
        assert_eq!(stdout(&output).trim(), "[]");
        assert_eq!(
            fs::read_to_string(config_dir(home).join("media-pause.json")).unwrap(),
            bad,
            "status must not delete/rewrite a corrupt ticket"
        );
    }
    let output = run(Some(home), &["media", "bogus"], &[]);
    assert_eq!(output.status.code(), Some(2));
    let output = run(Some(home), &["media", "--help"], &[]);
    assert!(output.status.success());
    let help = stdout(&output);
    assert!(help.contains("media resume"));
    assert!(help.contains("--json"));
}

#[test]
fn media_resume_works_without_the_app_and_with_no_ticket() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let extra = [
        (
            "DBUS_SESSION_BUS_ADDRESS",
            "unix:path=/nonexistent/warp-scribe-test-bus",
        ),
        ("XDG_RUNTIME_DIR", "/nonexistent/warp-scribe-test-runtime"),
    ];

    // Missing ticket: quiet success, nothing created.
    let output = run(Some(home), &["media", "resume"], &extra);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(stdout(&output).trim(), "Nothing was paused by Scribe.");
    assert!(!home.join(".warp").exists());

    // A crash-left ticket is retired even with no app and no reachable player
    // service; no real MPRIS service is contacted (the session bus is invalid).
    write_ticket(home, &ticket_with_two_players());
    let output = run(Some(home), &["media", "resume"], &extra);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(stdout(&output).trim(), "Media resumed.");
    assert!(
        !config_dir(home).join("media-pause.json").exists(),
        "resume retires the ticket"
    );
    assert!(!config_dir(home).join("ipc.port").exists());
}

// ---------------------------------------------------------------------------
// transcribe --file
// ---------------------------------------------------------------------------

#[test]
fn transcribe_help_and_usage_errors() {
    let output = run(None, &["transcribe", "--help"], &[]);
    assert!(output.status.success());
    let text = stdout(&output);
    for flag in ["--file", "--mode", "--json", "--events", "--pace"] {
        assert!(text.contains(flag), "help omits {flag}: {text}");
    }
    assert!(text.contains("batch|realtime"));
    assert!(text.contains("realtime|none"));

    for args in [
        &["transcribe"][..],
        &["transcribe", "--file"][..],
        &["transcribe", "--file", "x.wav", "--mode", "live"][..],
        &["transcribe", "--file", "x.wav", "--pace", "fast"][..],
        &["transcribe", "--file", "x.wav", "--bogus"][..],
    ] {
        let output = run(None, args, &[]);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        assert!(output.stdout.is_empty(), "{args:?}: {}", stdout(&output));
        assert!(!stderr(&output).is_empty(), "{args:?}");
        assert!(
            stderr(&output).contains("Usage:"),
            "{args:?}: {}",
            stderr(&output)
        );
    }
}

#[test]
fn transcribe_cli_setup_failures_keep_json_parseable_without_writing() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let wav = dir.path().join("sample.wav");
    fs::write(&wav, mono_wav(&[0i16; 1_600])).unwrap();

    // Missing key: valid JSON, duration parsed from the WAV, no state created.
    let output = run(
        Some(home),
        &["transcribe", "--file", wav.to_str().unwrap(), "--json"],
        &[],
    );
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["text"], "");
    assert_eq!(value["segments"], json!([]));
    assert_eq!(value["model"], "scribe_v3_live");
    assert!((value["duration_s"].as_f64().unwrap() - 0.1).abs() < 1e-9);
    assert!(
        value["error"].as_str().unwrap().contains("API key"),
        "{}",
        value["error"]
    );
    let err = stderr(&output);
    assert!(err.contains("API key"), "{err}");
    assert!(!err.contains("0.1"));
    assert!(!home.join(".warp").exists());

    // Batch mode names the batch model in the setup failure.
    let output = run(
        Some(home),
        &[
            "transcribe",
            "--file",
            wav.to_str().unwrap(),
            "--mode",
            "batch",
            "--json",
        ],
        &[],
    );
    assert_eq!(output.status.code(), Some(1));
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["model"], BATCH_MODEL);
    assert!((value["duration_s"].as_f64().unwrap() - 0.1).abs() < 1e-9);
    assert!(value["error"].as_str().unwrap().contains("API key"));

    // --events with --json must not pollute stdout with non-JSON lines.
    let output = run(
        Some(home),
        &[
            "transcribe",
            "--file",
            wav.to_str().unwrap(),
            "--json",
            "--events",
        ],
        &[],
    );
    assert_eq!(output.status.code(), Some(1));
    let _: Value = serde_json::from_slice(&output.stdout).unwrap();

    // Without --json, a failure prints no stdout and explains on stderr.
    let output = run(
        Some(home),
        &["transcribe", "--file", wav.to_str().unwrap()],
        &[],
    );
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty());
    assert!(stderr(&output).contains("API key"));

    // Invalid WAV: valid JSON failure with duration 0 and the WAV reason.
    let bad = dir.path().join("bad.wav");
    fs::write(&bad, b"not a wave file").unwrap();
    let output = run(
        Some(home),
        &["transcribe", "--file", bad.to_str().unwrap(), "--json"],
        &[],
    );
    assert_eq!(output.status.code(), Some(1));
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["duration_s"].as_f64(), Some(0.0));
    assert!(value["error"].as_str().unwrap().contains("WAV"));

    // Malformed settings are a setup failure that still prints valid JSON,
    // leaves the file unchanged and creates no backup.
    let bad_settings = r#"{"schema_version":1,"model":"#;
    write_file(&config_dir(home).join("settings.json"), bad_settings, 0o600);
    let output = run(
        Some(home),
        &["transcribe", "--file", wav.to_str().unwrap(), "--json"],
        &[],
    );
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["duration_s"].as_f64(), Some(0.0));
    assert!(
        value["error"]
            .as_str()
            .unwrap()
            .contains("invalid settings"),
        "{}",
        value["error"]
    );
    assert_eq!(
        fs::read_to_string(config_dir(home).join("settings.json")).unwrap(),
        bad_settings
    );
    assert!(!config_dir(home).join("settings.json.bak").exists());
    assert!(!stderr(&output).contains(SECRET));
}

// ---------------------------------------------------------------------------
// Running-app status --json held-player fields (fake door)
// ---------------------------------------------------------------------------

#[test]
fn status_json_exposes_held_players_and_retry_fields_from_the_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let config = config_dir(home);
    fs::create_dir_all(&config).unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    door::publish_endpoint_in(&config, port, "test-door-token").unwrap();

    let server = thread::spawn(move || {
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let request: Request = serde_json::from_str(line.trim()).unwrap();
            assert_eq!(request.token, "test-door-token");
            assert_eq!(request.command, DoorCommand::Status);
            let status = StatusSnapshot {
                phase: "idle".to_string(),
                elapsed_ms: 0,
                phase_elapsed_ms: 0,
                model: "scribe_v3_live".to_string(),
                last_error: None,
                last_transcript: Some("status transcript".to_string()),
                spool: None,
                live: Default::default(),
                last_outcome: Some("copied".to_string()),
                retry_available: true,
                held_players: vec![HeldPlayerSummary {
                    identity: "Spotify".to_string(),
                    mode: "paused".to_string(),
                }],
            };
            let response = Response::ok(status);
            writeln!(stream, "{}", serde_json::to_string(&response).unwrap()).unwrap();
        }
    });

    let output = run(Some(home), &["status", "--json"], &[]);
    assert!(output.status.success(), "{output:?}");
    let value: Value = serde_json::from_str(&stdout(&output)).unwrap();
    assert_eq!(value["retry_available"], true);
    assert_eq!(value["last_outcome"], "copied");
    assert_eq!(
        value["held_players"],
        json!([{"identity": "Spotify", "mode": "paused"}])
    );
    assert_eq!(value["last_transcript"], "status transcript");

    let output = run(Some(home), &["status"], &[]);
    assert!(output.status.success(), "{output:?}");
    let human = stdout(&output);
    assert!(human.contains("held players: Spotify (paused)"), "{human}");

    server.join().unwrap();
}

// ---------------------------------------------------------------------------
// Standalone commands never launch the app or create state
// ---------------------------------------------------------------------------

#[test]
fn standalone_commands_do_not_require_or_create_the_app() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let wav = dir.path().join("bad.wav");
    fs::write(&wav, b"not a wave file").unwrap();
    let invalid_bus = [
        (
            "DBUS_SESSION_BUS_ADDRESS",
            "unix:path=/nonexistent/warp-scribe-test-bus",
        ),
        ("XDG_RUNTIME_DIR", "/nonexistent/warp-scribe-test-runtime"),
    ];

    let wav_arg = wav.to_str().unwrap();
    let cases = [
        ("config path", &["config", "path"][..], &[][..]),
        ("config check", &["config", "check"][..], &[][..]),
        ("history", &["history"][..], &[][..]),
        ("usage", &["usage"][..], &[][..]),
        ("copy-last", &["copy-last"][..], &[][..]),
        ("media status", &["media", "status"][..], &[][..]),
        ("media resume", &["media", "resume"][..], &invalid_bus[..]),
        (
            "transcribe",
            &["transcribe", "--file", wav_arg, "--json"][..],
            &[][..],
        ),
    ];
    for (name, args, extra) in cases {
        let output = run(Some(&home), args, extra);
        assert!(
            output
                .status
                .code()
                .is_some_and(|code| code == 0 || code == 1),
            "{name}: {output:?}"
        );
        assert!(
            !home.join(".warp").exists(),
            "{name} must not create app state (got {:?})",
            fs::read_dir(&home)
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect::<Vec<_>>()
        );
    }
    // The fake-door test above is the only one that writes scratch endpoint
    // files; no real door/app process was launched here.
}
