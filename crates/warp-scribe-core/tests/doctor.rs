#![cfg(unix)]
// The integration probes below use the Linux fixture (XDG autostart files,
// executable bits, chmod modes and fcitx5/Hyprland checks). Windows doctor
// checks are covered by the Windows-only unit tests inside `src/doctor.rs`,
// which inject an HKCU status and never touch the real registry, microphone or
// input; the Linux output contract stays covered here on Unix.
//! T29: read-only doctor checks and key verification against fake PATH,
//! scratch HOME/XDG trees, a fake SystemProbe, fake addon client and fake
//! provider. No live API, microphone, fcitx5/D-Bus, compositor, app or owner
//! key is contacted. No check writes user state.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

use warp_scribe_core::addon_install::{self, AddonPaths, SystemProbe, UnitInfo};
use warp_scribe_core::autostart;
use warp_scribe_core::doctor::{
    self, AppStatus, DoctorDeps, Level, Options, VerifyKeyOutcome, WaylandStatus, ids,
};
use warp_scribe_core::fcitx::{AddonClient, AddonError, AddonFuture};
use warp_scribe_core::key::ApiKey;
use warp_scribe_core::media::{HeldPlayer, Hold, TICKET_VERSION, Ticket};
use warp_scribe_core::paths::{Env, Paths};
use warp_scribe_core::provider::{
    BatchError, BatchOptions, BatchTranscript, KeyCheck, LiveOptions, LiveSession, ProviderError,
    ProviderFuture, ScribeProvider, TranscriptionProvider, VerifiedKey,
};
use warp_scribe_core::snippet;
use warp_scribe_core::spool::{Spool, TakeOutcome};

const SECRET: &str = "test-key-do-not-print-7f3a";
const CANDIDATE: &str = "candidate-key-do-not-print-6b2c";

// ---------------------------------------------------------------------------
// Fixture
// ---------------------------------------------------------------------------

struct Fixture {
    _dir: tempfile::TempDir,
    home: PathBuf,
    bin: PathBuf,
    config_home: PathBuf,
    data_home: PathBuf,
    state_home: PathBuf,
    paths: Paths,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let bin = dir.path().join("bin");
        let config_home = home.join(".config");
        let data_home = home.join(".local/share");
        let state_home = home.join(".local/state");
        for path in [&home, &bin, &config_home, &data_home, &state_home] {
            fs::create_dir_all(path).unwrap();
        }
        let env = Env::new([
            ("HOME".to_string(), home.to_string_lossy().into_owned()),
            (
                "XDG_CONFIG_HOME".to_string(),
                config_home.to_string_lossy().into_owned(),
            ),
            (
                "XDG_DATA_HOME".to_string(),
                data_home.to_string_lossy().into_owned(),
            ),
            (
                "XDG_STATE_HOME".to_string(),
                state_home.to_string_lossy().into_owned(),
            ),
            ("PATH".to_string(), bin.to_string_lossy().into_owned()),
        ]);
        let paths = Paths::discover(&env).unwrap();
        fs::create_dir_all(&paths.config_dir).unwrap();
        let fixture = Self {
            _dir: dir,
            home,
            bin,
            config_home,
            data_home,
            state_home,
            paths,
        };
        for program in ["pw-record", "pw-play", "wl-copy", "wl-paste"] {
            fixture.script(program);
        }
        fixture.write_key(SECRET);
        fixture.write_settings(r#"{"schema_version":1}"#);
        fixture.write_history(r#"{"schema_version":1,"entries":[]}"#, 0o600);
        snippet::write(&fixture.paths, Path::new("/test/bin/warp-scribe-cli")).unwrap();
        autostart::reconcile(true, Path::new("/test/bin/warp-scribe"), &fixture.env()).unwrap();
        fixture.install_addon_payload();
        fixture
    }

    fn env(&self) -> Env {
        self.env_with(&[])
    }

    fn env_with_key(&self) -> Env {
        self.env_with(&[("ELEVENLABS_API_KEY", SECRET)])
    }

    fn env_with(&self, extra: &[(&str, &str)]) -> Env {
        let mut vars = vec![
            ("HOME".to_string(), self.home.to_string_lossy().into_owned()),
            (
                "XDG_CONFIG_HOME".to_string(),
                self.config_home.to_string_lossy().into_owned(),
            ),
            (
                "XDG_DATA_HOME".to_string(),
                self.data_home.to_string_lossy().into_owned(),
            ),
            (
                "XDG_STATE_HOME".to_string(),
                self.state_home.to_string_lossy().into_owned(),
            ),
            ("PATH".to_string(), self.bin.to_string_lossy().into_owned()),
        ];
        for (key, value) in extra {
            vars.push((key.to_string(), value.to_string()));
        }
        Env::new(vars)
    }

    fn script(&self, name: &str) {
        self.write(&self.bin.join(name), "#!/bin/sh\nexit 0\n", 0o755);
    }

    fn remove_script(&self, name: &str) {
        fs::remove_file(self.bin.join(name)).unwrap();
    }

    fn write(&self, path: &Path, contents: &str, mode: u32) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, contents).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    fn write_key(&self, value: &str) {
        self.write(&self.paths.key_file, &format!("{value}\n"), 0o600);
    }

    fn write_settings(&self, contents: &str) {
        self.write(&self.paths.settings_file, contents, 0o600);
    }

    fn write_history(&self, contents: &str, mode: u32) {
        self.write(&self.paths.history_file, contents, mode);
    }

    fn addon_paths(&self) -> AddonPaths {
        AddonPaths::discover(&self.env()).unwrap()
    }

    fn install_addon_payload(&self) {
        let addon = self.addon_paths();
        self.write(&addon.installed_library, "fixture addon library", 0o644);
        self.write(
            &addon.installed_conf,
            "[Addon]\nName=Warp Scribe commit\nLibrary=libwarp_scribe_commit\n",
            0o644,
        );
        let probe = self.probe(true);
        addon_install::install_addon(&self.env(), None, &probe).unwrap();
    }

    fn probe(&self, loaded: bool) -> FakeProbe {
        let addon = self.addon_paths();
        let mut maps =
            "7f000000-7f001000 r-xp 00000000 00:00 0 /usr/lib/fcitx5/libdbus.so\n".to_string();
        if loaded {
            maps.push_str(&format!(
                "7f100000-7f101000 r-xp 00000000 00:00 0 {}\n",
                addon.installed_library.display()
            ));
        }
        FakeProbe {
            pid: Some(4242),
            unit: Some("warp-scribe-test-fcitx5.service".to_string()),
            maps: Some(maps),
        }
    }

    fn autostart_path(&self) -> PathBuf {
        autostart::entry_path(&self.env()).unwrap()
    }
}

// ---------------------------------------------------------------------------
// Fakes
// ---------------------------------------------------------------------------

struct FakeProbe {
    pid: Option<u32>,
    unit: Option<String>,
    maps: Option<String>,
}

impl SystemProbe for FakeProbe {
    fn fcitx5_pid(&self) -> Option<u32> {
        self.pid
    }

    fn cgroup(&self, pid: u32) -> Option<String> {
        if self.pid != Some(pid) {
            return None;
        }
        self.unit.as_ref().map(|unit| {
            format!("0::/user.slice/user-1000.slice/user@1000.service/app.slice/{unit}")
        })
    }

    fn unit_info(&self, unit: &str) -> Option<UnitInfo> {
        (self.unit.as_deref() == Some(unit)).then(|| UnitInfo {
            id: unit.to_string(),
            main_pid: self.pid,
            fragment_path: None,
            drop_in_paths: Vec::new(),
            restart: None,
        })
    }

    fn process_env(&self, _pid: u32, _name: &str) -> Option<String> {
        None
    }

    fn process_maps(&self, pid: u32) -> Option<String> {
        (self.pid == Some(pid)).then(|| self.maps.clone()).flatten()
    }

    fn daemon_reload(&self) -> Result<(), String> {
        Ok(())
    }
}

#[derive(Clone)]
struct FakeAddonClient {
    token: Result<String, AddonError>,
    probe: Result<(), AddonError>,
}

impl FakeAddonClient {
    fn ok() -> Self {
        Self {
            token: Ok("fresh-focus-token".to_string()),
            probe: Ok(()),
        }
    }
}

impl AddonClient for FakeAddonClient {
    fn focus_token(&self) -> AddonFuture<'_, Result<String, AddonError>> {
        let result = self.token.clone();
        Box::pin(async move { result })
    }

    fn set_preedit_for<'a>(
        &'a self,
        _token: &'a str,
        _text: &'a str,
    ) -> AddonFuture<'a, Result<(), AddonError>> {
        Box::pin(async { Ok(()) })
    }

    fn commit_string_for<'a>(
        &'a self,
        _token: &'a str,
        _text: &'a str,
    ) -> AddonFuture<'a, Result<(), AddonError>> {
        Box::pin(async { Ok(()) })
    }

    fn probe(&self) -> AddonFuture<'_, Result<(), AddonError>> {
        let result = self.probe.clone();
        Box::pin(async move { result })
    }
}

#[derive(Clone)]
struct FakeProvider {
    result: Arc<Mutex<Result<VerifiedKey, ProviderError>>>,
    calls: Arc<Mutex<Vec<(String, String)>>>,
}

impl FakeProvider {
    fn valid() -> Self {
        Self::new(Ok(VerifiedKey {
            model: "scribe_v3_live".to_string(),
            session_id: None,
        }))
    }

    fn error(error: ProviderError) -> Self {
        Self::new(Err(error))
    }

    fn new(result: Result<VerifiedKey, ProviderError>) -> Self {
        Self {
            result: Arc::new(Mutex::new(result)),
            calls: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn calls(&self) -> Vec<(String, String)> {
        self.calls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

impl TranscriptionProvider for FakeProvider {
    fn connect_live<'a>(
        &'a self,
        _options: &'a LiveOptions,
        _key: Option<&'a ApiKey>,
        _previous_text: Option<String>,
    ) -> ProviderFuture<'a, Result<Box<dyn LiveSession>, ProviderError>> {
        let result: Result<Box<dyn LiveSession>, ProviderError> = Err(ProviderError::Connect(
            "fake provider does not connect".to_string(),
        ));
        Box::pin(async move { result })
    }

    fn transcribe_batch<'a>(
        &'a self,
        _file_name: &'a str,
        _wav: &'a [u8],
        _key: Option<&'a ApiKey>,
        _options: &'a BatchOptions,
    ) -> ProviderFuture<'a, Result<BatchTranscript, BatchError>> {
        let result: Result<BatchTranscript, BatchError> = Err(BatchError::Timeout);
        Box::pin(async move { result })
    }

    fn verify_key<'a>(
        &'a self,
        options: &'a LiveOptions,
        key: Option<&'a ApiKey>,
    ) -> ProviderFuture<'a, Result<VerifiedKey, ProviderError>> {
        let Some(key) = key else {
            return Box::pin(async { Err(ProviderError::Connect("no key".to_string())) });
        };
        self.calls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push((key.expose().to_string(), options.model.clone()));
        let result = self
            .result
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        Box::pin(async move { result })
    }
}

fn healthy_deps<'a>(
    probe: &'a FakeProbe,
    addon: &'a FakeAddonClient,
    provider: &'a FakeProvider,
) -> DoctorDeps<'a> {
    DoctorDeps {
        system: probe,
        addon: doctor::AddonProbe::Client(addon),
        provider,
        wayland: Some(WaylandStatus::Available {
            missing: Vec::new(),
        }),
        app: Some(AppStatus::Running {
            phase: "idle".to_string(),
            model: "scribe_v3_live".to_string(),
        }),
    }
}

fn snapshot(root: &Path) -> BTreeMap<PathBuf, (Vec<u8>, u32)> {
    fn walk(root: &Path, path: &Path, out: &mut BTreeMap<PathBuf, (Vec<u8>, u32)>) {
        let metadata = fs::symlink_metadata(path).unwrap();
        if metadata.is_dir() {
            for entry in fs::read_dir(path).unwrap() {
                walk(root, &entry.unwrap().path(), out);
            }
        } else if metadata.is_file() {
            out.insert(
                path.strip_prefix(root).unwrap().to_path_buf(),
                (
                    fs::read(path).unwrap(),
                    metadata.permissions().mode() & 0o777,
                ),
            );
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn check<'a>(report: &'a doctor::Report, id: &str) -> &'a doctor::Check {
    report
        .get(id)
        .unwrap_or_else(|| panic!("missing check {id}; have {:?}", report.checks))
}

// ---------------------------------------------------------------------------
// Healthy report, JSON shape and redaction
// ---------------------------------------------------------------------------

#[tokio::test]
async fn doctor_all_checks_pass_on_a_healthy_setup_and_never_write() {
    let fixture = Fixture::new();
    let before = snapshot(fixture.home.as_path());
    let probe = fixture.probe(true);
    let addon = FakeAddonClient::ok();
    let provider = FakeProvider::valid();
    let deps = healthy_deps(&probe, &addon, &provider);

    let report = doctor::check_with(&fixture.env(), &Options::default(), &deps).await;

    assert_eq!(report.exit_code(), 0, "{}", report.render(false));
    let (ok, warn, fail) = report.counts();
    assert_eq!(fail, 0, "{}", report.render(false));
    assert!(ok > 0);
    assert_eq!(warn, 0, "{}", report.render(false));
    let expected = [
        ids::CONFIG,
        ids::LANGUAGE,
        ids::KEY_PRESENT,
        ids::KEY_PERMISSIONS,
        ids::KEY_ONLINE,
        ids::BIN_PW_RECORD,
        ids::BIN_PW_PLAY,
        ids::BIN_WL_COPY,
        ids::BIN_WL_PASTE,
        ids::KEYBINDING,
        ids::WAYLAND_PROTOCOLS,
        ids::FCITX5_SERVICE,
        ids::ADDON_LOADER,
        ids::ADDON_LOADED,
        ids::ADDON_PROBE,
        ids::INJECT_FALLBACK,
        ids::APP,
        ids::MEDIA_TICKET,
        ids::RECOVERY,
        ids::AUTOSTART,
        ids::SPOOL,
        ids::HISTORY,
    ];
    for id in expected {
        let found = check(&report, id);
        assert!(!found.message.is_empty(), "{id}");
        assert!(!found.hint.is_empty(), "{id} hint must not be empty");
    }
    assert_eq!(report.get(ids::PATHS), None);
    let wl_paste = check(&report, ids::BIN_WL_PASTE);
    assert_eq!(wl_paste.level, Level::Ok);
    assert!(
        wl_paste.hint.contains("T06 Option A"),
        "present wl-paste is informational only: {}",
        wl_paste.hint
    );
    assert!(
        wl_paste.hint.contains("not used for paste or restore"),
        "{}",
        wl_paste.hint
    );

    // JSON is a pretty, valid array with exactly the four contract fields.
    let json = report.to_json();
    assert!(json.contains("\n  {"), "expected pretty JSON: {json}");
    let parsed: Vec<Value> = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed.len(), report.checks.len());
    for item in &parsed {
        let object = item.as_object().unwrap();
        assert_eq!(object.len(), 4, "{item}");
        assert!(object.contains_key("id"));
        assert!(object.contains_key("level"));
        assert!(object.contains_key("message"));
        assert!(object.contains_key("hint"));
        assert!(!object["message"].as_str().unwrap().is_empty());
        assert!(!object["hint"].as_str().unwrap().is_empty());
    }
    assert_eq!(report.render(true), json);
    let human = report.render(false);
    assert!(human.starts_with("warp-scribe doctor: 0 failure(s), 0 warning(s),"));
    assert!(!human.contains(SECRET));
    assert!(!json.contains(SECRET));

    // Every check was read-only: no file, mode or directory changed or created.
    assert_eq!(snapshot(fixture.home.as_path()), before);
    assert!(
        provider.calls().is_empty(),
        "offline doctor must not call online verification"
    );
}

#[tokio::test]
async fn doctor_never_prints_the_key_even_when_the_provider_echoes_it() {
    let fixture = Fixture::new();
    let probe = fixture.probe(true);
    let addon = FakeAddonClient::ok();
    let provider = FakeProvider::error(ProviderError::Handshake {
        status: 401,
        message: format!("invalid api key: {SECRET}"),
    });
    let deps = healthy_deps(&probe, &addon, &provider);
    let options = Options {
        json: false,
        online: true,
    };

    let report = doctor::check_with(&fixture.env(), &options, &deps).await;

    let online = check(&report, ids::KEY_ONLINE);
    assert_eq!(online.level, Level::Fail);
    assert!(online.message.contains("401"), "{}", online.message);
    assert!(online.message.contains("<redacted>"), "{}", online.message);
    assert!(!online.message.contains(SECRET));
    assert!(!online.hint.contains(SECRET));
    let json = report.render(true);
    let human = report.render(false);
    assert!(!json.contains(SECRET), "key leaked in JSON: {json}");
    assert!(
        !human.contains(SECRET),
        "key leaked in human output: {human}"
    );
    assert_eq!(report.exit_code(), 1);
}

// ---------------------------------------------------------------------------
// Config, key presence/permissions and online mapping
// ---------------------------------------------------------------------------

#[tokio::test]
async fn doctor_missing_key_fails_and_points_at_the_key_file() {
    let fixture = Fixture::new();
    fs::remove_file(&fixture.paths.key_file).unwrap();
    let probe = fixture.probe(true);
    let addon = FakeAddonClient::ok();
    let provider = FakeProvider::valid();
    let deps = healthy_deps(&probe, &addon, &provider);

    let report = doctor::check_with(&fixture.env(), &Options::default(), &deps).await;

    let present = check(&report, ids::KEY_PRESENT);
    assert_eq!(present.level, Level::Fail);
    assert!(present.message.contains("no ElevenLabs API key"));
    assert!(present.hint.contains("api-key"), "{}", present.hint);
    assert!(present.hint.contains("ELEVENLABS_API_KEY"));
    assert_eq!(report.exit_code(), 1);
    assert!(
        !fixture.paths.key_file.exists(),
        "doctor must not create a key file"
    );
}

#[tokio::test]
async fn doctor_readable_key_warns_with_a_chmod_hint_and_never_prints_it() {
    let fixture = Fixture::new();
    fixture.write(&fixture.paths.key_file, &format!("{SECRET}\n"), 0o644);
    let probe = fixture.probe(true);
    let addon = FakeAddonClient::ok();
    let provider = FakeProvider::valid();
    let deps = healthy_deps(&probe, &addon, &provider);

    let report = doctor::check_with(&fixture.env(), &Options::default(), &deps).await;

    let perms = check(&report, ids::KEY_PERMISSIONS);
    assert_eq!(perms.level, Level::Warn);
    assert!(perms.hint.contains("chmod 600"), "{}", perms.hint);
    assert_eq!(check(&report, ids::KEY_PRESENT).level, Level::Ok);
    assert_eq!(report.exit_code(), 0, "warnings must not fail the command");
    assert!(!report.render(true).contains(SECRET));
    assert!(!report.render(false).contains(SECRET));
}

#[tokio::test]
async fn doctor_accepts_an_environment_key_without_a_key_file() {
    let fixture = Fixture::new();
    fs::remove_file(&fixture.paths.key_file).unwrap();
    let env = fixture.env_with_key();
    let probe = fixture.probe(true);
    let addon = FakeAddonClient::ok();
    let provider = FakeProvider::valid();
    let deps = healthy_deps(&probe, &addon, &provider);

    let report = doctor::check_with(&env, &Options::default(), &deps).await;

    let present = check(&report, ids::KEY_PRESENT);
    assert_eq!(present.level, Level::Ok);
    assert!(
        present.message.contains("ELEVENLABS_API_KEY"),
        "{}",
        present.message
    );
    assert_eq!(check(&report, ids::KEY_PERMISSIONS).level, Level::Ok);
    assert!(
        !fixture.paths.key_file.exists(),
        "doctor must not write a key file"
    );
    assert!(!report.render(true).contains(SECRET));
}

#[tokio::test]
async fn doctor_invalid_config_fails_with_a_readable_error() {
    let fixture = Fixture::new();
    let bad = r#"{"schema_version":1,"model":"#;
    fixture.write(&fixture.paths.settings_file, bad, 0o600);
    let probe = fixture.probe(true);
    let addon = FakeAddonClient::ok();
    let provider = FakeProvider::valid();
    let deps = healthy_deps(&probe, &addon, &provider);

    let report = doctor::check_with(&fixture.env(), &Options::default(), &deps).await;

    let config = check(&report, ids::CONFIG);
    assert_eq!(config.level, Level::Fail);
    assert!(
        config.message.contains("config error"),
        "{}",
        config.message
    );
    assert!(config.hint.contains("settings.json"), "{}", config.hint);
    assert_eq!(report.exit_code(), 1);
    assert_eq!(
        fs::read_to_string(&fixture.paths.settings_file).unwrap(),
        bad
    );
    let parsed: Vec<Value> = serde_json::from_str(&report.to_json()).unwrap();
    assert_eq!(parsed.len(), report.checks.len());
}

#[tokio::test]
async fn doctor_readable_config_warns_with_a_chmod_hint_without_rewriting() {
    let fixture = Fixture::new();
    fixture.write(
        &fixture.paths.settings_file,
        r#"{"schema_version":1}"#,
        0o644,
    );
    let probe = fixture.probe(true);
    let addon = FakeAddonClient::ok();
    let provider = FakeProvider::valid();
    let deps = healthy_deps(&probe, &addon, &provider);

    let report = doctor::check_with(&fixture.env(), &Options::default(), &deps).await;

    let config = check(&report, ids::CONFIG);
    assert_eq!(config.level, Level::Warn);
    assert!(config.hint.contains("chmod 600"), "{}", config.hint);
    assert_eq!(report.exit_code(), 0);
    assert_eq!(
        fs::metadata(&fixture.paths.settings_file)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o644,
        "doctor must not rewrite settings permissions"
    );
}

#[tokio::test]
async fn doctor_surfaces_invalid_language_and_config_sanitization_warnings() {
    let fixture = Fixture::new();
    let probe = fixture.probe(true);
    let addon = FakeAddonClient::ok();
    let provider = FakeProvider::valid();
    let deps = healthy_deps(&probe, &addon, &provider);

    let report = doctor::check_with(&fixture.env(), &Options::default(), &deps).await;
    let language = check(&report, ids::LANGUAGE);
    assert_eq!(language.level, Level::Ok);
    assert!(
        language.message.contains("language: auto"),
        "{}",
        language.message
    );

    // The primary language is validated by a stable check, and a sanitized
    // secondary-language list is surfaced through the config warning.
    let invalid =
        r#"{"schema_version":1,"language":"turkish","secondary_languages":["toolong","tr"]}"#;
    fixture.write(&fixture.paths.settings_file, invalid, 0o600);
    let report = doctor::check_with(&fixture.env(), &Options::default(), &deps).await;
    let language = check(&report, ids::LANGUAGE);
    assert_eq!(language.level, Level::Warn);
    assert!(
        language.message.contains("invalid language setting"),
        "{}",
        language.message
    );
    assert!(language.message.contains("turkish"), "{}", language.message);
    assert!(language.hint.contains("auto"), "{}", language.hint);
    let config = check(&report, ids::CONFIG);
    assert_eq!(config.level, Level::Warn);
    assert!(
        config.message.contains("secondary language"),
        "{}",
        config.message
    );
    assert!(config.message.contains("toolong"), "{}", config.message);
    assert_eq!(
        report.exit_code(),
        0,
        "language/config warnings must not fail"
    );
    assert_eq!(
        fs::read_to_string(&fixture.paths.settings_file).unwrap(),
        invalid
    );
}

#[tokio::test]
async fn doctor_online_maps_auth_model_and_account_errors_to_sentences() {
    let fixture = Fixture::new();
    let probe = fixture.probe(true);
    let addon = FakeAddonClient::ok();
    let options = Options {
        json: false,
        online: true,
    };

    let cases: [(ProviderError, &str, &str); 4] = [
        (
            ProviderError::Server(warp_scribe_core::provider::ServerError::new("auth_error")),
            "API key",
            "dashboard",
        ),
        (
            ProviderError::Handshake {
                status: 404,
                message: "model not available".to_string(),
            },
            "404",
            "model",
        ),
        (
            ProviderError::Server(warp_scribe_core::provider::ServerError::new(
                "quota_exceeded",
            )),
            "quota",
            "billing",
        ),
        (
            ProviderError::Connect("network down".to_string()),
            "cannot reach ElevenLabs",
            "network",
        ),
    ];
    for (error, sentence, hint) in cases {
        let provider = FakeProvider::error(error);
        let deps = healthy_deps(&probe, &addon, &provider);
        let report = doctor::check_with(&fixture.env(), &options, &deps).await;
        let online = check(&report, ids::KEY_ONLINE);
        assert_eq!(online.level, Level::Fail, "{}", online.message);
        assert!(online.message.contains(sentence), "{}", online.message);
        assert!(online.hint.contains(hint), "{}", online.hint);
        assert_eq!(report.exit_code(), 1);
        assert!(!online.message.contains("0.4"));
        assert!(!online.message.contains(SECRET));
    }
}

#[tokio::test]
async fn doctor_online_uses_the_real_provider_verify_key_without_uploading_audio() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!(
        "ws://{}/v1/speech-to-text/realtime",
        listener.local_addr().unwrap()
    );
    let received = Arc::new(Mutex::new(Vec::<Value>::new()));
    let server_received = received.clone();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        socket
            .send(Message::text(
                r#"{"message_type":"session_started","session_id":"s-doctor"}"#,
            ))
            .await
            .unwrap();
        while let Ok(Some(Ok(message))) =
            tokio::time::timeout(Duration::from_millis(300), socket.next()).await
        {
            if let Ok(text) = message.to_text()
                && let Ok(value) = serde_json::from_str::<Value>(text)
            {
                server_received.lock().unwrap().push(value);
            }
        }
    });

    let fixture = Fixture::new();
    let probe = fixture.probe(true);
    let addon = FakeAddonClient::ok();
    let provider = ScribeProvider::new().with_realtime_url(base);
    let deps = DoctorDeps {
        system: &probe,
        addon: doctor::AddonProbe::Client(&addon),
        provider: &provider,
        wayland: Some(WaylandStatus::Available {
            missing: Vec::new(),
        }),
        app: Some(AppStatus::Running {
            phase: "idle".to_string(),
            model: "scribe_v3_live".to_string(),
        }),
    };
    let options = Options {
        json: false,
        online: true,
    };

    let report = doctor::check_with(&fixture.env(), &options, &deps).await;

    let online = check(&report, ids::KEY_ONLINE);
    assert_eq!(online.level, Level::Ok, "{}", online.message);
    assert!(
        online.message.contains("API key accepted"),
        "{}",
        online.message
    );
    assert!(
        online.message.contains("no audio was uploaded"),
        "{}",
        online.message
    );
    assert_eq!(report.exit_code(), 0);
    assert!(
        received
            .lock()
            .unwrap()
            .iter()
            .all(|message| message["message_type"] != "input_audio_chunk"),
        "doctor --online must never upload audio: {:?}",
        received.lock().unwrap()
    );
    server.abort();
}

#[tokio::test]
async fn doctor_online_accepts_a_valid_handshake_without_audio() {
    let fixture = Fixture::new();
    let probe = fixture.probe(true);
    let addon = FakeAddonClient::ok();
    let provider = FakeProvider::valid();
    let deps = healthy_deps(&probe, &addon, &provider);
    let options = Options {
        json: false,
        online: true,
    };

    let report = doctor::check_with(&fixture.env(), &options, &deps).await;

    let online = check(&report, ids::KEY_ONLINE);
    assert_eq!(online.level, Level::Ok);
    assert!(
        online.message.contains("API key accepted"),
        "{}",
        online.message
    );
    assert!(
        online.message.contains("model scribe_v3_live"),
        "{}",
        online.message
    );
    assert!(
        online.message.contains("no audio was uploaded"),
        "{}",
        online.message
    );
    assert_eq!(provider.calls().len(), 1);
    assert_eq!(provider.calls()[0].0, SECRET);
    assert_eq!(report.exit_code(), 0);
}

// ---------------------------------------------------------------------------
// Capture, clipboard, keybinding, protocols, T06 fallback
// ---------------------------------------------------------------------------

#[tokio::test]
async fn doctor_reports_missing_capture_and_clipboard_helpers_by_mode() {
    let fixture = Fixture::new();
    for program in ["pw-record", "pw-play", "wl-copy", "wl-paste"] {
        fixture.remove_script(program);
    }
    let probe = fixture.probe(true);
    let addon = FakeAddonClient::ok();
    let provider = FakeProvider::valid();
    let deps = healthy_deps(&probe, &addon, &provider);

    let report = doctor::check_with(&fixture.env(), &Options::default(), &deps).await;
    assert_eq!(check(&report, ids::BIN_PW_RECORD).level, Level::Fail);
    assert_eq!(check(&report, ids::BIN_PW_PLAY).level, Level::Warn);
    assert_eq!(check(&report, ids::BIN_WL_COPY).level, Level::Fail);
    let wl_paste = check(&report, ids::BIN_WL_PASTE);
    assert_eq!(wl_paste.level, Level::Warn);
    assert!(check(&report, ids::BIN_WL_COPY).message.contains("wl-copy"));
    assert!(
        wl_paste.hint.contains("disabled guarded-paste"),
        "{}",
        wl_paste.hint
    );
    assert!(
        wl_paste.hint.contains("T06 clipboard-only"),
        "{}",
        wl_paste.hint
    );
    assert!(
        wl_paste.hint.contains("never pastes or restores"),
        "{}",
        wl_paste.hint
    );
    assert!(
        !wl_paste
            .hint
            .contains("restore the previous clipboard text; copying"),
        "old restore-implying hint must be gone: {}",
        wl_paste.hint
    );
    assert_eq!(report.exit_code(), 1);

    // With inject = live, wl-copy is only the fallback copy and is a warning;
    // capture still fails hard.
    fixture.write_settings(r#"{"schema_version":1,"inject":"live"}"#);
    let report = doctor::check_with(&fixture.env(), &Options::default(), &deps).await;
    assert_eq!(check(&report, ids::BIN_WL_COPY).level, Level::Warn);
    assert_eq!(check(&report, ids::BIN_PW_RECORD).level, Level::Fail);
    assert_eq!(report.exit_code(), 1);

    // tones=false makes a missing pw-play informational (ok), not a warning.
    fixture.write_settings(r#"{"schema_version":1,"tones":false}"#);
    let report = doctor::check_with(&fixture.env(), &Options::default(), &deps).await;
    assert_eq!(check(&report, ids::BIN_PW_PLAY).level, Level::Ok);
}

#[tokio::test]
async fn doctor_wayland_missing_protocols_warns_and_reports_clipboard_only_fallback() {
    let fixture = Fixture::new();
    let probe = fixture.probe(true);
    let addon = FakeAddonClient::ok();
    let provider = FakeProvider::valid();
    let mut deps = healthy_deps(&probe, &addon, &provider);
    deps.wayland = Some(WaylandStatus::Available {
        missing: vec!["zwlr_foreign_toplevel_manager_v1"],
    });

    let report = doctor::check_with(&fixture.env(), &Options::default(), &deps).await;

    let wayland = check(&report, ids::WAYLAND_PROTOCOLS);
    assert_eq!(wayland.level, Level::Warn);
    assert!(wayland.message.contains("zwlr_foreign_toplevel_manager_v1"));
    assert!(wayland.message.contains("clipboard-only"));
    assert_eq!(check(&report, ids::INJECT_FALLBACK).level, Level::Ok);
    assert!(
        check(&report, ids::INJECT_FALLBACK)
            .message
            .contains("clipboard-only")
    );
    assert!(
        check(&report, ids::INJECT_FALLBACK)
            .message
            .contains("no synthetic paste")
    );
    assert_eq!(
        report.exit_code(),
        0,
        "T06 fallback is not a failure: {}",
        report.render(false)
    );

    deps.wayland = Some(WaylandStatus::Unavailable("no Wayland display".to_string()));
    let report = doctor::check_with(&fixture.env(), &Options::default(), &deps).await;
    assert_eq!(check(&report, ids::WAYLAND_PROTOCOLS).level, Level::Warn);
    assert!(
        check(&report, ids::WAYLAND_PROTOCOLS)
            .message
            .contains("no Wayland display")
    );
}

#[tokio::test]
async fn doctor_keybinding_check_is_read_only_and_uses_the_load_line() {
    let fixture = Fixture::new();
    let probe = fixture.probe(true);
    let addon = FakeAddonClient::ok();
    let provider = FakeProvider::valid();
    let deps = healthy_deps(&probe, &addon, &provider);

    let report = doctor::check_with(&fixture.env(), &Options::default(), &deps).await;
    let keybinding = check(&report, ids::KEYBINDING);
    assert_eq!(keybinding.level, Level::Ok);
    assert!(keybinding.hint.contains(snippet::HYPRLAND_LOAD_LINE));
    assert!(!keybinding.message.contains("hyprctl"));

    fs::remove_file(&fixture.paths.hyprland_snippet_file).unwrap();
    let report = doctor::check_with(&fixture.env(), &Options::default(), &deps).await;
    let keybinding = check(&report, ids::KEYBINDING);
    assert_eq!(keybinding.level, Level::Warn);
    assert!(keybinding.hint.contains(snippet::HYPRLAND_LOAD_LINE));
    assert!(
        !fixture.paths.hyprland_snippet_file.exists(),
        "doctor must not generate it"
    );

    fixture.write(&fixture.paths.hyprland_snippet_file, "incomplete", 0o600);
    let report = doctor::check_with(&fixture.env(), &Options::default(), &deps).await;
    assert_eq!(check(&report, ids::KEYBINDING).level, Level::Warn);
    assert!(
        check(&report, ids::KEYBINDING)
            .message
            .contains("incomplete")
    );
}

// ---------------------------------------------------------------------------
// fcitx5, addon states and focus-token probe
// ---------------------------------------------------------------------------

#[tokio::test]
async fn doctor_reports_addon_restart_needed_and_focus_token_states() {
    let fixture = Fixture::new();
    let probe = fixture.probe(false);
    let addon = FakeAddonClient::ok();
    let provider = FakeProvider::valid();
    let deps = healthy_deps(&probe, &addon, &provider);

    let report = doctor::check_with(&fixture.env(), &Options::default(), &deps).await;
    let loaded = check(&report, ids::ADDON_LOADED);
    assert_eq!(
        loaded.level,
        Level::Warn,
        "auto mode warns: {}",
        loaded.message
    );
    assert!(
        loaded.message.contains("has not loaded"),
        "{}",
        loaded.message
    );
    assert!(loaded.hint.contains("restart fcitx5"), "{}", loaded.hint);
    assert_eq!(check(&report, ids::ADDON_LOADER).level, Level::Ok);
    assert!(check(&report, ids::ADDON_PROBE).message.contains("skipped"));
    assert_eq!(report.exit_code(), 0);

    // Live mode turns the same unloaded addon into a hard failure.
    fixture.write_settings(r#"{"schema_version":1,"inject":"live"}"#);
    let report = doctor::check_with(&fixture.env(), &Options::default(), &deps).await;
    assert_eq!(check(&report, ids::ADDON_LOADED).level, Level::Fail);
    assert_eq!(report.exit_code(), 1);

    // A loaded addon with an empty token is a warning, not a missing addon.
    fixture.write_settings(r#"{"schema_version":1}"#);
    let probe = fixture.probe(true);
    let addon = FakeAddonClient {
        token: Ok(String::new()),
        probe: Ok(()),
    };
    let deps = healthy_deps(&probe, &addon, &provider);
    let report = doctor::check_with(&fixture.env(), &Options::default(), &deps).await;
    let probe_check = check(&report, ids::ADDON_PROBE);
    assert_eq!(probe_check.level, Level::Warn);
    assert!(probe_check.message.contains("empty/stale focus token"));
    assert_eq!(check(&report, ids::ADDON_LOADED).level, Level::Ok);

    // FocusLost from the token call is also a warning, not a hard failure.
    let addon = FakeAddonClient {
        token: Err(AddonError::FocusLost),
        probe: Ok(()),
    };
    let deps = healthy_deps(&probe, &addon, &provider);
    let report = doctor::check_with(&fixture.env(), &Options::default(), &deps).await;
    assert_eq!(check(&report, ids::ADDON_PROBE).level, Level::Warn);
    assert!(
        check(&report, ids::ADDON_PROBE)
            .message
            .contains("empty/stale focus token")
    );
}

#[tokio::test]
async fn doctor_reports_missing_fcitx5_and_missing_addon_installation() {
    let fixture = Fixture::new();
    let provider = FakeProvider::valid();
    let addon = FakeAddonClient::ok();

    // fcitx5 is not running at all; auto mode warns, live mode fails.
    let probe = FakeProbe {
        pid: None,
        unit: None,
        maps: None,
    };
    let deps = healthy_deps(&probe, &addon, &provider);
    let report = doctor::check_with(&fixture.env(), &Options::default(), &deps).await;
    assert_eq!(check(&report, ids::FCITX5_SERVICE).level, Level::Warn);
    assert!(
        check(&report, ids::FCITX5_SERVICE)
            .message
            .contains("fcitx5 is not running")
    );
    assert_eq!(check(&report, ids::ADDON_LOADER).level, Level::Warn);
    assert!(
        check(&report, ids::ADDON_LOADER)
            .message
            .contains("unavailable")
    );
    assert_eq!(check(&report, ids::ADDON_LOADED).level, Level::Warn);
    assert!(
        check(&report, ids::ADDON_LOADED)
            .message
            .contains("fcitx5 is not running")
    );
    assert_eq!(report.exit_code(), 0);

    fixture.write_settings(r#"{"schema_version":1,"inject":"live"}"#);
    let report = doctor::check_with(&fixture.env(), &Options::default(), &deps).await;
    assert_eq!(check(&report, ids::FCITX5_SERVICE).level, Level::Fail);
    assert_eq!(check(&report, ids::ADDON_LOADER).level, Level::Warn);
    assert_eq!(check(&report, ids::ADDON_LOADED).level, Level::Fail);
    assert_eq!(report.exit_code(), 1);

    // Addon files missing while fcitx5 is running: installed/library/conf
    // details are reported and the install hint is given.
    fixture.write_settings(r#"{"schema_version":1}"#);
    let addon_paths = fixture.addon_paths();
    fs::remove_file(&addon_paths.addon_conf).unwrap();
    let probe = fixture.probe(false);
    let deps = healthy_deps(&probe, &addon, &provider);
    let report = doctor::check_with(&fixture.env(), &Options::default(), &deps).await;
    let loaded = check(&report, ids::ADDON_LOADED);
    assert_eq!(loaded.level, Level::Warn);
    assert!(
        loaded.message.contains("not installed"),
        "{}",
        loaded.message
    );
    assert!(loaded.hint.contains("addon install"), "{}", loaded.hint);
    assert_eq!(
        check(&report, ids::ADDON_PROBE).message.contains("skipped"),
        true
    );
}

#[tokio::test]
async fn doctor_reports_addon_probe_dbus_failures() {
    let fixture = Fixture::new();
    let probe = fixture.probe(true);
    let provider = FakeProvider::valid();
    let addon = FakeAddonClient::ok();
    let mut deps = healthy_deps(&probe, &addon, &provider);
    let unavailable = AddonError::FcitxDown("fake session bus down".to_string());
    deps.addon = doctor::AddonProbe::Unavailable(unavailable);

    let report = doctor::check_with(&fixture.env(), &Options::default(), &deps).await;
    let probe_check = check(&report, ids::ADDON_PROBE);
    assert_eq!(probe_check.level, Level::Warn);
    assert!(
        probe_check
            .message
            .contains("not reachable on the session D-Bus")
    );
    assert_eq!(report.exit_code(), 0);

    fixture.write_settings(r#"{"schema_version":1,"inject":"live"}"#);
    let report = doctor::check_with(&fixture.env(), &Options::default(), &deps).await;
    assert_eq!(check(&report, ids::ADDON_PROBE).level, Level::Fail);
    assert_eq!(report.exit_code(), 1);
}

// ---------------------------------------------------------------------------
// App, media ticket, autostart, spool and history
// ---------------------------------------------------------------------------

#[tokio::test]
async fn doctor_missing_app_fails_without_launching_or_creating_state() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("empty-home");
    fs::create_dir_all(&home).unwrap();
    let env = Env::new([("HOME", home.to_string_lossy().into_owned())]);
    let probe = FakeProbe {
        pid: None,
        unit: None,
        maps: None,
    };
    let addon = FakeAddonClient::ok();
    let provider = FakeProvider::valid();
    let mut deps = healthy_deps(&probe, &addon, &provider);
    deps.app = None;
    deps.wayland = Some(WaylandStatus::Unavailable("test".to_string()));

    let report = doctor::check_with(&env, &Options::default(), &deps).await;

    let app = check(&report, ids::APP);
    assert_eq!(app.level, Level::Fail);
    assert!(app.message.contains("not running"), "{}", app.message);
    assert!(app.hint.contains("never launches it"));
    assert!(
        !home.join(".warp").exists(),
        "doctor must not launch the app or create app state"
    );
    assert_eq!(report.exit_code(), 1);
}

#[tokio::test]
async fn doctor_reports_an_app_door_error_without_launching() {
    let fixture = Fixture::new();
    let probe = fixture.probe(true);
    let addon = FakeAddonClient::ok();
    let provider = FakeProvider::valid();
    let mut deps = healthy_deps(&probe, &addon, &provider);
    deps.app = Some(AppStatus::Error(
        "stale endpoint: connection refused".to_string(),
    ));

    let report = doctor::check_with(&fixture.env(), &Options::default(), &deps).await;

    let app = check(&report, ids::APP);
    assert_eq!(app.level, Level::Fail);
    assert!(app.message.contains("stale endpoint: connection refused"));
    assert!(app.hint.contains("restart Warp Scribe"));
    assert_eq!(report.exit_code(), 1);
}

#[tokio::test]
async fn doctor_reports_media_ticket_states_read_only() {
    let fixture = Fixture::new();
    let probe = fixture.probe(true);
    let addon = FakeAddonClient::ok();
    let provider = FakeProvider::valid();
    let deps = healthy_deps(&probe, &addon, &provider);

    let report = doctor::check_with(&fixture.env(), &Options::default(), &deps).await;
    assert_eq!(check(&report, ids::MEDIA_TICKET).level, Level::Ok);
    assert!(
        check(&report, ids::MEDIA_TICKET)
            .message
            .contains("no players held")
    );

    let ticket = Ticket {
        version: TICKET_VERSION,
        id: "ticket-1".to_string(),
        players: vec![HeldPlayer {
            bus: "org.mpris.MediaPlayer2.spotify".to_string(),
            identity: "Spotify".to_string(),
            title: Some("Secret Song Title".to_string()),
            hold: Hold::Paused,
        }],
    };
    fixture.write(
        &fixture.paths.media_pause_file,
        &serde_json::to_string(&ticket).unwrap(),
        0o600,
    );
    let report = doctor::check_with(&fixture.env(), &Options::default(), &deps).await;
    let ticket_check = check(&report, ids::MEDIA_TICKET);
    assert_eq!(ticket_check.level, Level::Ok);
    assert!(ticket_check.message.contains("Spotify (paused)"));
    assert!(!ticket_check.message.contains("Secret Song Title"));
    assert!(
        !ticket_check
            .message
            .contains("org.mpris.MediaPlayer2.spotify")
    );

    // Without the app, a held ticket is a warning (the next start recovers it).
    let mut deps = deps;
    deps.app = Some(AppStatus::NotRunning);
    let report = doctor::check_with(&fixture.env(), &Options::default(), &deps).await;
    let ticket_check = check(&report, ids::MEDIA_TICKET);
    assert_eq!(ticket_check.level, Level::Warn);
    assert!(
        ticket_check
            .message
            .contains("while the app is not running")
    );

    // A corrupt or future-version ticket is a warning and is left byte-identical.
    let corrupt = "{not json";
    fixture.write(&fixture.paths.media_pause_file, corrupt, 0o600);
    let report = doctor::check_with(&fixture.env(), &Options::default(), &deps).await;
    assert_eq!(check(&report, ids::MEDIA_TICKET).level, Level::Warn);
    assert_eq!(
        fs::read_to_string(&fixture.paths.media_pause_file).unwrap(),
        corrupt
    );

    fixture.write(
        &fixture.paths.media_pause_file,
        r#"{"version":2,"id":"future","players":[]}"#,
        0o600,
    );
    let report = doctor::check_with(&fixture.env(), &Options::default(), &deps).await;
    assert_eq!(check(&report, ids::MEDIA_TICKET).level, Level::Warn);
    assert!(
        check(&report, ids::MEDIA_TICKET)
            .message
            .contains("version 2")
    );
}

#[tokio::test]
async fn doctor_reports_a_failed_take_ready_for_retry_without_deleting_it() {
    let fixture = Fixture::new();
    let probe = fixture.probe(true);
    let addon = FakeAddonClient::ok();
    let provider = FakeProvider::valid();
    let deps = healthy_deps(&probe, &addon, &provider);

    let mut spool = Spool::create(&fixture.paths.recordings_dir).unwrap();
    spool.write(&[0, 1, 2, 3, 4, 5]).unwrap();
    let wav = spool.settle(TakeOutcome::Failure).unwrap().unwrap();

    let report = doctor::check_with(&fixture.env(), &Options::default(), &deps).await;
    let spool_check = check(&report, ids::SPOOL);
    assert_eq!(spool_check.level, Level::Ok);
    assert!(
        spool_check.message.contains("1 take(s)"),
        "{}",
        spool_check.message
    );
    assert!(spool_check.message.contains("waiting for retry"));
    let recovery = check(&report, ids::RECOVERY);
    assert_eq!(recovery.level, Level::Ok);
    assert!(
        recovery.message.contains("ready for retry"),
        "{}",
        recovery.message
    );
    assert!(
        recovery.message.contains(&wav.display().to_string()),
        "{}",
        recovery.message
    );
    assert!(recovery.hint.contains("retry-last"));
    assert!(wav.exists(), "doctor must not delete the failed take");
    assert_eq!(report.exit_code(), 0);
}

#[tokio::test]
async fn doctor_reports_autostart_states_read_only() {
    let fixture = Fixture::new();
    let probe = fixture.probe(true);
    let addon = FakeAddonClient::ok();
    let provider = FakeProvider::valid();
    let deps = healthy_deps(&probe, &addon, &provider);

    let report = doctor::check_with(&fixture.env(), &Options::default(), &deps).await;
    assert_eq!(check(&report, ids::AUTOSTART).level, Level::Ok);
    assert!(
        check(&report, ids::AUTOSTART)
            .message
            .contains("--background")
    );

    let entry = fixture.autostart_path();
    fs::remove_file(&entry).unwrap();
    let report = doctor::check_with(&fixture.env(), &Options::default(), &deps).await;
    let autostart = check(&report, ids::AUTOSTART);
    assert_eq!(autostart.level, Level::Warn);
    assert!(autostart.message.contains("missing"));
    assert!(!entry.exists(), "doctor must not write the autostart entry");

    autostart::reconcile(true, Path::new("/test/bin/warp-scribe"), &fixture.env()).unwrap();
    fixture.write_settings(r#"{"schema_version":1,"start_at_login":false}"#);
    let report = doctor::check_with(&fixture.env(), &Options::default(), &deps).await;
    let autostart = check(&report, ids::AUTOSTART);
    assert_eq!(autostart.level, Level::Warn);
    assert!(autostart.message.contains("start_at_login is off"));
    assert!(entry.exists(), "doctor must not remove the entry");

    fs::remove_file(&entry).unwrap();
    let report = doctor::check_with(&fixture.env(), &Options::default(), &deps).await;
    assert_eq!(check(&report, ids::AUTOSTART).level, Level::Ok);
    assert!(check(&report, ids::AUTOSTART).message.contains("disabled"));
}

#[tokio::test]
async fn doctor_reports_spool_and_history_issues_without_repairing_them() {
    let fixture = Fixture::new();
    let probe = fixture.probe(true);
    let addon = FakeAddonClient::ok();
    let provider = FakeProvider::valid();
    let deps = healthy_deps(&probe, &addon, &provider);

    let report = doctor::check_with(&fixture.env(), &Options::default(), &deps).await;
    assert_eq!(check(&report, ids::SPOOL).level, Level::Ok);
    assert!(check(&report, ids::SPOOL).message.contains("empty"));
    assert_eq!(check(&report, ids::RECOVERY).level, Level::Ok);
    assert_eq!(check(&report, ids::HISTORY).level, Level::Ok);

    // Corrupt history: warn with position only, never transcript text, never
    // create a .bak or rewrite the file.
    let corrupt = r#"{"schema_version":1,"entries":[{"text":"TOP-SECRET-TRANSCRIPT""#;
    fixture.write_history(corrupt, 0o600);
    let report = doctor::check_with(&fixture.env(), &Options::default(), &deps).await;
    let history = check(&report, ids::HISTORY);
    assert_eq!(history.level, Level::Warn);
    assert!(!history.message.contains("TOP-SECRET-TRANSCRIPT"));
    assert_eq!(
        fs::read_to_string(&fixture.paths.history_file).unwrap(),
        corrupt
    );
    assert!(
        !fixture
            .paths
            .history_file
            .with_extension("json.bak")
            .exists()
    );
    assert_eq!(report.exit_code(), 0);

    // Readable history mode warns with chmod; a private valid file is ok.
    fixture.write_history(r#"{"schema_version":1,"entries":[]}"#, 0o644);
    let report = doctor::check_with(&fixture.env(), &Options::default(), &deps).await;
    let history = check(&report, ids::HISTORY);
    assert_eq!(history.level, Level::Warn);
    assert!(history.hint.contains("chmod 600"), "{}", history.hint);
    fixture.write_history(r#"{"schema_version":1,"entries":[]}"#, 0o600);
    let report = doctor::check_with(&fixture.env(), &Options::default(), &deps).await;
    assert_eq!(check(&report, ids::HISTORY).level, Level::Ok);

    // An unreadable spool path (a file where the directory should be) is a
    // warning for both spool and recovery, and the file stays untouched.
    let recordings = &fixture.paths.recordings_dir;
    fs::write(recordings, b"not a directory").unwrap();
    let report = doctor::check_with(&fixture.env(), &Options::default(), &deps).await;
    assert_eq!(check(&report, ids::SPOOL).level, Level::Warn);
    assert!(
        check(&report, ids::SPOOL)
            .message
            .contains("cannot read the spool")
    );
    assert_eq!(check(&report, ids::RECOVERY).level, Level::Warn);
    assert_eq!(fs::read(recordings).unwrap(), b"not a directory");
}

// ---------------------------------------------------------------------------
// verify-key and the shared T30/T32 candidate-key helper
// ---------------------------------------------------------------------------

#[tokio::test]
async fn verify_key_reports_valid_refused_no_key_and_config_error() {
    let fixture = Fixture::new();
    let env = fixture.env();

    // Valid current file key: valid/exit 0, no writes, no key leak.
    let before = snapshot(fixture.home.as_path());
    let provider = FakeProvider::valid();
    let report = doctor::verify_key_with(&env, &provider).await;
    assert_eq!(
        report.outcome,
        VerifyKeyOutcome::Valid {
            model: "scribe_v3_live".to_string()
        }
    );
    assert_eq!(report.outcome.line(), "valid");
    assert_eq!(report.exit_code(), 0);
    assert!(report.warnings.is_empty());
    assert_eq!(
        provider.calls(),
        vec![(SECRET.to_string(), "scribe_v3_live".to_string())]
    );
    assert_eq!(snapshot(fixture.home.as_path()), before);

    // A refused key prints the mapped reason, scrubbed of the echoed key,
    // and exits 1.
    let provider = FakeProvider::error(ProviderError::Handshake {
        status: 401,
        message: format!("invalid api key: {SECRET}"),
    });
    let report = doctor::verify_key_with(&env, &provider).await;
    let VerifyKeyOutcome::Refused { reason } = &report.outcome else {
        panic!("expected refusal: {report:?}");
    };
    assert!(reason.contains("401"), "{reason}");
    assert!(reason.contains("<redacted>"), "{reason}");
    assert!(!reason.contains(SECRET));
    assert_eq!(report.outcome.line(), *reason);
    assert_eq!(report.exit_code(), 1);

    // A missing key is NoKey with exit 1 and no provider call.
    fs::remove_file(&fixture.paths.key_file).unwrap();
    let provider = FakeProvider::valid();
    let report = doctor::verify_key_with(&env, &provider).await;
    assert_eq!(report.outcome, VerifyKeyOutcome::NoKey);
    assert_eq!(report.exit_code(), 1);
    assert!(provider.calls().is_empty());

    // A broken settings file is an error before any key/network use.
    fixture.write_settings(r#"{"schema_version":1,"model":"#);
    let report = doctor::verify_key_with(&env, &provider).await;
    assert!(matches!(report.outcome, VerifyKeyOutcome::Error(_)));
    assert!(report.outcome.line().contains("invalid settings"));
    assert_eq!(report.exit_code(), 1);
    assert!(provider.calls().is_empty());
}

#[tokio::test]
async fn verify_key_warns_about_a_readable_key_file_without_printing_the_key() {
    let fixture = Fixture::new();
    fixture.write(&fixture.paths.key_file, &format!("{SECRET}\n"), 0o644);
    let provider = FakeProvider::valid();

    let report = doctor::verify_key_with(&fixture.env(), &provider).await;

    assert!(report.outcome.is_valid());
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("0600")),
        "{:?}",
        report.warnings
    );
    assert!(
        report
            .warnings
            .iter()
            .all(|warning| !warning.contains(SECRET))
    );
    assert_eq!(report.outcome.exit_code(), 0);
}

#[tokio::test]
async fn verify_key_candidate_verifies_in_memory_without_writing_or_leaking() {
    let fixture = Fixture::new();
    let env = fixture.env();
    let before = snapshot(fixture.home.as_path());
    let provider = FakeProvider::valid();

    let check =
        doctor::verify_key_candidate(&fixture.paths, &env, Some(CANDIDATE), &provider).await;

    assert_eq!(
        check,
        KeyCheck::Valid {
            model: "scribe_v3_live".to_string()
        }
    );
    assert_eq!(check.line(), "valid");
    assert_eq!(
        provider.calls(),
        vec![(CANDIDATE.to_string(), "scribe_v3_live".to_string())]
    );
    assert_eq!(
        snapshot(fixture.home.as_path()),
        before,
        "candidate verification must not write or replace the stored key"
    );
    assert_eq!(
        fs::read_to_string(&fixture.paths.key_file).unwrap().trim(),
        SECRET,
        "the stored key is untouched"
    );

    // A provider echoing the candidate in a refusal is scrubbed.
    let provider = FakeProvider::error(ProviderError::Handshake {
        status: 401,
        message: format!("invalid api key: {CANDIDATE}"),
    });
    let check =
        doctor::verify_key_candidate(&fixture.paths, &env, Some(CANDIDATE), &provider).await;
    let KeyCheck::Refused { reason } = &check else {
        panic!("expected refusal: {check:?}");
    };
    assert!(reason.contains("401"), "{reason}");
    assert!(reason.contains("<redacted>"), "{reason}");
    assert!(!reason.contains(CANDIDATE));
    let debug = format!("{check:?} {check}");
    assert!(!debug.contains(CANDIDATE));

    // An empty candidate is refused without a network/provider call.
    let provider = FakeProvider::valid();
    let check = doctor::verify_key_candidate(&fixture.paths, &env, Some("   "), &provider).await;
    assert_eq!(
        check,
        KeyCheck::Refused {
            reason: "an API key cannot be empty".to_string()
        }
    );
    assert!(provider.calls().is_empty());

    // candidate=None verifies the stored/env key; an env key wins over the file.
    let env_key = fixture.env_with_key();
    let provider = FakeProvider::valid();
    let check = doctor::verify_key_candidate(&fixture.paths, &env_key, None, &provider).await;
    assert!(check.is_valid());
    assert_eq!(provider.calls()[0].0, SECRET);

    // No stored/env key at all is a refused reason, not a panic.
    fs::remove_file(&fixture.paths.key_file).unwrap();
    let provider = FakeProvider::valid();
    let check = doctor::verify_key_candidate(&fixture.paths, &env, None, &provider).await;
    assert!(!check.is_valid());
    assert!(check.line().contains("no ElevenLabs API key"));
    assert!(provider.calls().is_empty());
}

// ---------------------------------------------------------------------------
// Local Whisper engine checks (engine = whisper)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn local_engine_doctor_reports_missing_key_as_information_and_the_model_as_required() {
    let fixture = Fixture::new();
    // A local-only user has no ElevenLabs key file.
    let _ = fs::remove_file(&fixture.paths.key_file);
    fixture.write_settings(r#"{"schema_version":1,"engine":"whisper"}"#);
    let probe = fixture.probe(true);
    let addon = FakeAddonClient::ok();
    let provider = FakeProvider::valid();
    let deps = healthy_deps(&probe, &addon, &provider);

    let report = doctor::check_with(&fixture.env(), &Options::default(), &deps).await;

    let key = check(&report, ids::KEY_PRESENT);
    assert_eq!(key.level, Level::Ok, "missing key is information for local");
    assert!(key.message.contains("does not need one"), "{}", key.message);

    let model = check(&report, ids::LOCAL_MODEL);
    assert_eq!(model.level, Level::Fail, "the model is required for local");
    assert!(model.message.contains("not found"), "{}", model.message);
    assert!(
        model.hint.contains("ggml-medium-q8_0.bin"),
        "{}",
        model.hint
    );
    assert!(
        model.hint.contains("doctor never downloads"),
        "{}",
        model.hint
    );

    let runtime = check(&report, ids::LOCAL_RUNTIME);
    assert_eq!(runtime.level, Level::Ok);
    assert!(runtime.message.contains("CPU-only"), "{}", runtime.message);
    assert!(runtime.message.contains("thread"), "{}", runtime.message);

    // Missing key must not trigger an online key provider call.
    assert!(provider.calls().is_empty());
    // The model check is the only failure added by the local engine.
    assert_eq!(report.exit_code(), 1);
}

#[tokio::test]
async fn local_engine_doctor_reports_a_download_in_progress_and_a_bad_model_file() {
    let fixture = Fixture::new();
    let _ = fs::remove_file(&fixture.paths.key_file);
    fixture.write_settings(r#"{"schema_version":1,"engine":"whisper"}"#);
    fs::create_dir_all(&fixture.paths.models_dir).unwrap();
    let part = fixture.paths.models_dir.join("ggml-medium-q8_0.bin.part");
    fs::write(&part, b"partial").unwrap();
    let probe = fixture.probe(true);
    let addon = FakeAddonClient::ok();
    let provider = FakeProvider::valid();
    let deps = healthy_deps(&probe, &addon, &provider);

    let report = doctor::check_with(&fixture.env(), &Options::default(), &deps).await;
    let model = check(&report, ids::LOCAL_MODEL);
    assert_eq!(
        model.level,
        Level::Warn,
        "in-progress download is a warning"
    );
    assert!(model.message.contains("in progress"), "{}", model.message);

    fs::remove_file(&part).unwrap();
    fs::write(
        fixture.paths.models_dir.join("ggml-medium-q8_0.bin"),
        b"wrong",
    )
    .unwrap();
    let report = doctor::check_with(&fixture.env(), &Options::default(), &deps).await;
    let model = check(&report, ids::LOCAL_MODEL);
    assert_eq!(model.level, Level::Fail, "a wrong-size file is a failure");
    assert!(
        model.message.contains("not the pinned model"),
        "{}",
        model.message
    );
    assert_eq!(report.exit_code(), 1);
}

#[tokio::test]
async fn default_engine_doctor_keeps_the_cloud_checks_and_adds_no_local_rows() {
    let fixture = Fixture::new();
    let probe = fixture.probe(true);
    let addon = FakeAddonClient::ok();
    let provider = FakeProvider::valid();
    let deps = healthy_deps(&probe, &addon, &provider);
    let report = doctor::check_with(&fixture.env(), &Options::default(), &deps).await;
    assert!(report.get(ids::LOCAL_MODEL).is_none());
    assert!(report.get(ids::LOCAL_RUNTIME).is_none());
    assert_eq!(check(&report, ids::KEY_PRESENT).level, Level::Ok);
}
