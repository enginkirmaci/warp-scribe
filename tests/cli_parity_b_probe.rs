//! T34 phase 1: app-required `settings` and `retry-last` against a real
//! temporary core/door with a scripted session. No live API, microphone,
//! clipboard, fcitx5, compositor, player or app process is contacted.

#![cfg(target_os = "linux")]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use warp_scribe_core::control::{self, ControlConfig, CoreHandle};
use warp_scribe_core::door::LiveStatus;
use warp_scribe_core::history::{Entry, now_ms};
use warp_scribe_core::inject::{
    DictationVerb, HistoryPasteOutcome, InjectError, PasteHistoryResult,
};
use warp_scribe_core::paths::{Env, Paths};
use warp_scribe_core::recovery::{RetryAction, RetryResult};
use warp_scribe_core::session::{Phase, Pump, SessionControl, SessionError, Snapshot};

const CLI: &str = env!("CARGO_BIN_EXE_warp-scribe-cli");
const SECRET: &str = "test-settings-key-do-not-print-9f8e";

fn cli(home: &Path, args: &[&str]) -> Output {
    Command::new(CLI)
        .args(args)
        .env_clear()
        .env("HOME", home)
        .output()
        .expect("spawn warp-scribe-cli")
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("UTF-8 stdout")
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("UTF-8 stderr")
}

// ---------------------------------------------------------------------------
// Scripted session behind a real temporary core and door
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct FakeState {
    phase: Arc<Mutex<Phase>>,
    snapshot: Arc<Mutex<Snapshot>>,
    calls: Arc<Mutex<Vec<String>>>,
    retry_result: Arc<Mutex<RetryResult>>,
    paste_result: Arc<Mutex<Result<PasteHistoryResult, InjectError>>>,
}

impl FakeState {
    fn new() -> Self {
        let snapshot = Snapshot {
            phase: Phase::Idle,
            elapsed: Duration::ZERO,
            phase_elapsed: Duration::ZERO,
            model: "scribe_v3_live".to_string(),
            last_error: None,
            last_transcript: None,
            spool: None,
        };
        let phase = snapshot.phase;
        Self {
            phase: Arc::new(Mutex::new(phase)),
            snapshot: Arc::new(Mutex::new(snapshot)),
            calls: Arc::new(Mutex::new(Vec::new())),
            retry_result: Arc::new(Mutex::new(RetryResult::no_take())),
            paste_result: Arc::new(Mutex::new(Err(InjectError::Paste(
                "history paste was not scripted".to_string(),
            )))),
        }
    }

    fn calls(&self) -> Vec<String> {
        self.calls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn phase(&self) -> Phase {
        *self
            .phase
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn set_phase(&self, phase: Phase) {
        *self
            .phase
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = phase;
        self.snapshot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .phase = phase;
    }

    fn set_retry(&self, result: RetryResult) {
        *self
            .retry_result
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = result;
    }

    fn set_paste(&self, result: Result<PasteHistoryResult, InjectError>) {
        *self
            .paste_result
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = result;
    }
}

struct FakeSession {
    state: FakeState,
}

impl SessionControl for FakeSession {
    async fn start(&mut self, _verb: DictationVerb) -> Result<(), SessionError> {
        self.state.set_phase(Phase::Recording);
        Ok(())
    }

    async fn pump(&mut self) -> Result<Pump, SessionError> {
        if self.state.phase() == Phase::Recording {
            tokio::time::sleep(Duration::from_millis(10)).await;
            Ok(Pump::Continue)
        } else {
            Ok(Pump::Finished)
        }
    }

    async fn stop(&mut self) -> Result<Snapshot, SessionError> {
        self.state.set_phase(Phase::Idle);
        Ok(self.status())
    }

    async fn update_keyterms(&mut self, keyterms: &[String]) -> Result<(), SessionError> {
        self.state
            .calls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(format!("keyterms:{}", keyterms.join(",")));
        Ok(())
    }

    async fn cancel(&mut self) {
        self.state.set_phase(Phase::Idle);
    }

    async fn abort_connecting(&mut self) {
        self.state.set_phase(Phase::Idle);
    }

    fn status(&self) -> Snapshot {
        self.state
            .snapshot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn phase(&self) -> Phase {
        *self
            .state
            .phase
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn apply_settings(&mut self, settings: &warp_scribe_core::settings::Settings) {
        self.state
            .calls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(format!("apply:{}:{}", settings.model, settings.tones));
    }

    async fn retry_last(&mut self) -> RetryResult {
        self.state
            .calls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push("retry_last".to_string());
        self.state
            .retry_result
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    async fn paste_history(&mut self, text: &str) -> Result<PasteHistoryResult, InjectError> {
        self.state
            .calls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(format!("paste:{text}"));
        self.state
            .paste_result
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

struct Running {
    // Drop order: shut the core down before removing the scratch directory.
    _handle: CoreHandle,
    home: PathBuf,
    paths: Paths,
    state: FakeState,
    _dir: tempfile::TempDir,
}

impl Running {
    fn start() -> Self {
        Self::start_with_entries(Vec::new())
    }

    fn start_with_entries(entries: Vec<Entry>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_path_buf();
        let env = Env::new([("HOME", home.to_string_lossy().into_owned())]);
        let paths = Paths::discover(&env).unwrap();
        if !entries.is_empty() {
            fs::create_dir_all(&paths.config_dir).unwrap();
            let document = serde_json::json!({
                "schema_version": 1,
                "entries": entries,
            });
            fs::write(
                &paths.history_file,
                serde_json::to_vec_pretty(&document).unwrap(),
            )
            .unwrap();
            fs::set_permissions(&paths.history_file, fs::Permissions::from_mode(0o600)).unwrap();
        }
        let state = FakeState::new();
        let handle = control::start(
            FakeSession {
                state: state.clone(),
            },
            ControlConfig::new(env).with_live(LiveStatus::default()),
        )
        .expect("temporary core starts");
        Self {
            _handle: handle,
            home,
            paths,
            state,
            _dir: dir,
        }
    }

    fn settings_file(&self) -> PathBuf {
        self.paths.settings_file.clone()
    }

    fn write_key(&self, value: &str) {
        fs::create_dir_all(&self.paths.config_dir).unwrap();
        fs::write(&self.paths.key_file, format!("{value}\n")).unwrap();
        fs::set_permissions(&self.paths.key_file, fs::Permissions::from_mode(0o600)).unwrap();
    }

    fn settings_json(&self) -> Value {
        serde_json::from_slice(&fs::read(self.settings_file()).unwrap()).unwrap()
    }
}

fn history_entry(id: &str, text: &str, ended_at: u64) -> Entry {
    let mut entry = Entry::finished(
        "scribe_v3_live",
        "tr",
        text,
        Duration::from_millis(1_000),
        ended_at,
    );
    entry.id = id.to_string();
    entry
}

fn settings_result(action: RetryAction, text: &str, error: Option<&str>) -> RetryResult {
    RetryResult {
        action,
        text: text.to_string(),
        take: Some(PathBuf::from("/tmp/failed-take.wav")),
        transcript: Some(PathBuf::from("/tmp/failed-take.txt")),
        error: error.map(str::to_string),
        model: Some("scribe_v3".to_string()),
        duration: Duration::from_millis(1_500),
    }
}

// ---------------------------------------------------------------------------
// settings get/set
// ---------------------------------------------------------------------------

#[test]
fn settings_reports_all_schema_fields_path_and_key_presence_never_the_key() {
    let running = Running::start();
    let home = running.home.as_path();

    let output = cli(home, &["settings"]);
    assert!(output.status.success(), "{output:?}");
    let text = stdout(&output);
    let labels = [
        "config:",
        "engine:",
        "fallback_to_local:",
        "dictation_mode:",
        "batch_no_verbatim:",
        "batch_numbers_format:",
        "batch_tag_audio_events:",
        "model:",
        "language:",
        "whisper_language:",
        "whisper_model:",
        "whisper_threads:",
        "whisper_beam:",
        "whisper_adaptive_audio_ctx:",
        "whisper_device:",
        "commit:",
        "vad_silence_threshold_secs:",
        "keyterms:",
        "filter_background_audio:",
        "multilang_mode:",
        "secondary_languages:",
        "keepalive_interval_ms:",
        "reconnect_context:",
        "inject:",
        "show_popup:",
        "overlay_collapse_secs:",
        "tones:",
        "pause_media:",
        "live_preedit:",
        "hold_live:",
        "commit_timeout_ms:",
        "clipboard:",
        "paste_settle_ms:",
        "max_session_secs:",
        "history:",
        "history_retention_days:",
        "history_retention_entries:",
        "start_at_login:",
        "close_to_tray:",
        "reduce_motion:",
        "shortcut:",
        "window_box:",
        "key:",
    ];
    assert_eq!(text.lines().count(), labels.len(), "{text}");
    for label in labels {
        assert!(
            text.lines()
                .any(|line| line.starts_with(&format!("{label} "))),
            "missing {label} in:\n{text}"
        );
    }
    assert!(
        !text.contains("osd:"),
        "old osd name must not appear: {text}"
    );
    assert!(text.contains("model: scribe_v3_live"), "{text}");
    assert!(text.contains("engine: elevenlabs"), "{text}");
    assert!(text.contains("fallback_to_local: false"), "{text}");
    assert!(text.contains("dictation_mode: live"), "{text}");
    assert!(text.contains("batch_no_verbatim: true"), "{text}");
    assert!(text.contains("batch_numbers_format: digits"), "{text}");
    assert!(text.contains("batch_tag_audio_events: false"), "{text}");
    assert!(text.contains("shortcut: right-alt"), "{text}");
    assert!(text.contains("show_popup: true"), "{text}");
    assert!(text.contains("key: missing"), "{text}");
    assert!(
        text.contains(&format!("config: {}", running.settings_file().display())),
        "{text}"
    );
    assert!(stderr(&output).is_empty());

    // The get spelling and JSON snapshot are equivalent; key_present is a
    // boolean and the key value never appears.
    let get = cli(home, &["settings", "get", "--json"]);
    assert!(get.status.success(), "{get:?}");
    let value: Value = serde_json::from_str(&stdout(&get)).unwrap();
    assert_eq!(
        value["path"],
        running.settings_file().to_string_lossy().as_ref()
    );
    assert_eq!(value["model"], "scribe_v3_live");
    assert_eq!(value["engine"], "elevenlabs");
    assert_eq!(value["fallback_to_local"], false);
    assert_eq!(value["language"], "auto");
    assert_eq!(value["whisper_language"], "auto");
    assert_eq!(value["whisper_model"], "medium_q8_0");
    assert_eq!(value["whisper_threads"], "auto");
    assert_eq!(value["whisper_beam"], 5);
    assert_eq!(value["whisper_adaptive_audio_ctx"], false);
    assert_eq!(value["whisper_device"], "cpu");
    assert_eq!(value["show_popup"], true);
    assert_eq!(value["key_present"], false);
    assert_eq!(value["window_box"], Value::Null);
    assert_eq!(value["keyterms"], serde_json::json!([]));
    assert_eq!(value["secondary_languages"], serde_json::json!([]));
    assert!(value.get("osd").is_none());
    assert!(value.get("key").is_none(), "only key_present may appear");
    assert!(!stdout(&get).contains(SECRET));

    // A stored key flips key_present and human `key: present`, without value.
    running.write_key(SECRET);
    let output = cli(home, &["settings", "get", "--json"]);
    assert!(output.status.success(), "{output:?}");
    let value: Value = serde_json::from_str(&stdout(&output)).unwrap();
    assert_eq!(value["key_present"], true);
    assert!(!stdout(&output).contains(SECRET));
    let output = cli(home, &["settings"]);
    assert!(output.status.success(), "{output:?}");
    assert!(
        stdout(&output).contains("key: present"),
        "{}",
        stdout(&output)
    );
    assert!(!stdout(&output).contains(SECRET));
    assert!(!stderr(&output).contains(SECRET));
}

#[test]
fn settings_set_validates_writes_atomically_and_applies_live() {
    let running = Running::start();
    let home = running.home.as_path();

    let output = cli(
        home,
        &[
            "settings",
            "set",
            "model",
            "scribe_v2_realtime",
            "language",
            "tr",
            "whisper_language",
            "en",
            "whisper_model",
            "small_q8_0",
            "whisper_threads",
            "8",
            "whisper_beam",
            "2",
            "whisper_adaptive_audio_ctx",
            "true",
            "whisper_device",
            "vulkan",
            "keyterms",
            "alpha, beta",
            "secondary_languages",
            "en, de",
            "dictation_mode",
            "batch",
            "batch_no_verbatim",
            "false",
            "batch_numbers_format",
            "words",
            "batch_tag_audio_events",
            "true",
            "tones",
            "false",
            "inject",
            "clipboard",
            "overlay_collapse_secs",
            "12",
        ],
    );
    assert!(output.status.success(), "{output:?}");
    let text = stdout(&output);
    assert!(text.contains("model: scribe_v2_realtime"), "{text}");
    assert!(text.contains("language: tr"), "{text}");
    assert!(text.contains("whisper_language: en"), "{text}");
    assert!(text.contains("whisper_model: small_q8_0"), "{text}");
    assert!(text.contains("whisper_threads: 8"), "{text}");
    assert!(text.contains("whisper_beam: 2"), "{text}");
    assert!(text.contains("whisper_adaptive_audio_ctx: true"), "{text}");
    assert!(text.contains("whisper_device: vulkan"), "{text}");
    assert!(text.contains("keyterms: alpha, beta"), "{text}");
    assert!(text.contains("secondary_languages: en, de"), "{text}");
    assert!(text.contains("dictation_mode: batch"), "{text}");
    assert!(text.contains("batch_no_verbatim: false"), "{text}");
    assert!(text.contains("batch_numbers_format: words"), "{text}");
    assert!(text.contains("batch_tag_audio_events: true"), "{text}");
    assert!(text.contains("tones: false"), "{text}");
    assert!(text.contains("inject: clipboard"), "{text}");
    assert!(text.contains("overlay_collapse_secs: 12"), "{text}");
    let note = stderr(&output);
    assert!(note.contains("saved and applied"), "{note}");
    assert!(!text.contains(SECRET));

    let written = running.settings_json();
    assert_eq!(written["model"], "scribe_v2_realtime");
    assert_eq!(written["language"], "tr");
    assert_eq!(written["whisper_language"], "en");
    assert_eq!(written["whisper_model"], "small_q8_0");
    assert_eq!(written["whisper_threads"], "8");
    assert_eq!(written["whisper_beam"], 2);
    assert_eq!(written["whisper_adaptive_audio_ctx"], true);
    assert_eq!(written["whisper_device"], "vulkan");
    assert_eq!(written["keyterms"], serde_json::json!(["alpha", "beta"]));
    assert_eq!(
        written["secondary_languages"],
        serde_json::json!(["en", "de"])
    );
    assert_eq!(written["dictation_mode"], "batch");
    assert_eq!(written["batch_no_verbatim"], false);
    assert_eq!(written["batch_numbers_format"], "words");
    assert_eq!(written["batch_tag_audio_events"], true);
    assert_eq!(written["tones"], false);
    assert_eq!(written["inject"], "clipboard");
    assert_eq!(written["overlay_collapse_secs"], 12);
    assert!(
        running
            .state
            .calls()
            .iter()
            .any(|call| call == "apply:scribe_v2_realtime:false"),
        "idle set applies the whole document to the session: {:?}",
        running.state.calls()
    );
    // JSON response on set is the updated snapshot and the note stays stderr.
    let output = cli(home, &["settings", "set", "tones", "true", "--json"]);
    assert!(output.status.success(), "{output:?}");
    let value: Value = serde_json::from_str(&stdout(&output)).unwrap();
    assert_eq!(value["tones"], true);
    assert_eq!(value["model"], "scribe_v2_realtime");
    assert!(!stdout(&output).contains("saved and applied"));
    assert!(stderr(&output).contains("saved and applied"));

    // Invalid value and unknown key: exit 1, clear error, file left
    // byte-identical, and the running snapshot unchanged.
    let stored_before = fs::read(running.settings_file()).unwrap();
    let before_reset = stored_before.clone();
    for (key, value, expected) in [
        (
            "vad_silence_threshold_secs",
            "9",
            "vad_silence_threshold_secs",
        ),
        ("model", "", "model"),
        ("engine", "medium", "engine"),
        ("fallback_to_local", "maybe", "fallback_to_local"),
        ("dictation_mode", "stream", "dictation_mode"),
        ("batch_numbers_format", "roman", "batch_numbers_format"),
        ("batch_no_verbatim", "maybe", "batch_no_verbatim"),
        ("batch_tag_audio_events", "maybe", "batch_tag_audio_events"),
        ("not_a_setting", "1", "unknown setting"),
        ("show_popup", "maybe", "show_popup"),
    ] {
        let output = cli(home, &["settings", "set", key, value]);
        assert_eq!(output.status.code(), Some(1), "{key}: {output:?}");
        assert!(output.stdout.is_empty());
        let err = stderr(&output);
        assert!(err.contains(expected), "{key}: {err}");
        assert!(!err.contains(SECRET));
        assert_eq!(
            fs::read(running.settings_file()).unwrap(),
            before_reset,
            "{key} must not partially change the file"
        );
    }
    let output = cli(home, &["settings", "get", "--json"]);
    assert!(output.status.success());
    let value: Value = serde_json::from_str(&stdout(&output)).unwrap();
    assert_eq!(value["tones"], true);
    assert_eq!(value["vad_silence_threshold_secs"], 2.5);
}

#[test]
fn settings_set_mid_take_only_accepts_keyterms_and_forwards_them() {
    let running = Running::start();
    let home = running.home.as_path();
    running.state.set_phase(Phase::Recording);

    let stored_before = fs::read(running.settings_file()).ok();

    let output = cli(home, &["settings", "set", "tones", "false"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty());
    let err = stderr(&output);
    assert!(
        err.contains("stop the current dictation before changing settings"),
        "{err}"
    );
    assert_eq!(fs::read(running.settings_file()).ok(), stored_before);

    // keyterms alone is accepted, written, and forwarded to the live session.
    let output = cli(home, &["settings", "set", "keyterms", "alpha, beta"]);
    assert!(output.status.success(), "{output:?}");
    let text = stdout(&output);
    assert!(text.contains("keyterms: alpha, beta"), "{text}");
    let note = stderr(&output);
    assert!(
        note.contains("saved and applied to the running take"),
        "{note}"
    );
    assert_eq!(
        running.settings_json()["keyterms"],
        serde_json::json!(["alpha", "beta"])
    );
    assert!(
        running
            .state
            .calls()
            .iter()
            .any(|call| call == "keyterms:alpha,beta"),
        "live update_keyterms must be called: {:?}",
        running.state.calls()
    );

    // Mixing keyterms with another key mid-take refuses the whole request and
    // leaves the file untouched.
    let before = fs::read(running.settings_file()).unwrap();
    let output = cli(
        home,
        &["settings", "set", "keyterms", "gamma", "tones", "false"],
    );
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(stderr(&output).contains("stop the current dictation before changing settings"));
    assert_eq!(fs::read(running.settings_file()).unwrap(), before);

    running.state.set_phase(Phase::Idle);
    let output = cli(home, &["settings", "set", "tones", "false"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(running.settings_json()["tones"], false);
}

#[test]
fn settings_usage_errors_and_missing_app() {
    let running = Running::start();
    let home = running.home.as_path();
    for args in [
        &["settings", "get", "extra"][..],
        &["settings", "set"][..],
        &["settings", "set", "tones"][..],
        &["settings", "set", "tones", "false", "pause_media"][..],
        &["settings", "bogus"][..],
    ] {
        let output = cli(home, args);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
        assert!(!stderr(&output).is_empty(), "{args:?}");
    }
    let output = cli(home, &["settings", "--help"]);
    assert!(output.status.success());
    let help = stdout(&output);
    assert!(help.contains("settings set <key> <value>"), "{help}");
    for key in [
        "engine",
        "fallback_to_local",
        "dictation_mode",
        "batch_no_verbatim",
        "batch_numbers_format",
        "batch_tag_audio_events",
        "model",
        "language",
        "whisper_language",
        "commit",
        "vad_silence_threshold_secs",
        "keyterms",
        "filter_background_audio",
        "multilang_mode",
        "secondary_languages",
        "keepalive_interval_ms",
        "reconnect_context",
        "inject",
        "live_preedit",
        "hold_live",
        "commit_timeout_ms",
        "clipboard",
        "paste_settle_ms",
        "show_popup",
        "tones",
        "pause_media",
        "max_session_secs",
        "history",
        "history_retention_days",
        "history_retention_entries",
        "start_at_login",
        "close_to_tray",
        "reduce_motion",
    ] {
        assert!(help.contains(key), "help omits {key}: {help}");
    }
    assert!(help.contains("osd"), "rename note missing: {help}");

    // Missing app: clear exit-1 sentence, no auto-launch, no state created.
    let dir = tempfile::tempdir().unwrap();
    let empty = dir.path();
    for args in [
        &["settings"][..],
        &["settings", "get"][..],
        &["settings", "set", "tones", "false"][..],
    ] {
        let output = cli(empty, args);
        assert_eq!(output.status.code(), Some(1), "{args:?}: {output:?}");
        assert_eq!(stderr(&output).trim(), "Warp Scribe is not running");
        assert!(output.stdout.is_empty());
    }
    assert!(!empty.join(".warp").exists());
}

// ---------------------------------------------------------------------------
// retry-last
// ---------------------------------------------------------------------------

#[test]
fn retry_last_quiet_no_take_success_needs_no_key_and_never_prints_a_transcript() {
    let running = Running::start();
    let home = running.home.as_path();
    assert!(
        !running.paths.key_file.exists(),
        "the no-take path must not require a key"
    );

    let output = cli(home, &["retry-last"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(stdout(&output).trim(), "No failed recording to retry.");
    assert!(stderr(&output).is_empty());
    assert!(
        !running.paths.key_file.exists(),
        "no key was requested/created"
    );
    assert!(
        running
            .state
            .calls()
            .iter()
            .any(|call| call == "retry_last")
    );
    assert!(!home.join(".warp/scribe/settings.json").exists());

    // Pasted: safe summary only (count + destination), never text.
    let transcript = "TRANSCRIPT_SENTINEL_MUST_NOT_BE_PRINTED";
    running
        .state
        .set_retry(settings_result(RetryAction::Pasted, transcript, None));
    let output = cli(home, &["retry-last"]);
    assert!(output.status.success(), "{output:?}");
    let text = stdout(&output);
    assert!(
        text.contains(
            "Retried failed-take.wav: pasted 39 characters; the text is recorded in history when history is enabled (finished marker /tmp/failed-take.txt)."
        ),
        "{text}"
    );
    assert!(stderr(&output).is_empty());
    assert!(
        !text.contains(transcript),
        "CLI leaked the transcript: {text}"
    );
    assert!(!stderr(&output).contains(transcript));
    // The controller intentionally records the recovered text in history.
    let history = fs::read_to_string(&running.paths.history_file).unwrap();
    assert!(history.contains("TRANSCRIPT_SENTINEL_MUST_NOT_BE_PRINTED"));
    assert!(history.contains("\"source\": \"retry-last\""));

    // Copied: clipboard note, no transcript in output.
    running.state.set_retry(settings_result(
        RetryAction::Copied,
        "SECRET_COPIED_TEXT",
        None,
    ));
    let output = cli(home, &["retry-last"]);
    assert!(output.status.success(), "{output:?}");
    let text = stdout(&output);
    assert!(text.contains("insertion was unavailable"), "{text}");
    assert!(
        text.contains(
            "the text is on the clipboard and is recorded in history when history is enabled (finished marker /tmp/failed-take.txt)"
        ),
        "{text}"
    );
    assert!(!text.contains("SECRET_COPIED_TEXT"));
    assert!(!stderr(&output).contains("SECRET_COPIED_TEXT"));

    // NoSpeech is a safe success.
    running
        .state
        .set_retry(settings_result(RetryAction::NoSpeech, "", None));
    let output = cli(home, &["retry-last"]);
    assert!(output.status.success(), "{output:?}");
    assert!(stdout(&output).contains("no speech was detected"));
    assert!(stdout(&output).contains("the take was removed"));
}

#[test]
fn retry_last_failure_busy_missing_app_and_usage_errors() {
    let running = Running::start();
    let home = running.home.as_path();

    // Failure: exit 1, next-step error once on stderr, no transcript.
    running.state.set_retry(RetryResult {
        action: RetryAction::Failed,
        text: String::new(),
        take: Some(PathBuf::from("/tmp/failed-take.wav")),
        transcript: None,
        error: Some("no ElevenLabs API key; add one in Settings or save the key file".to_string()),
        model: None,
        duration: Duration::ZERO,
    });
    let output = cli(home, &["retry-last"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty());
    let err = stderr(&output);
    assert_eq!(
        err.lines().collect::<Vec<_>>(),
        vec!["warp-scribe-cli: no ElevenLabs API key; add one in Settings or save the key file"]
    );

    // Busy mid-take: refused before touching the recovery path.
    running.state.set_phase(Phase::Recording);
    let calls_before = running.state.calls();
    let output = cli(home, &["retry-last"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty());
    assert!(
        stderr(&output).contains("stop the current dictation before retrying a recording"),
        "{:?}",
        stderr(&output)
    );
    assert_eq!(
        running.state.calls(),
        calls_before,
        "a busy retry must not touch the retry backend"
    );

    // Usage and help.
    let output = cli(home, &["retry-last", "extra"]);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(stderr(&output).contains("unexpected argument `extra` for retry-last"));
    let output = cli(home, &["retry-last", "--help"]);
    assert!(output.status.success());
    assert!(stdout(&output).contains("warp-scribe-cli retry-last"));
    assert!(stdout(&output).contains("Warp Scribe is not running"));

    let help = stdout(&cli(home, &["--help"]));
    assert!(help.contains("retry-last"), "{help}");
    assert!(help.contains("settings [--json]"), "{help}");

    // Missing app: clear exit-1 sentence and no auto-launch/state.
    let dir = tempfile::tempdir().unwrap();
    let empty = dir.path();
    let output = cli(empty, &["retry-last"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(stderr(&output).trim(), "Warp Scribe is not running");
    assert!(output.stdout.is_empty());
    assert!(!empty.join(".warp").exists());
}

// ---------------------------------------------------------------------------
// history clear (app-required)
// ---------------------------------------------------------------------------

#[test]
fn history_clear_counts_through_the_app_and_requires_yes_to_clear() {
    let now = now_ms();
    let running = Running::start_with_entries(vec![
        history_entry("old", "birinci metin", now - 2_000),
        history_entry("new", "ikinci metin", now - 1_000),
    ]);
    let home = running.home.as_path();

    // Without --yes: exact count through the running app, exit 0, unchanged.
    let output = cli(home, &["history", "clear"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        stdout(&output),
        "This removes 2 history entries.\nRun `warp-scribe-cli history clear --yes` to confirm.\n"
    );
    assert!(stderr(&output).is_empty());
    let (history, warnings) = warp_scribe_core::history::History::open(&running.paths.history_file);
    assert!(warnings.is_empty());
    assert_eq!(history.len(), 2);

    // The global --json flag is accepted and ignored for clear (both before
    // and after the subcommand); output stays the exact count text.
    for args in [
        &["history", "clear", "--json"][..],
        &["history", "--json", "clear"][..],
    ] {
        let output = cli(home, args);
        assert!(output.status.success(), "{args:?}: {output:?}");
        assert_eq!(
            stdout(&output),
            "This removes 2 history entries.\nRun `warp-scribe-cli history clear --yes` to confirm.\n"
        );
        assert!(stderr(&output).is_empty());
    }

    // --limit and any other unsupported flag/extra argument are usage errors
    // (exit 2) for clear and must never clear or report a count.
    for args in [
        &["history", "clear", "--limit", "2"][..],
        &["history", "clear", "--limit=2"][..],
        &["history", "clear", "--limit"][..],
        &["history", "clear", "--limit", "2", "--yes"][..],
        &["history", "--limit", "2", "clear"][..],
        &["history", "--limit=2", "clear"][..],
        &["history", "clear", "--nope"][..],
        &["history", "clear", "--yes", "extra"][..],
    ] {
        let output = cli(home, args);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        assert!(output.stdout.is_empty(), "{args:?}: {}", stdout(&output));
        assert!(!stderr(&output).is_empty(), "{args:?}");
        let (history, warnings) =
            warp_scribe_core::history::History::open(&running.paths.history_file);
        assert!(warnings.is_empty());
        assert_eq!(history.len(), 2, "{args:?} must not clear history");
    }

    // With --yes: clears through the running app's shared history document.
    let output = cli(home, &["history", "clear", "--yes"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(stdout(&output).trim(), "history cleared");
    let (history, warnings) = warp_scribe_core::history::History::open(&running.paths.history_file);
    assert!(warnings.is_empty());
    assert_eq!(history.len(), 0);

    // Zero entries still reports 0 and exits 0; --yes clears a 0-entry doc.
    let output = cli(home, &["history", "clear"]);
    assert!(output.status.success(), "{output:?}");
    assert!(stdout(&output).starts_with("This removes 0 history entries."));
    let output = cli(home, &["history", "clear", "--yes"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(stdout(&output).trim(), "history cleared");

    // The same unsupported flags remain exit 2 even on an empty history.
    for args in [
        &["history", "clear", "--nope"][..],
        &["history", "clear", "--limit", "2"][..],
        &["history", "clear", "--yes", "extra"][..],
    ] {
        let output = cli(home, args);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        assert!(output.stdout.is_empty());
        assert!(!stderr(&output).is_empty());
    }
    let help = stdout(&cli(home, &["history", "--help"]));
    assert!(help.contains("history clear [--yes]"), "{help}");
    assert!(help.contains("App-required `history clear`"), "{help}");
    let help_flat = help.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        help_flat.contains("Only --yes is accepted after `clear`"),
        "clear flag contract missing from help: {help}"
    );
    let top = stdout(&cli(home, &["--help"]));
    assert!(top.contains("history clear [--yes]"), "{top}");

    // Missing app: exit 1 sentence, no auto-launch, no state created.
    let dir = tempfile::tempdir().unwrap();
    let output = cli(dir.path(), &["history", "clear"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(stderr(&output).trim(), "Warp Scribe is not running");
    assert!(output.stdout.is_empty());
    assert!(!dir.path().join(".warp").exists());
}

// ---------------------------------------------------------------------------
// paste-last (app-required, target-verified helper)
// ---------------------------------------------------------------------------

#[test]
fn paste_last_uses_newest_or_selected_entry_and_never_prints_transcript() {
    let now = now_ms();
    let running = Running::start_with_entries(vec![
        history_entry("old", "birinci metin", now - 2_000),
        history_entry("new", "ikinci metin", now - 1_000),
    ]);
    let home = running.home.as_path();

    running.state.set_paste(Ok(PasteHistoryResult {
        outcome: HistoryPasteOutcome::Committed { chars: 13 },
        message: "Pasted 13 characters.".to_string(),
    }));
    let output = cli(home, &["paste-last"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(stdout(&output).trim(), "Pasted 13 characters.");
    assert!(stderr(&output).is_empty());
    assert!(!stdout(&output).contains("ikinci metin"));
    assert!(
        running
            .state
            .calls()
            .iter()
            .any(|call| call == "paste:ikinci metin"),
        "newest entry text reaches the core helper: {:?}",
        running.state.calls()
    );

    // --id selects an older entry; --id=value is accepted too.
    running.state.set_paste(Ok(PasteHistoryResult {
        outcome: HistoryPasteOutcome::Committed { chars: 13 },
        message: "Pasted 13 characters.".to_string(),
    }));
    let output = cli(home, &["paste-last", "--id", "old"]);
    assert!(output.status.success(), "{output:?}");
    assert!(
        running
            .state
            .calls()
            .iter()
            .any(|call| call == "paste:birinci metin")
    );
    assert!(!stdout(&output).contains("birinci metin"));

    running.state.set_paste(Ok(PasteHistoryResult {
        outcome: HistoryPasteOutcome::Committed { chars: 13 },
        message: "Pasted 13 characters.".to_string(),
    }));
    let output = cli(home, &["paste-last", "--id=new"]);
    assert!(output.status.success(), "{output:?}");
    assert!(
        running
            .state
            .calls()
            .iter()
            .any(|call| call == "paste:ikinci metin")
    );

    // Clipboard fallback: safe message with reason, exit 0, no transcript.
    running.state.set_paste(Ok(PasteHistoryResult {
        outcome: HistoryPasteOutcome::Copied {
            reason: "focus changed".to_string(),
        },
        message: "Copied to clipboard instead: focus changed.".to_string(),
    }));
    let output = cli(home, &["paste-last", "--id", "new"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        stdout(&output).trim(),
        "Copied to clipboard instead: focus changed."
    );
    assert!(!stdout(&output).contains("ikinci metin"));

    // Failure from the core helper: exit 1, stderr once, no transcript.
    running
        .state
        .set_paste(Err(InjectError::Clipboard("wl-copy exited 1".to_string())));
    let output = cli(home, &["paste-last"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty());
    let err = stderr(&output);
    assert_eq!(
        err.lines().collect::<Vec<_>>(),
        vec!["warp-scribe-cli: clipboard failed: wl-copy exited 1"]
    );
    assert!(!err.contains("ikinci metin"));
}

#[test]
fn paste_last_reports_missing_entries_busy_usage_and_missing_app() {
    let now = now_ms();
    let running = Running::start_with_entries(vec![
        history_entry("old", "birinci metin", now - 2_000),
        history_entry("empty", "", now - 1_000),
    ]);
    let home = running.home.as_path();

    // Unknown id and empty-text entry fail before the paste helper runs.
    let calls_before = running.state.calls();
    let output = cli(home, &["paste-last", "--id", "nope"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(
        stderr(&output).trim(),
        "warp-scribe-cli: no history entry with id `nope`"
    );
    assert!(output.stdout.is_empty());
    let output = cli(home, &["paste-last", "--id", "empty"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(
        stderr(&output).trim(),
        "warp-scribe-cli: history entry `empty` has no text to paste"
    );
    assert_eq!(running.state.calls(), calls_before);

    // Busy take: refused before the helper; no transcript in the error.
    running.state.set_phase(Phase::Recording);
    let output = cli(home, &["paste-last", "--id", "old"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty());
    assert!(
        stderr(&output).contains("stop the current dictation before pasting a history entry"),
        "{:?}",
        stderr(&output)
    );
    assert_eq!(running.state.calls(), calls_before);
    running.state.set_phase(Phase::Idle);

    // Missing/empty id and unknown arguments are usage errors (exit 2).
    for args in [
        &["paste-last", "--id"][..],
        &["paste-last", "--id", "  "][..],
        &["paste-last", "--id="][..],
        &["paste-last", "--bogus"][..],
    ] {
        let output = cli(home, args);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        assert!(output.stdout.is_empty());
        assert!(!stderr(&output).is_empty());
    }
    let help = stdout(&cli(home, &["paste-last", "--help"]));
    assert!(help.contains("paste-last [--id <entry>]"), "{help}");
    assert!(help.contains("never prints the transcript"), "{help}");
    let top = stdout(&cli(home, &["--help"]));
    assert!(top.contains("paste-last [--id <entry>]"), "{top}");
    assert!(top.contains("There is no `daemon` command"), "{top}");
    assert!(top.contains("settings [--json]"), "{top}");
    assert!(top.contains("retry-last"), "{top}");

    // No history at all: clear exit-1 error.
    let empty = Running::start();
    let output = cli(empty.home.as_path(), &["paste-last"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(
        stderr(&output).trim(),
        "warp-scribe-cli: no transcript in the history yet"
    );
    assert!(output.stdout.is_empty());

    // Missing app: clear exit-1 sentence, no auto-launch or state creation.
    let dir = tempfile::tempdir().unwrap();
    let output = cli(dir.path(), &["paste-last"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(stderr(&output).trim(), "Warp Scribe is not running");
    assert!(output.stdout.is_empty());
    assert!(!dir.path().join(".warp").exists());
}
