//! Shared fakes and helpers for the T30–T32 settings/onboarding probes.
//! Every test runs with scratch HOME/XDG roots and injected panel services:
//! no live network, API, microphone, fcitx5/DBus, media player, compositor or
//! owner key is touched.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{
    AnyWindowHandle, AppContext as _, Entity, Modifiers, Point, TestAppContext, VisualTestContext,
    px, size,
};
use warp_scribe::core_host::{
    CoreBackend, CoreCommand, CoreSnapshot, CoreUpdate, HeldPlayer, HistoryPasteReply, HostRequest,
    SettingsApplyResult,
};
use warp_scribe::host::{Host, HostConfig, HostEnvironment, HostEvent, Launch, MainSection};
use warp_scribe::overlay::OverlayPolicy;
use warp_scribe::panel::{AddonInstallView, AddonStatusView, ModelStatusView, PanelServices};
use warp_scribe::ui::window::MainWindow;
use warp_scribe_core::doctor::{Check, Report};
use warp_scribe_core::history::{Entry, History};
use warp_scribe_core::paths::{Env, Paths};
use warp_scribe_core::provider::KeyCheck;
use warp_scribe_core::settings::{Settings, SettingsSnapshot, WindowBox};
use warp_scribe_core::whisper::WhisperModel;

/// Scriptable core behind `CoreBackend`.
#[derive(Clone)]
pub struct FakeCore {
    inner: Arc<Mutex<FakeState>>,
}

#[derive(Default)]
struct FakeState {
    snapshot: CoreSnapshot,
    updates: Vec<CoreUpdate>,
    commands: Vec<CoreCommand>,
    settings: Option<SettingsSnapshot>,
    settings_changes: Vec<BTreeMap<String, String>>,
    media_resumes: usize,
    history: Option<Arc<Mutex<History>>>,
    history_clear_calls: Vec<bool>,
    paste_calls: Vec<Option<String>>,
    paste_result: Option<Result<HistoryPasteReply, String>>,
    window_box_calls: Vec<Option<WindowBox>>,
}

impl FakeCore {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(FakeState {
                snapshot: CoreSnapshot::default(),
                settings: Some(default_snapshot()),
                ..Default::default()
            })),
        }
    }

    pub fn set_snapshot(&self, snapshot: CoreSnapshot) {
        self.inner.lock().unwrap().snapshot = snapshot;
    }

    pub fn current_snapshot(&self) -> CoreSnapshot {
        self.inner.lock().unwrap().snapshot.clone()
    }

    pub fn set_phase(&self, phase: warp_scribe_core::session::Phase) {
        self.inner.lock().unwrap().snapshot.phase = phase;
    }

    pub fn set_held_players(&self, players: Vec<HeldPlayer>) {
        self.inner.lock().unwrap().snapshot.held_players = players;
    }

    pub fn push_update(&self, update: CoreUpdate) {
        let mut state = self.inner.lock().unwrap();
        match &update {
            CoreUpdate::SettingsUpdated(snapshot) => state.settings = Some(snapshot.clone()),
            CoreUpdate::SettingsApplied(result) if result.ok => {
                if let Some(snapshot) = &result.snapshot {
                    state.settings = Some(snapshot.clone());
                }
            }
            _ => {}
        }
        state.updates.push(update);
    }

    pub fn settings_changes(&self) -> Vec<BTreeMap<String, String>> {
        self.inner.lock().unwrap().settings_changes.clone()
    }

    pub fn media_resumes(&self) -> usize {
        self.inner.lock().unwrap().media_resumes
    }

    pub fn history_clear_calls(&self) -> Vec<bool> {
        self.inner.lock().unwrap().history_clear_calls.clone()
    }

    pub fn paste_calls(&self) -> Vec<Option<String>> {
        self.inner.lock().unwrap().paste_calls.clone()
    }

    pub fn set_paste_reply(&self, result: Result<HistoryPasteReply, String>) {
        self.inner.lock().unwrap().paste_result = Some(result);
    }

    pub fn window_box_calls(&self) -> Vec<Option<WindowBox>> {
        self.inner.lock().unwrap().window_box_calls.clone()
    }

    pub fn set_history(&self, history: Arc<Mutex<History>>) {
        self.inner.lock().unwrap().history = Some(history);
    }

    pub fn set_settings_snapshot(&self, snapshot: SettingsSnapshot) {
        self.inner.lock().unwrap().settings = Some(snapshot);
    }

    /// Accept the last queued changes with a refreshed snapshot and deliver it
    /// through the host pump exactly like the production core does.
    pub fn accept_settings(&self, settings: &Settings) {
        let snapshot = snapshot_of(settings);
        self.inner.lock().unwrap().settings = Some(snapshot.clone());
        self.push_update(CoreUpdate::SettingsApplied(SettingsApplyResult {
            ok: true,
            error: None,
            note: Some("saved and applied".into()),
            snapshot: Some(snapshot),
        }));
    }

    pub fn reject_settings(&self, error: &str) {
        self.push_update(CoreUpdate::SettingsApplied(SettingsApplyResult {
            ok: false,
            error: Some(error.to_string()),
            note: None,
            snapshot: None,
        }));
    }
}

impl CoreBackend for FakeCore {
    fn snapshot(&self) -> CoreSnapshot {
        self.inner.lock().unwrap().snapshot.clone()
    }

    fn command(&self, command: CoreCommand) {
        self.inner.lock().unwrap().commands.push(command);
    }

    fn take_host_requests(&self) -> Vec<HostRequest> {
        Vec::new()
    }

    fn take_updates(&self) -> Vec<CoreUpdate> {
        std::mem::take(&mut self.inner.lock().unwrap().updates)
    }

    fn shutdown(&self) {}

    fn settings_snapshot(&self) -> Option<SettingsSnapshot> {
        self.inner.lock().unwrap().settings.clone()
    }

    fn set_settings(&self, changes: BTreeMap<String, String>) {
        self.inner.lock().unwrap().settings_changes.push(changes);
    }

    fn set_window_box(&self, window_box: Option<WindowBox>) -> Result<SettingsSnapshot, String> {
        let mut state = self.inner.lock().unwrap();
        state.window_box_calls.push(window_box);
        let Some(current) = state.settings.clone() else {
            return Err("no settings snapshot in fake".into());
        };
        let mut updated = current;
        updated.settings.window_box = window_box.and_then(WindowBox::sane);
        state.settings = Some(updated.clone());
        Ok(updated)
    }

    fn history(&self) -> Option<Arc<Mutex<History>>> {
        self.inner.lock().unwrap().history.clone()
    }

    fn history_clear(&self, confirm: bool) -> Result<usize, String> {
        let history = {
            let mut state = self.inner.lock().unwrap();
            state.history_clear_calls.push(confirm);
            state.history.clone()
        };
        let Some(history) = history else {
            return Err("history is unavailable in this fake".into());
        };
        let mut history = history.lock().unwrap();
        let count = history.len();
        if confirm {
            history
                .clear()
                .map_err(|error| format!("could not clear history: {error}"))?;
        }
        Ok(count)
    }

    fn paste_last(&self, id: Option<&str>) -> Result<HistoryPasteReply, String> {
        let mut state = self.inner.lock().unwrap();
        state.paste_calls.push(id.map(str::to_string));
        state.paste_result.clone().unwrap_or_else(|| {
            Ok(HistoryPasteReply {
                outcome: "committed".into(),
                note: Some("Pasted 1 characters.".into()),
            })
        })
    }

    fn retry_last(&self) -> bool {
        true
    }

    fn resume_media(&self) -> bool {
        self.inner.lock().unwrap().media_resumes += 1;
        true
    }
}

pub fn default_snapshot() -> SettingsSnapshot {
    SettingsSnapshot::new(
        &Settings::default(),
        Path::new("/tmp/probe-settings.json"),
        false,
    )
}

pub fn snapshot_of(settings: &Settings) -> SettingsSnapshot {
    SettingsSnapshot::new(settings, Path::new("/tmp/probe-settings.json"), false)
}

/// Injectable panel services: recorded calls, canned answers.
#[derive(Clone)]
pub struct FakeServices {
    inner: Arc<Mutex<ServicesState>>,
}

struct ServicesState {
    verify_calls: Vec<Option<String>>,
    verify_result: KeyCheck,
    doctor_report: Report,
    addon_status: Result<AddonStatusView, String>,
    addon_install: Result<AddonInstallView, String>,
    addon_status_calls: usize,
    addon_install_calls: usize,
    cli_path: Option<PathBuf>,
    model_status: ModelStatusView,
    model_status_calls: usize,
    model_status_models: Vec<WhisperModel>,
    download_result: Result<ModelStatusView, String>,
    download_calls: usize,
    download_models: Vec<WhisperModel>,
}

impl Default for FakeServices {
    fn default() -> Self {
        Self {
            inner: Arc::new(Mutex::new(ServicesState {
                verify_calls: Vec::new(),
                verify_result: KeyCheck::Valid {
                    model: "scribe_v3_live".into(),
                },
                doctor_report: fake_doctor_report(),
                addon_status: Ok(fake_addon_status(false, false, false)),
                addon_install: Ok(fake_install_outcome(true, false, false)),
                addon_status_calls: 0,
                addon_install_calls: 0,
                cli_path: None,
                model_status: ModelStatusView::Missing,
                model_status_calls: 0,
                model_status_models: Vec::new(),
                download_result: Ok(ModelStatusView::Ready {
                    path: PathBuf::from("/scratch/models/ggml-medium-q8_0.bin"),
                    size: 823_369_779,
                }),
                download_calls: 0,
                download_models: Vec::new(),
            })),
        }
    }
}

impl FakeServices {
    pub fn set_verify(&self, result: KeyCheck) {
        self.inner.lock().unwrap().verify_result = result;
    }

    pub fn verify_calls(&self) -> Vec<Option<String>> {
        self.inner.lock().unwrap().verify_calls.clone()
    }

    pub fn set_doctor(&self, report: Report) {
        self.inner.lock().unwrap().doctor_report = report;
    }

    pub fn set_addon_status(&self, result: Result<AddonStatusView, String>) {
        self.inner.lock().unwrap().addon_status = result;
    }

    pub fn set_addon_install(&self, result: Result<AddonInstallView, String>) {
        self.inner.lock().unwrap().addon_install = result;
    }

    pub fn addon_status_calls(&self) -> usize {
        self.inner.lock().unwrap().addon_status_calls
    }

    pub fn addon_install_calls(&self) -> usize {
        self.inner.lock().unwrap().addon_install_calls
    }

    pub fn set_cli_path(&self, path: PathBuf) {
        self.inner.lock().unwrap().cli_path = Some(path);
    }

    pub fn set_model_status(&self, status: ModelStatusView) {
        self.inner.lock().unwrap().model_status = status;
    }

    pub fn model_status_calls(&self) -> usize {
        self.inner.lock().unwrap().model_status_calls
    }

    pub fn model_status_models(&self) -> Vec<WhisperModel> {
        self.inner.lock().unwrap().model_status_models.clone()
    }

    pub fn set_download_result(&self, result: Result<ModelStatusView, String>) {
        self.inner.lock().unwrap().download_result = result;
    }

    pub fn download_calls(&self) -> usize {
        self.inner.lock().unwrap().download_calls
    }

    pub fn download_models(&self) -> Vec<WhisperModel> {
        self.inner.lock().unwrap().download_models.clone()
    }
}

impl PanelServices for FakeServices {
    fn verify_key(&self, _paths: &Paths, _env: &Env, candidate: Option<&str>) -> KeyCheck {
        let mut state = self.inner.lock().unwrap();
        state.verify_calls.push(candidate.map(str::to_string));
        state.verify_result.clone()
    }

    fn doctor(&self, _env: &Env) -> Report {
        self.inner.lock().unwrap().doctor_report.clone()
    }

    fn addon_status(&self, _env: &Env) -> Result<AddonStatusView, String> {
        let mut state = self.inner.lock().unwrap();
        state.addon_status_calls += 1;
        state.addon_status.clone()
    }

    fn addon_install(&self, _env: &Env) -> Result<AddonInstallView, String> {
        let mut state = self.inner.lock().unwrap();
        state.addon_install_calls += 1;
        state.addon_install.clone()
    }

    fn cli_path(&self, executable: &Path) -> PathBuf {
        if let Some(path) = &self.inner.lock().unwrap().cli_path {
            return path.clone();
        }
        warp_scribe::panel::default_cli_path(executable)
    }

    fn model_status(&self, env: &Env) -> ModelStatusView {
        self.model_status_for(env, WhisperModel::MediumQ8_0)
    }

    fn model_status_for(&self, _env: &Env, model: WhisperModel) -> ModelStatusView {
        let mut state = self.inner.lock().unwrap();
        state.model_status_calls += 1;
        state.model_status_models.push(model);
        state.model_status.clone()
    }

    fn download_model(&self, env: &Env) -> Result<ModelStatusView, String> {
        self.download_model_for(env, WhisperModel::MediumQ8_0)
    }

    fn download_model_for(
        &self,
        _env: &Env,
        model: WhisperModel,
    ) -> Result<ModelStatusView, String> {
        let mut state = self.inner.lock().unwrap();
        state.download_calls += 1;
        state.download_models.push(model);
        let result = state.download_result.clone();
        if let Ok(status) = &result {
            state.model_status = status.clone();
        }
        result
    }
}

pub fn fake_model_ready() -> ModelStatusView {
    ModelStatusView::Ready {
        path: PathBuf::from("/scratch/models/ggml-medium-q8_0.bin"),
        size: 823_369_779,
    }
}

pub fn fake_model_missing() -> ModelStatusView {
    ModelStatusView::Missing
}

pub fn fake_model_downloading(percent: u64) -> ModelStatusView {
    let total = 823_369_779u64;
    ModelStatusView::Downloading {
        downloaded: total * percent / 100,
        total,
    }
}

pub fn fake_doctor_report() -> Report {
    Report::new(vec![
        Check::ok(
            "config",
            "settings.json is valid",
            "edit settings in the app",
        ),
        Check::warn(
            "key_mode",
            "API key is present",
            "verify it with Verify current key",
        ),
        Check::fail(
            "addon",
            "fcitx5 addon is not loaded",
            "install the addon and restart fcitx5 yourself",
        ),
    ])
}

pub fn fake_addon_status(installed: bool, loaded: bool, restart_needed: bool) -> AddonStatusView {
    AddonStatusView {
        installed,
        library_installed: installed,
        conf_installed: installed,
        loader_configured: installed,
        loaded,
        restart_needed,
        fcitx5_running: true,
        fcitx5_pid: Some(4242),
        unit: Some("fcitx5.service".into()),
        route: "systemd user unit fcitx5.service".into(),
        drop_in_path: Some(PathBuf::from(
            "/scratch/systemd/user/fcitx5.service.d/x.conf",
        )),
        payload_dir: PathBuf::from("/scratch/.local/share/warp-scribe/fcitx5"),
        library_path: PathBuf::from(
            "/scratch/.local/share/warp-scribe/fcitx5/libwarp_scribe_commit.so",
        ),
        addon_conf_path: PathBuf::from("/scratch/.config/fcitx5/addon/warp_scribe_commit.conf"),
        notes: if restart_needed {
            vec!["restart fcitx5 to load the addon (the app never restarts it)".into()]
        } else if loaded {
            vec!["the addon is loaded by the running fcitx5".into()]
        } else {
            Vec::new()
        },
        manual_steps: Vec::new(),
    }
}

pub fn fake_install_outcome(changed: bool, loaded: bool, restart_needed: bool) -> AddonInstallView {
    AddonInstallView {
        changed,
        daemon_reloaded: changed,
        daemon_reload_error: None,
        fallback: Vec::new(),
        status: fake_addon_status(true, loaded, restart_needed),
    }
}

pub fn scratch_environment(home: &Path, executable: &str) -> HostEnvironment {
    scratch_environment_with(home, executable, &[])
}

pub fn scratch_environment_with(
    home: &Path,
    executable: &str,
    extra: &[(&str, &str)],
) -> HostEnvironment {
    // Point every home resolution at the scratch directory: Unix reads HOME,
    // Windows prefers USERPROFILE. Both refer to the same temp root here, so
    // neither the host nor the panel fakes can reach the owner's real ~/.warp.
    let scratch_home = home.to_string_lossy().into_owned();
    let mut pairs = vec![
        ("HOME", scratch_home.clone()),
        ("USERPROFILE", scratch_home),
    ];
    for (key, value) in extra {
        pairs.push((*key, (*value).to_string()));
    }
    let env = Env::new(pairs);
    let paths = Paths::discover(&env).expect("scratch paths");
    HostEnvironment {
        env,
        paths,
        executable: PathBuf::from(executable),
    }
}

pub struct Probe {
    pub host: Entity<Host>,
    pub events: mpsc::Sender<HostEvent>,
    pub core: FakeCore,
    pub services: FakeServices,
}

pub struct ProbeOptions {
    pub launch: Launch,
    pub initial_section: MainSection,
    pub environment: Option<HostEnvironment>,
}

impl Default for ProbeOptions {
    fn default() -> Self {
        Self {
            launch: Launch::default(),
            initial_section: MainSection::Settings,
            environment: None,
        }
    }
}

pub fn start_probe(
    cx: &mut TestAppContext,
    core: FakeCore,
    services: FakeServices,
    options: ProbeOptions,
) -> Probe {
    cx.update(gpui_kit::init);
    cx.update(warp_scribe::theme::apply_kit_theme);
    let (events_tx, events_rx) = mpsc::channel();
    let config = HostConfig {
        launch: options.launch,
        overlay_policy: OverlayPolicy::WaylandLayerShell,
        core: Box::new(core.clone()),
        events_tx: events_tx.clone(),
        events_rx,
        start_tray: false,
        environment: options.environment,
        initial_section: options.initial_section,
        initial_license_open: false,
    };
    let host = cx.update(|cx| cx.new(|cx| Host::new(config, cx)));
    let services_for_host = services.clone();
    host.update(cx, |host, cx| {
        host.set_panel_services(Arc::new(services_for_host));
        host.start(cx);
    });
    cx.run_until_parked();
    Probe {
        host,
        events: events_tx,
        core,
        services,
    }
}

pub fn main_window(probe: &Probe, cx: &TestAppContext) -> Option<AnyWindowHandle> {
    probe.host.read_with(cx, |host, _| host.main_window())
}

/// Open the real MainWindow at an explicit headless window size (used for the
/// minimum-window layout and tall-settings probes). Start the probe with a
/// background launch so the host itself opens no window.
pub fn open_panel_window(
    cx: &mut TestAppContext,
    probe: &Probe,
    width: f32,
    height: f32,
) -> AnyWindowHandle {
    let host = probe.host.clone();
    let opening = cx.update(|cx| {
        let bounds = gpui::Bounds::new(gpui::point(px(0.), px(0.)), size(px(width), px(height)));
        gpui_kit::open_window(
            gpui::WindowOptions {
                window_bounds: Some(gpui::WindowBounds::Windowed(bounds)),
                app_id: Some("warp-scribe".into()),
                ..Default::default()
            },
            cx,
            move |window, cx| {
                let host = host.clone();
                cx.new(move |cx| MainWindow::new(host, window, cx))
            },
        )
    });
    cx.run_until_parked();
    let (window, _view) = ready(opening).expect("open panel test window");
    window
}

/// The output of a task the test has already run to completion, e.g. a
/// `gpui_kit::open_window` request after `cx.run_until_parked()`.
///
/// `gpui_kit::open_window` opens the window on a later turn of the foreground
/// loop and returns a `Task`; pulling the completed result out without an
/// async test body keeps the probe helpers synchronous for their callers.
fn ready<T: 'static>(task: gpui::Task<T>) -> T {
    use std::future::Future as _;
    let mut task = std::pin::pin!(task);
    match task
        .as_mut()
        .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
    {
        std::task::Poll::Ready(output) => output,
        std::task::Poll::Pending => panic!("the task has not finished; run the executor first"),
    }
}

pub fn visual(main: AnyWindowHandle, cx: &mut TestAppContext) -> &'static mut VisualTestContext {
    let view = VisualTestContext::from_window(main, cx).into_mut();
    view.run_until_parked();
    view.update(|window, cx| drop(window.draw(cx)));
    view
}

pub fn root_entity(view: &mut VisualTestContext, main: AnyWindowHandle) -> Entity<MainWindow> {
    let any = view
        .update_window(main, |root, _, _| root)
        .expect("root view");
    if let Ok(root) = any.clone().downcast::<gpui_kit::base::Root>() {
        let inner = view.update(|_, cx| root.read(cx).view().clone());
        return match inner.downcast::<MainWindow>() {
            Ok(entity) => entity,
            Err(_) => panic!("MainWindow root"),
        };
    }
    match any.downcast::<MainWindow>() {
        Ok(entity) => entity,
        Err(_) => panic!("MainWindow root"),
    }
}

pub fn redraw(view: &mut VisualTestContext) {
    view.update(|window, cx| drop(window.draw(cx)));
}

pub fn click(view: &mut VisualTestContext, selector: &str) {
    let selector: &'static str = Box::leak(selector.to_string().into_boxed_str());
    let bounds = view
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} missing from the frame"));
    let center = Point {
        x: bounds.origin.x + bounds.size.width / 2.,
        y: bounds.origin.y + bounds.size.height / 2.,
    };
    view.simulate_click(center, Modifiers::default());
    view.run_until_parked();
    redraw(view);
}

/// Click a control whose action hides/removes the window (History Paste), so
/// no redraw is attempted against a gone handle.
pub fn click_no_redraw(view: &mut VisualTestContext, selector: &str) {
    let selector: &'static str = Box::leak(selector.to_string().into_boxed_str());
    let bounds = view
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} missing from the frame"));
    let center = Point {
        x: bounds.origin.x + bounds.size.width / 2.,
        y: bounds.origin.y + bounds.size.height / 2.,
    };
    view.simulate_click(center, Modifiers::default());
    view.run_until_parked();
}

/// Advance the host pump a number of ticks without a window to redraw.
pub fn pump_host(cx: &mut TestAppContext, ticks: usize) {
    for _ in 0..ticks {
        cx.executor().advance_clock(Duration::from_millis(60));
        cx.run_until_parked();
    }
}

/// Advance the fake clock one pump tick, draw, and run the foreground pump.
pub fn pump(cx: &mut TestAppContext, view: Option<&mut VisualTestContext>) {
    cx.executor().advance_clock(Duration::from_millis(60));
    cx.run_until_parked();
    if let Some(view) = view {
        redraw(view);
    }
    cx.executor().advance_clock(Duration::from_millis(60));
    cx.run_until_parked();
}

/// Pump until `condition` holds, bounded so a stuck job fails clearly.
pub fn pump_until(
    cx: &mut TestAppContext,
    view: &mut VisualTestContext,
    mut condition: impl FnMut(&mut VisualTestContext) -> bool,
) {
    for _ in 0..30 {
        cx.executor().advance_clock(Duration::from_millis(60));
        cx.run_until_parked();
        redraw(view);
        if condition(view) {
            return;
        }
    }
    panic!("condition was not reached after pumping the timer loop");
}

pub fn focus_and_type(
    view: &mut VisualTestContext,
    handle: &gpui::FocusHandle,
    text: &str,
    enter: bool,
) {
    view.update(|window, cx| window.focus(handle, cx));
    view.simulate_keystrokes("ctrl-a");
    view.simulate_input(text);
    if enter {
        view.simulate_keystrokes("enter");
    }
    view.run_until_parked();
    redraw(view);
}

/// Focus a stored action-button handle and activate it with Enter. Works for
/// controls scrolled below the viewport, where a coordinate click would miss.
pub fn press_action(view: &mut VisualTestContext, focus: gpui::FocusHandle) {
    view.update(|window, cx| window.focus(&focus, cx));
    view.simulate_keystrokes("enter");
    view.run_until_parked();
    redraw(view);
}

pub fn set_window_size(cx: &mut TestAppContext, main: AnyWindowHandle, width: f32, height: f32) {
    cx.update_window(main, |_, window, _| {
        window.resize(size(px(width), px(height)));
    })
    .expect("resize main window");
    cx.run_until_parked();
}

pub fn seed_history(paths: &Paths, texts: &[&str]) -> Arc<Mutex<History>> {
    let (mut history, _warnings) = History::open(&paths.history_file);
    let now = warp_scribe_core::history::now_ms();
    let count = texts.len() as u64;
    for (index, text) in texts.iter().enumerate() {
        // The newest deliberate sample is appended last so newest-first order
        // is the reverse of `texts`; keep every entry inside the default
        // 30-day retention window.
        let age = (count.saturating_sub(1 + index as u64)) * 1_000;
        let entry = Entry::finished(
            "scribe_v3_live",
            "auto",
            *text,
            Duration::from_secs(1),
            now.saturating_sub(age),
        );
        history.append(entry).expect("seed history entry");
    }
    Arc::new(Mutex::new(history))
}

/// Assert the private key file really stores `expected` through the platform's
/// production encoding: a plaintext `0600`-style file on Unix, or a DPAPI
/// current-user envelope on Windows that is never plaintext on disk and
/// decrypts through the supported `key::load` path. Fake keys only.
pub fn assert_stored_key(paths: &Paths, expected: &str, context: &str) {
    #[cfg(unix)]
    {
        assert_eq!(
            std::fs::read_to_string(&paths.key_file).unwrap(),
            format!("{expected}\n"),
            "{context}"
        );
    }
    #[cfg(windows)]
    {
        let raw = std::fs::read(&paths.key_file).expect("stored key file is readable");
        assert!(!raw.is_empty(), "stored key file is empty");
        assert!(
            raw.starts_with(warp_scribe_core::windows_support::SECRET_MAGIC),
            "stored key carries the DPAPI envelope"
        );
        assert!(
            !raw.windows(expected.len())
                .any(|window| window == expected.as_bytes()),
            "stored key file must never contain the plaintext key"
        );
        assert!(
            warp_scribe_core::windows_support::has_owner_only_acl(&paths.key_file, false),
            "stored key file has an owner-only ACL"
        );
        // An empty environment isolates the file source from ELEVENLABS_API_KEY.
        let loaded = warp_scribe_core::key::load(paths, &Env::default());
        assert!(
            loaded.warnings.is_empty(),
            "stored key loads cleanly: {:?}",
            loaded.warnings
        );
        let key = loaded
            .key
            .unwrap_or_else(|| panic!("{context}: stored key decrypts for the current test user"));
        assert_eq!(key.expose(), expected, "{context}: stored key round-trips");
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (paths, expected, context);
    }
}

pub fn get_field_value(
    view: &mut VisualTestContext,
    root: &Entity<MainWindow>,
    key: &str,
) -> Option<String> {
    view.update(|_, cx| root.read(cx).settings_field_value(key, cx))
}

pub fn field_focus(
    view: &mut VisualTestContext,
    root: &Entity<MainWindow>,
    key: &str,
) -> gpui::FocusHandle {
    view.update(|_, cx| root.read(cx).settings_field_focus(key, cx))
        .unwrap_or_else(|| panic!("settings field focus {key} missing"))
}

pub fn onboarding_field_focus(
    view: &mut VisualTestContext,
    root: &Entity<MainWindow>,
) -> gpui::FocusHandle {
    view.update(|_, cx| root.read(cx).onboarding_field_focus("api_key", cx))
        .expect("onboarding key field focus")
}

pub fn onboarding_field_value(
    view: &mut VisualTestContext,
    root: &Entity<MainWindow>,
) -> Option<String> {
    view.update(|_, cx| root.read(cx).onboarding_field_value("api_key", cx))
}

pub fn bounds_inside_viewport(
    view: &mut VisualTestContext,
    selector: &'static str,
    width: f32,
    height: f32,
) -> bool {
    let Some(bounds) = view.debug_bounds(selector) else {
        return false;
    };
    bounds.left() >= px(-1.)
        && bounds.top() >= px(-1.)
        && bounds.right() <= px(width) + px(1.)
        && bounds.bottom() <= px(height) + px(1.)
}
