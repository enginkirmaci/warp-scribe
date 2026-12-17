#![cfg(target_os = "linux")]

//! T15: payload lookup, user-local addon install/loader setup, status and
//! reversal under a scratch HOME/XDG with a fake unit/process environment.
//! No real fcitx5, systemd, root directory or old `/scribe` addon is touched.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use warp_scribe_core::addon_install::{
    self, ADDON_DIR_ENV, AddonInstallError, AddonPaths, DROP_IN_FILE_NAME, DROP_IN_MARKER,
    FileActionKind, LoaderRoute, PAYLOAD_CONF, PAYLOAD_LIBRARY, PayloadSource, SystemProbe,
    UnitInfo, discover_route, locate_payload,
};
use warp_scribe_core::paths::Env;

const LIB_BYTES: &[u8] = b"fixture library bytes";
const CONF_BYTES: &[u8] = b"[Addon]\nName=Warp Scribe commit\nLibrary=libwarp_scribe_commit\n";

struct Scratch {
    dir: tempfile::TempDir,
    home: PathBuf,
    data_home: PathBuf,
    config_home: PathBuf,
    env: Env,
}

impl Scratch {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let data_home = dir.path().join("data");
        let config_home = dir.path().join("config");
        let env = Env::new([
            ("HOME", home.to_string_lossy().into_owned()),
            ("XDG_DATA_HOME", data_home.to_string_lossy().into_owned()),
            (
                "XDG_CONFIG_HOME",
                config_home.to_string_lossy().into_owned(),
            ),
        ]);
        Self {
            dir,
            home,
            data_home,
            config_home,
            env,
        }
    }

    fn with_env(&self, extra: &[(&str, &str)]) -> Env {
        let mut pairs: Vec<(String, String)> = vec![
            ("HOME".to_string(), self.home.to_string_lossy().into_owned()),
            (
                "XDG_DATA_HOME".to_string(),
                self.data_home.to_string_lossy().into_owned(),
            ),
            (
                "XDG_CONFIG_HOME".to_string(),
                self.config_home.to_string_lossy().into_owned(),
            ),
        ];
        for (key, value) in extra {
            pairs.push(((*key).to_string(), (*value).to_string()));
        }
        Env::new(pairs)
    }

    fn paths(&self) -> AddonPaths {
        AddonPaths::discover(&self.env).unwrap()
    }

    fn data_payload_dir(&self) -> PathBuf {
        self.data_home.join("warp-scribe/fcitx5")
    }

    fn extracted_dir(&self) -> (PathBuf, PathBuf) {
        let bundle = self.dir.path().join("bundle");
        let bin = bundle.join("bin");
        let payload = bundle.join("share/warp-scribe/fcitx5");
        fs::create_dir_all(&bin).unwrap();
        write_payload(&payload, LIB_BYTES, CONF_BYTES);
        (bin, payload)
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }
}

fn write_payload(dir: &Path, library: &[u8], conf: &[u8]) {
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join(PAYLOAD_LIBRARY), library).unwrap();
    fs::write(dir.join(PAYLOAD_CONF), conf).unwrap();
}

#[derive(Clone)]
struct FakeProbe {
    pid: Arc<Mutex<Option<u32>>>,
    cgroup: Arc<Mutex<Option<String>>>,
    unit: Arc<Mutex<Option<UnitInfo>>>,
    env: Arc<Mutex<Option<String>>>,
    maps: Arc<Mutex<Option<String>>>,
    reload_result: Arc<Mutex<Result<(), String>>>,
    reload_calls: Arc<AtomicUsize>,
}

impl FakeProbe {
    fn running() -> Self {
        Self {
            pid: Arc::new(Mutex::new(Some(4242))),
            cgroup: Arc::new(Mutex::new(Some(
                "0::/user.slice/user-1000.slice/user@1000.service/app.slice/omarchy-fcitx5.service\n"
                    .to_string(),
            ))),
            unit: Arc::new(Mutex::new(Some(UnitInfo {
                id: "omarchy-fcitx5.service".to_string(),
                main_pid: Some(4242),
                fragment_path: Some(
                    "/usr/lib/systemd/user/omarchy-fcitx5.service".to_string(),
                ),
                drop_in_paths: Vec::new(),
                restart: Some("always".to_string()),
            }))),
            env: Arc::new(Mutex::new(None)),
            maps: Arc::new(Mutex::new(Some(
                "7f0000-7f1000 r-xp 00000000 08:01 1 /usr/lib/fcitx5/libdbus.so\n\
                 7f1000-7f2000 r-xp 00000000 08:01 2 /usr/lib/fcitx5/libimselector.so\n"
                    .to_string(),
            ))),
            reload_result: Arc::new(Mutex::new(Ok(()))),
            reload_calls: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn set_pid(&self, pid: Option<u32>) {
        *self.pid.lock().unwrap() = pid;
    }

    fn set_cgroup(&self, cgroup: Option<&str>) {
        *self.cgroup.lock().unwrap() = cgroup.map(str::to_string);
    }

    fn set_unit(&self, unit: Option<UnitInfo>) {
        *self.unit.lock().unwrap() = unit;
    }

    fn set_env(&self, value: Option<&str>) {
        *self.env.lock().unwrap() = value.map(str::to_string);
    }

    fn set_maps(&self, value: Option<&str>) {
        *self.maps.lock().unwrap() = value.map(str::to_string);
    }

    fn set_reload_error(&self, error: &str) {
        *self.reload_result.lock().unwrap() = Err(error.to_string());
    }

    fn reload_calls(&self) -> usize {
        self.reload_calls.load(Ordering::SeqCst)
    }
}

impl SystemProbe for FakeProbe {
    fn fcitx5_pid(&self) -> Option<u32> {
        *self.pid.lock().unwrap()
    }

    fn cgroup(&self, _pid: u32) -> Option<String> {
        self.cgroup.lock().unwrap().clone()
    }

    fn unit_info(&self, _unit: &str) -> Option<UnitInfo> {
        self.unit.lock().unwrap().clone()
    }

    fn process_env(&self, _pid: u32, name: &str) -> Option<String> {
        if name == "FCITX_ADDON_DIRS" {
            self.env.lock().unwrap().clone()
        } else {
            None
        }
    }

    fn process_maps(&self, _pid: u32) -> Option<String> {
        self.maps.lock().unwrap().clone()
    }

    fn daemon_reload(&self) -> Result<(), String> {
        self.reload_calls.fetch_add(1, Ordering::SeqCst);
        self.reload_result.lock().unwrap().clone()
    }
}

// ---------------------------------------------------------------------------
// Payload lookup order and diagnostics
// ---------------------------------------------------------------------------

#[test]
fn payload_lookup_uses_env_then_data_home_then_extracted() {
    let scratch = Scratch::new();
    let (bin, extracted) = scratch.extracted_dir();
    let data = scratch.data_payload_dir();
    write_payload(&data, b"data-lib", b"data-conf");
    let override_dir = scratch.root().join("override");
    write_payload(&override_dir, b"env-lib", b"env-conf");

    let env_override = scratch.with_env(&[(ADDON_DIR_ENV, &override_dir.to_string_lossy())]);
    let payload = locate_payload(&env_override, Some(&bin)).unwrap();
    assert_eq!(payload.source, PayloadSource::Env);
    assert_eq!(payload.dir, override_dir);
    assert_eq!(fs::read(&payload.library).unwrap(), b"env-lib");
    assert_eq!(fs::read(&payload.conf).unwrap(), b"env-conf");

    let payload = locate_payload(&scratch.env, Some(&bin)).unwrap();
    assert_eq!(payload.source, PayloadSource::DataHome);
    assert_eq!(payload.dir, data);
    assert_eq!(fs::read(&payload.library).unwrap(), b"data-lib");

    fs::remove_dir_all(&data).unwrap();
    let payload = locate_payload(&scratch.env, Some(&bin)).unwrap();
    assert_eq!(payload.source, PayloadSource::Extracted);
    assert_eq!(payload.dir, extracted);
    assert_eq!(fs::read(&payload.library).unwrap(), LIB_BYTES);

    // Without XDG_DATA_HOME the default is ~/.local/share/warp-scribe/fcitx5.
    let default_dir = scratch.home.join(".local/share/warp-scribe/fcitx5");
    write_payload(&default_dir, b"home-lib", b"home-conf");
    let env_default = Env::new([("HOME", scratch.home.to_string_lossy().into_owned())]);
    let payload = locate_payload(&env_default, None).unwrap();
    assert_eq!(payload.source, PayloadSource::DataHome);
    assert_eq!(payload.dir, default_dir);
    assert_eq!(fs::read(&payload.library).unwrap(), b"home-lib");
}

#[test]
fn missing_payload_names_missing_files_and_env_override_never_falls_back() {
    let scratch = Scratch::new();
    let (bin, _) = scratch.extracted_dir();
    let data = scratch.data_payload_dir();
    write_payload(&data, b"data-lib", b"data-conf");

    // The override is authoritative: an incomplete override is an error, not
    // a silent fallback to the complete data-home payload.
    let broken = scratch.root().join("broken-override");
    fs::create_dir_all(&broken).unwrap();
    fs::write(broken.join(PAYLOAD_LIBRARY), b"lib-only").unwrap();
    let env = scratch.with_env(&[(ADDON_DIR_ENV, &broken.to_string_lossy())]);
    let error = locate_payload(&env, Some(&bin)).unwrap_err();
    assert!(
        matches!(error, AddonInstallError::MissingPayload(_)),
        "{error:?}"
    );
    let message = error.to_string();
    assert!(message.contains(ADDON_DIR_ENV), "{message}");
    assert!(message.contains(PAYLOAD_CONF), "{message}");
    assert!(message.contains(&broken.display().to_string()), "{message}");
    assert!(!message.contains(&data.display().to_string()), "{message}");

    // Empty environment: every candidate is named with its missing files.
    let empty = Scratch::new();
    let error = locate_payload(&empty.env, None).unwrap_err();
    let message = error.to_string();
    assert!(message.contains(PAYLOAD_LIBRARY), "{message}");
    assert!(message.contains(PAYLOAD_CONF), "{message}");
    assert!(
        message.contains(&empty.data_payload_dir().display().to_string()),
        "{message}"
    );
    assert!(
        message.contains("$XDG_DATA_HOME/warp-scribe/fcitx5"),
        "{message}"
    );
}

// ---------------------------------------------------------------------------
// Install, loader drop-in, idempotence and status
// ---------------------------------------------------------------------------

#[test]
fn install_writes_user_files_and_dropin_and_status_reports_restart_then_loaded() {
    let scratch = Scratch::new();
    let (bin, _) = scratch.extracted_dir();
    let probe = FakeProbe::running();
    let paths = scratch.paths();

    let outcome = addon_install::install_addon(&scratch.env, Some(&bin), &probe).unwrap();
    assert!(outcome.changed);
    assert!(outcome.daemon_reloaded);
    assert!(outcome.daemon_reload_error.is_none());
    assert_eq!(probe.reload_calls(), 1);
    assert!(matches!(
        &outcome.route,
        LoaderRoute::SystemdUser { unit, pid: 4242, .. } if unit == "omarchy-fcitx5.service"
    ));
    let expected_value = format!("{}:/usr/lib/fcitx5", paths.payload_dir.display());
    assert_eq!(
        outcome.loader_value.as_deref(),
        Some(expected_value.as_str())
    );
    let drop_in = paths
        .config_home
        .join("systemd/user/omarchy-fcitx5.service.d")
        .join(DROP_IN_FILE_NAME);
    assert_eq!(outcome.drop_in_path.as_deref(), Some(drop_in.as_path()));

    // Installed copies.
    assert_eq!(fs::read(&paths.installed_library).unwrap(), LIB_BYTES);
    assert_eq!(fs::read(&paths.installed_conf).unwrap(), CONF_BYTES);
    assert_eq!(fs::read(&paths.addon_conf).unwrap(), CONF_BYTES);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&paths.installed_library)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o644
        );
        assert_eq!(
            fs::metadata(&paths.addon_conf)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o644
        );
    }
    let drop_in_text = fs::read_to_string(&drop_in).unwrap();
    assert!(drop_in_text.contains(DROP_IN_MARKER), "{drop_in_text}");
    assert!(drop_in_text.contains("[Service]"), "{drop_in_text}");
    assert!(
        drop_in_text.contains(&format!(
            "Environment=FCITX_ADDON_DIRS={}:{}",
            paths.payload_dir.display(),
            "/usr/lib/fcitx5"
        )),
        "{drop_in_text}"
    );
    assert!(drop_in_text.ends_with('\n'));

    // Every action is user-owned under the scratch root; nothing under /usr.
    for action in &outcome.actions {
        assert!(
            action.path.starts_with(scratch.root()),
            "action escaped the user tree: {}",
            action.path.display()
        );
        assert!(
            !action.path.starts_with("/usr"),
            "system write attempted: {}",
            action.path.display()
        );
        assert_ne!(action.action, FileActionKind::Missing);
    }
    assert_eq!(outcome.actions.len(), 4);
    assert_eq!(outcome.actions[3].action, FileActionKind::Create);

    // Status before fcitx5 restarts: installed + configured, not loaded yet.
    let status = addon_install::addon_status(&scratch.env, &probe).unwrap();
    assert!(status.installed);
    assert!(status.library_installed);
    assert!(status.conf_installed);
    assert!(status.payload_conf_installed);
    assert!(status.drop_in_installed);
    assert!(status.loader_configured);
    assert!(!status.loaded);
    assert!(status.restart_needed);
    assert!(status.fcitx5_running);
    assert_eq!(status.fcitx5_pid, Some(4242));
    assert_eq!(status.unit.as_deref(), Some("omarchy-fcitx5.service"));
    assert!(
        status
            .notes
            .iter()
            .any(|note| note.contains("restart fcitx5")),
        "{:?}",
        status.notes
    );
    assert!(status.manual_steps.is_empty());

    // Idempotent second install: no writes, no extra reload.
    let again = addon_install::install_addon(&scratch.env, Some(&bin), &probe).unwrap();
    assert!(!again.changed);
    assert!(!again.daemon_reloaded);
    assert_eq!(probe.reload_calls(), 1);
    assert!(
        again
            .actions
            .iter()
            .all(|action| action.action == FileActionKind::Unchanged),
        "{:?}",
        again.actions
    );

    // Simulate the owner restarting fcitx5: the library is now mapped and the
    // process environment carries the payload dir.
    probe.set_env(Some(&format!(
        "{}:/usr/lib/fcitx5",
        paths.payload_dir.display()
    )));
    probe.set_maps(Some(&format!(
        "7f0000-7f1000 r-xp 00000000 08:01 1 /usr/lib/fcitx5/libdbus.so\n\
         7f1000-7f2000 r-xp 00000000 08:01 2 {}\n",
        paths.installed_library.display()
    )));
    let status = addon_install::addon_status(&scratch.env, &probe).unwrap();
    assert!(status.loaded);
    assert!(!status.restart_needed);
    assert!(status.loader_configured);
    assert!(
        status.notes.iter().any(|note| note.contains("loaded")),
        "{:?}",
        status.notes
    );
    assert_eq!(probe.reload_calls(), 1, "status is read-only");
}

#[test]
fn install_preserves_existing_entries_and_derives_a_custom_system_dir() {
    let scratch = Scratch::new();
    let (bin, _) = scratch.extracted_dir();
    let paths = scratch.paths();
    let probe = FakeProbe::running();
    probe.set_env(Some("/custom/addons:/opt/fcitx5/lib"));
    probe.set_maps(Some(&format!(
        "7f0000-7f1000 r-xp 00000000 08:01 1 {}\n\
         7f1000-7f2000 r-xp 00000000 08:01 2 /opt/fcitx5/lib/libdbus.so\n",
        paths.installed_library.display()
    )));

    let outcome = addon_install::install_addon(&scratch.env, Some(&bin), &probe).unwrap();
    let value = outcome.loader_value.as_deref().unwrap();
    let entries: Vec<&str> = value.split(':').collect();
    assert_eq!(entries[0], "/custom/addons", "{value}");
    assert_eq!(entries[1], "/opt/fcitx5/lib", "{value}");
    assert!(
        entries.contains(&paths.payload_dir.to_string_lossy().as_ref()),
        "{value}"
    );
    assert!(!value.contains("/usr/lib/fcitx5"), "{value}");
    let drop_in = fs::read_to_string(outcome.drop_in_path.as_ref().unwrap()).unwrap();
    assert!(
        drop_in.contains(&format!("Environment=FCITX_ADDON_DIRS={value}")),
        "{drop_in}"
    );
}

#[test]
fn an_existing_dropin_value_is_preserved_and_updated() {
    let scratch = Scratch::new();
    let (bin, _) = scratch.extracted_dir();
    let probe = FakeProbe::running();
    let drop_in = scratch
        .config_home
        .join("systemd/user/omarchy-fcitx5.service.d")
        .join(DROP_IN_FILE_NAME);
    fs::create_dir_all(drop_in.parent().unwrap()).unwrap();
    fs::write(
        &drop_in,
        "[Service]\nEnvironment=FCITX_ADDON_DIRS=/from-dropin:/usr/lib/fcitx5\n",
    )
    .unwrap();

    let outcome = addon_install::install_addon(&scratch.env, Some(&bin), &probe).unwrap();
    assert_eq!(outcome.actions[3].action, FileActionKind::Update);
    assert!(outcome.changed);
    assert_eq!(probe.reload_calls(), 1);
    let value = outcome.loader_value.as_deref().unwrap();
    assert!(value.contains("/from-dropin"), "{value}");
    assert!(value.contains("/usr/lib/fcitx5"), "{value}");
    assert!(
        value.contains(&scratch.paths().payload_dir.to_string_lossy().as_ref()),
        "{value}"
    );
    let contents = fs::read_to_string(&drop_in).unwrap();
    assert!(contents.contains(DROP_IN_MARKER));
    assert!(
        contents.contains(&format!("Environment=FCITX_ADDON_DIRS={value}")),
        "{contents}"
    );
}

#[test]
fn a_stale_or_missing_dropin_is_reported_by_read_only_status() {
    let scratch = Scratch::new();
    let (bin, _) = scratch.extracted_dir();
    let probe = FakeProbe::running();

    // Before anything: nothing installed, nothing written, no reload.
    let status = addon_install::addon_status(&scratch.env, &probe).unwrap();
    assert!(!status.installed);
    assert!(!status.loader_configured);
    assert!(!status.loaded);
    assert!(!status.restart_needed);
    assert_eq!(probe.reload_calls(), 0);
    assert!(
        !scratch.data_home.exists(),
        "status must not create data dirs"
    );
    assert!(
        !scratch.config_home.exists(),
        "status must not create config dirs"
    );
    assert!(!status.notes.is_empty());

    addon_install::install_addon(&scratch.env, Some(&bin), &probe).unwrap();
    let drop_in = scratch
        .config_home
        .join("systemd/user/omarchy-fcitx5.service.d")
        .join(DROP_IN_FILE_NAME);
    fs::write(&drop_in, "[Service]\nEnvironment=FCITX_ADDON_DIRS=/old\n").unwrap();
    let reloads = probe.reload_calls();
    let status = addon_install::addon_status(&scratch.env, &probe).unwrap();
    assert!(status.drop_in_installed);
    assert!(!status.loader_configured);
    assert!(!status.restart_needed);
    assert!(
        status.notes.iter().any(|note| note.contains("out of date")),
        "{:?}",
        status.notes
    );
    assert_eq!(
        probe.reload_calls(),
        reloads,
        "status must not reload or write"
    );
    assert_eq!(
        fs::read_to_string(&drop_in).unwrap(),
        "[Service]\nEnvironment=FCITX_ADDON_DIRS=/old\n",
        "status must not repair the drop-in"
    );
}

// ---------------------------------------------------------------------------
// Route failures, fallbacks and diagnostics
// ---------------------------------------------------------------------------

#[test]
fn route_requires_a_service_unit_confirmed_main_pid_and_running_process() {
    let probe = FakeProbe::running();
    assert!(matches!(
        discover_route(&probe),
        LoaderRoute::SystemdUser { .. }
    ));

    let probe = FakeProbe::running();
    probe.set_pid(None);
    let route = discover_route(&probe);
    assert!(matches!(route, LoaderRoute::Unavailable { .. }));
    assert!(route.reason().unwrap().contains("no running fcitx5"));

    let probe = FakeProbe::running();
    probe.set_cgroup(Some("0::/user.slice/user-1000.slice/session-2.scope\n"));
    let route = discover_route(&probe);
    assert!(
        route
            .reason()
            .unwrap()
            .contains("not running inside a systemd user .service unit"),
        "{route:?}"
    );

    let probe = FakeProbe::running();
    probe.set_unit(Some(UnitInfo {
        id: "omarchy-fcitx5.service".to_string(),
        main_pid: Some(999),
        ..UnitInfo::default()
    }));
    let route = discover_route(&probe);
    assert!(route.reason().unwrap().contains("MainPID"), "{route:?}");

    let probe = FakeProbe::running();
    probe.set_unit(None);
    let route = discover_route(&probe);
    assert!(
        route.reason().unwrap().contains("systemctl --user show"),
        "{route:?}"
    );
}

#[test]
fn unavailable_route_writes_no_dropin_and_reports_manual_and_admin_fallback() {
    let scratch = Scratch::new();
    let (bin, _) = scratch.extracted_dir();
    let probe = FakeProbe::running();
    probe.set_cgroup(Some("0::/user.slice/user-1000.slice/session-2.scope\n"));

    let outcome = addon_install::install_addon(&scratch.env, Some(&bin), &probe).unwrap();
    assert!(
        outcome.changed,
        "user-owned payload files are still installed"
    );
    assert!(!outcome.daemon_reloaded);
    assert_eq!(probe.reload_calls(), 0);
    assert!(matches!(outcome.route, LoaderRoute::Unavailable { .. }));
    assert!(outcome.loader_value.is_none());
    assert!(outcome.drop_in_path.is_none());
    assert!(
        !scratch
            .config_home
            .join("systemd/user/omarchy-fcitx5.service.d")
            .exists(),
        "no drop-in may be written without a user-owned unit"
    );

    let fallback = outcome.fallback.join("\n");
    assert!(fallback.contains("export FCITX_ADDON_DIRS="), "{fallback}");
    assert!(
        fallback.contains(&scratch.paths().payload_dir.display().to_string()),
        "{fallback}"
    );
    assert!(fallback.contains("/usr/lib/fcitx5"), "{fallback}");
    assert!(fallback.contains("sudo install -m 0644"), "{fallback}");
    assert!(
        fallback.contains("/usr/share/fcitx5/addon/warp_scribe_commit.conf"),
        "{fallback}"
    );
    assert!(fallback.contains("never restarts it"), "{fallback}");

    // The user-owned payload files are present even though the loader route
    // needs a manual/admin step.
    let paths = scratch.paths();
    assert_eq!(fs::read(&paths.installed_library).unwrap(), LIB_BYTES);
    assert_eq!(fs::read(&paths.addon_conf).unwrap(), CONF_BYTES);

    let status = addon_install::addon_status(&scratch.env, &probe).unwrap();
    assert!(status.installed);
    assert!(!status.loader_configured);
    assert!(!status.restart_needed);
    assert!(!status.manual_steps.is_empty());
    assert!(
        status
            .manual_steps
            .iter()
            .any(|step| step.contains("sudo install -m 0644")),
        "{:?}",
        status.manual_steps
    );
    assert!(
        status.notes.iter().any(|note| note.contains("unavailable")),
        "{:?}",
        status.notes
    );
}

#[test]
fn daemon_reload_failure_is_reported_without_claiming_reload() {
    let scratch = Scratch::new();
    let (bin, _) = scratch.extracted_dir();
    let probe = FakeProbe::running();
    probe.set_reload_error("Failed to connect to bus");
    let outcome = addon_install::install_addon(&scratch.env, Some(&bin), &probe).unwrap();
    assert!(outcome.changed);
    assert!(!outcome.daemon_reloaded);
    assert_eq!(
        outcome.daemon_reload_error.as_deref(),
        Some("Failed to connect to bus")
    );
    assert_eq!(probe.reload_calls(), 1);
    assert!(outcome.status.installed);
    assert!(outcome.status.loader_configured);
    assert!(outcome.status.restart_needed);
}

#[test]
fn status_reports_not_running_after_a_previous_install() {
    let scratch = Scratch::new();
    let (bin, _) = scratch.extracted_dir();
    let probe = FakeProbe::running();
    addon_install::install_addon(&scratch.env, Some(&bin), &probe).unwrap();

    // The fcitx5 process exits; the managed drop-in is still on disk.
    probe.set_pid(None);
    let status = addon_install::addon_status(&scratch.env, &probe).unwrap();
    assert!(status.installed);
    assert!(status.drop_in_installed);
    assert!(status.loader_configured);
    assert!(!status.fcitx5_running);
    assert!(!status.restart_needed);
    assert!(
        status
            .notes
            .iter()
            .any(|note| note.contains("not running") || note.contains("start it")),
        "{:?}",
        status.notes
    );
}

// ---------------------------------------------------------------------------
// Reversal
// ---------------------------------------------------------------------------

#[test]
fn uninstall_removes_only_owned_files_and_cleans_empty_dirs() {
    let scratch = Scratch::new();
    let (bin, _) = scratch.extracted_dir();
    let probe = FakeProbe::running();
    addon_install::install_addon(&scratch.env, Some(&bin), &probe).unwrap();
    let paths = scratch.paths();
    let drop_in = paths
        .config_home
        .join("systemd/user/omarchy-fcitx5.service.d")
        .join(DROP_IN_FILE_NAME);
    assert!(paths.installed_library.exists());
    assert!(paths.addon_conf.exists());
    assert!(drop_in.exists());

    let outcome = addon_install::uninstall_addon(&scratch.env, &probe).unwrap();
    assert!(outcome.changed);
    assert!(outcome.daemon_reloaded);
    assert_eq!(
        probe.reload_calls(),
        2,
        "one reload on install, one on uninstall"
    );
    assert!(!paths.installed_library.exists());
    assert!(!paths.installed_conf.exists());
    assert!(!paths.addon_conf.exists());
    assert!(!drop_in.exists());
    assert!(!paths.payload_dir.exists(), "empty payload dir is removed");
    assert!(
        !paths.fcitx_addon_dir.exists(),
        "empty addon dir is removed"
    );
    assert!(
        !scratch.data_home.join("warp-scribe").exists(),
        "empty warp-scribe dir is removed"
    );
    assert!(
        !paths
            .config_home
            .join("systemd/user/omarchy-fcitx5.service.d")
            .exists(),
        "empty drop-in dir is removed"
    );

    let again = addon_install::uninstall_addon(&scratch.env, &probe).unwrap();
    assert!(!again.changed);
    assert!(!again.daemon_reloaded);
    assert_eq!(probe.reload_calls(), 2);
    assert!(
        again
            .actions
            .iter()
            .all(|action| action.action == FileActionKind::Missing),
        "{:?}",
        again.actions
    );
    assert!(again.daemon_reload_error.is_none());
}

#[test]
fn uninstall_preserves_other_files_and_other_dropins() {
    let scratch = Scratch::new();
    let (bin, _) = scratch.extracted_dir();
    let probe = FakeProbe::running();
    addon_install::install_addon(&scratch.env, Some(&bin), &probe).unwrap();
    let paths = scratch.paths();
    let drop_in_dir = paths
        .config_home
        .join("systemd/user/omarchy-fcitx5.service.d");
    let other_dropin = drop_in_dir.join("20-other.conf");
    let other_addon = paths.fcitx_addon_dir.join("other_addon.conf");
    let other_payload = paths.payload_dir.join("other.bin");
    fs::write(&other_dropin, "[Service]\nEnvironment=OTHER=1\n").unwrap();
    fs::write(&other_addon, "[Addon]\nName=Other\n").unwrap();
    fs::write(&other_payload, b"keep me").unwrap();

    let outcome = addon_install::uninstall_addon(&scratch.env, &probe).unwrap();
    assert!(outcome.changed);
    assert!(!paths.installed_library.exists());
    assert!(!paths.addon_conf.exists());
    assert!(!drop_in_dir.join(DROP_IN_FILE_NAME).exists());
    assert!(other_dropin.exists(), "another drop-in is preserved");
    assert!(other_addon.exists(), "another addon conf is preserved");
    assert!(other_payload.exists(), "another payload file is preserved");
    assert!(drop_in_dir.exists());
    assert!(paths.fcitx_addon_dir.exists());
    assert!(paths.payload_dir.exists());
}

#[test]
fn uninstall_finds_a_managed_dropin_even_without_a_discoverable_unit() {
    let scratch = Scratch::new();
    let probe = FakeProbe::running();
    probe.set_pid(None);
    let paths = scratch.paths();
    fs::create_dir_all(&paths.payload_dir).unwrap();
    fs::write(&paths.installed_library, LIB_BYTES).unwrap();
    fs::write(&paths.installed_conf, CONF_BYTES).unwrap();
    let drop_in_dir = scratch.config_home.join("systemd/user/old-unit.service.d");
    fs::create_dir_all(&drop_in_dir).unwrap();
    let drop_in = drop_in_dir.join(DROP_IN_FILE_NAME);
    fs::write(
        &drop_in,
        addon_install::render_dropin("/old/payload:/usr/lib/fcitx5"),
    )
    .unwrap();
    // An unrelated user drop-in with the same name but no marker is not ours.
    let foreign_dir = scratch.config_home.join("systemd/user/foreign.service.d");
    fs::create_dir_all(&foreign_dir).unwrap();
    let foreign = foreign_dir.join(DROP_IN_FILE_NAME);
    fs::write(&foreign, "[Service]\nEnvironment=OTHER=1\n").unwrap();

    let outcome = addon_install::uninstall_addon(&scratch.env, &probe).unwrap();
    assert!(outcome.changed);
    assert!(outcome.daemon_reloaded);
    assert_eq!(probe.reload_calls(), 1);
    assert!(
        !drop_in.exists(),
        "managed drop-in is removed without a live unit"
    );
    assert!(
        foreign.exists(),
        "a non-managed same-name file is preserved"
    );
    assert!(!paths.installed_library.exists());
    assert!(!paths.installed_conf.exists());
}

#[test]
fn old_addon_names_are_never_install_targets() {
    let scratch = Scratch::new();
    let (bin, _) = scratch.extracted_dir();
    let probe = FakeProbe::running();
    let plan = addon_install::plan_addon_install(&scratch.env, Some(&bin), &probe).unwrap();
    for action in &plan.actions {
        assert!(
            action.path.starts_with(scratch.root()),
            "non-user path: {}",
            action.path.display()
        );
        let name = action.path.file_name().unwrap().to_string_lossy();
        assert_ne!(name, addon_install::OLD_ADDON_LIBRARY);
        assert_ne!(name, addon_install::OLD_ADDON_CONF);
        assert_ne!(name, "scribe_commit.conf");
    }
    assert!(
        !plan
            .fallback
            .iter()
            .any(|step| step.contains("libscribe_commit.so"))
    );
}
