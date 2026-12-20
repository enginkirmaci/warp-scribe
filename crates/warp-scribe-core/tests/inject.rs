//! Router/injection tests for T16 (Linux input router, clipboard-only route).
//!
//! All tests use fake addon/window/paste/notifier clients and never touch the
//! live fcitx5 service, the clipboard, the compositor or a real window. The
//! T06 gate was accepted as clipboard-only (owner sign-off 2026-12-15), so
//! every no-input-context path must copy once and never call the paste port.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use warp_scribe_core::fcitx::{AddonClient, AddonError, AddonFuture};
use warp_scribe_core::inject::{
    DictationVerb, InjectError, InjectSettings, Notifier, PASTE_FALLBACK_ENABLED, PasteSink,
    Router, StartOutcome, Status, StopOutcome, WaylandClipboard, Window, WindowProbe,
};
use warp_scribe_core::settings::{ClipboardMode, InjectMode};

struct FakeAddonState {
    token: Option<String>,
    focus_error: Option<AddonError>,
    preedit_error: Option<AddonError>,
    commit_error: Option<AddonError>,
}

struct FakeAddon {
    state: Mutex<FakeAddonState>,
    calls: Mutex<Vec<String>>,
}

impl FakeAddon {
    fn new(token: Option<&str>) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(FakeAddonState {
                token: token.map(str::to_owned),
                focus_error: None,
                preedit_error: None,
                commit_error: None,
            }),
            calls: Mutex::new(Vec::new()),
        })
    }

    fn calls(&self) -> Vec<String> {
        self.calls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn invalidate_token(&self) {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .token = None;
    }

    fn fail_focus(&self, error: AddonError) {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .focus_error = Some(error);
    }

    fn fail_preedit(&self, error: AddonError) {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .preedit_error = Some(error);
    }

    fn fail_commit(&self, error: AddonError) {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .commit_error = Some(error);
    }

    fn record(&self, call: String) {
        self.calls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(call);
    }
}

impl AddonClient for FakeAddon {
    fn focus_token(&self) -> AddonFuture<'_, Result<String, AddonError>> {
        Box::pin(async move {
            self.record("focus_token".to_string());
            let state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(error) = &state.focus_error {
                return Err(error.clone());
            }
            Ok(state.token.clone().unwrap_or_default())
        })
    }

    fn set_preedit_for<'a>(
        &'a self,
        token: &'a str,
        text: &'a str,
    ) -> AddonFuture<'a, Result<(), AddonError>> {
        let token = token.to_owned();
        let text = text.to_owned();
        Box::pin(async move {
            self.record(format!("preedit:{token}:{text}"));
            let state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(error) = &state.preedit_error {
                return Err(error.clone());
            }
            match &state.token {
                Some(current) if current == &token => Ok(()),
                _ => Err(AddonError::FocusLost),
            }
        })
    }

    fn commit_string_for<'a>(
        &'a self,
        token: &'a str,
        text: &'a str,
    ) -> AddonFuture<'a, Result<(), AddonError>> {
        let token = token.to_owned();
        let text = text.to_owned();
        Box::pin(async move {
            self.record(format!("commit:{token}:{text}"));
            let state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(error) = &state.commit_error {
                return Err(error.clone());
            }
            match &state.token {
                Some(current) if current == &token => Ok(()),
                _ => Err(AddonError::FocusLost),
            }
        })
    }

    fn probe(&self) -> AddonFuture<'_, Result<(), AddonError>> {
        Box::pin(async move {
            self.record("probe".to_string());
            let state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(error) = &state.focus_error {
                return Err(error.clone());
            }
            Ok(())
        })
    }
}

struct FakeWindow {
    active: Mutex<Option<Window>>,
    can_verify: std::sync::atomic::AtomicBool,
}

impl FakeWindow {
    fn new(address: &str, app_id: &str) -> Arc<Self> {
        Arc::new(Self {
            active: Mutex::new(Some(Window::new(address, app_id))),
            can_verify: std::sync::atomic::AtomicBool::new(true),
        })
    }

    fn empty() -> Arc<Self> {
        Arc::new(Self {
            active: Mutex::new(None),
            can_verify: std::sync::atomic::AtomicBool::new(true),
        })
    }

    /// Simulate the addon-token-only probe with no window tracker.
    fn without_tracker(self: Arc<Self>) -> Arc<Self> {
        self.can_verify
            .store(false, std::sync::atomic::Ordering::SeqCst);
        self
    }

    fn set(&self, address: &str, app_id: &str) {
        *self
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Window::new(address, app_id));
    }
}

impl WindowProbe for FakeWindow {
    async fn active(&self) -> Result<Window, InjectError> {
        self.active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
            .ok_or(InjectError::NoWindow)
    }

    fn can_verify_target(&self) -> bool {
        self.can_verify.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[derive(Default)]
struct FakePaste {
    pasted: Mutex<Vec<String>>,
    copied: Mutex<Vec<String>>,
    copy_error: Mutex<Option<InjectError>>,
}

impl FakePaste {
    fn fail_copy(&self, error: InjectError) {
        *self
            .copy_error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(error);
    }

    fn pasted(&self) -> Vec<String> {
        self.pasted
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn copied(&self) -> Vec<String> {
        self.copied
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

impl PasteSink for FakePaste {
    async fn copy(&self, text: &str) -> Result<(), InjectError> {
        if let Some(error) = self
            .copy_error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
        {
            return Err(error);
        }
        self.copied
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(text.to_owned());
        Ok(())
    }

    async fn paste(&self, text: &str) -> Result<(), InjectError> {
        self.pasted
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(text.to_owned());
        Ok(())
    }
}

#[derive(Default)]
struct FakeNotify {
    messages: Mutex<Vec<String>>,
}

impl FakeNotify {
    fn messages(&self) -> Vec<String> {
        self.messages
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

impl Notifier for FakeNotify {
    fn notify(&self, message: &str) {
        self.messages
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(message.to_owned());
    }
}

/// Implements only the required `copy` method so `paste` uses the trait's
/// default refusal (the T06 clipboard-only route).
struct CopyOnlyPasteSink;

impl PasteSink for CopyOnlyPasteSink {
    async fn copy(&self, _text: &str) -> Result<(), InjectError> {
        Ok(())
    }
}

fn settings(mode: InjectMode) -> InjectSettings {
    InjectSettings {
        mode,
        live_preedit: true,
        hold_live: true,
        clipboard: ClipboardMode::Keep,
        paste_settle_ms: 0,
    }
}

fn external_window() -> Arc<FakeWindow> {
    FakeWindow::new("win-1", "org.gnome.Nautilus")
}

#[tokio::test]
async fn set_inject_settings_updates_the_next_take() {
    let addon = FakeAddon::new(Some("t1"));
    let paste = Arc::new(FakePaste::default());
    let mut router = Router::new(
        addon.clone(),
        external_window(),
        paste,
        FakeNotify::default(),
        settings(InjectMode::Auto),
    );

    router.set_inject_settings(InjectSettings {
        mode: InjectMode::Deferred,
        live_preedit: false,
        hold_live: false,
        clipboard: ClipboardMode::Restore,
        paste_settle_ms: 12,
    });
    assert_eq!(router.settings().mode, InjectMode::Deferred);
    assert!(!router.settings().live_preedit);
    assert!(!router.settings().hold_live);
    assert_eq!(router.settings().clipboard, ClipboardMode::Restore);
    assert_eq!(router.settings().paste_settle_ms, 12);

    // The next take follows the applied mode: Deferred commits the whole text
    // once through the token at stop instead of live preedit/commits.
    assert_eq!(
        router.start(DictationVerb::Toggle).await.unwrap(),
        StartOutcome::Deferred
    );
    router.commit("hello").await.unwrap();
    assert_eq!(router.stop().await.unwrap(), StopOutcome::Committed);
    assert_eq!(
        addon.calls(),
        vec!["focus_token".to_string(), "commit:t1:hello".to_string()]
    );

    // Switching to live with hold_live off makes a hold/Start take report the
    // LiveDisabled status on the next take.
    router.set_inject_settings(InjectSettings {
        mode: InjectMode::Live,
        live_preedit: true,
        hold_live: false,
        clipboard: ClipboardMode::Keep,
        paste_settle_ms: 0,
    });
    match router.start(DictationVerb::Start).await.unwrap() {
        StartOutcome::LiveUnavailable { status, .. } => assert_eq!(status, Status::LiveDisabled),
        other => panic!("expected LiveDisabled, got {other:?}"),
    }
}

#[tokio::test]
async fn auto_live_commits_with_spacing_and_never_pastes() {
    let addon = FakeAddon::new(Some("t1"));
    let window = external_window();
    let paste = Arc::new(FakePaste::default());
    let notify = Arc::new(FakeNotify::default());
    let mut router = Router::new(
        addon.clone(),
        window,
        paste.clone(),
        notify,
        settings(InjectMode::Auto),
    );

    assert_eq!(
        router.start(DictationVerb::Toggle).await.unwrap(),
        StartOutcome::Live
    );
    router.partial("hel").await.unwrap();
    router.commit("hello").await.unwrap();
    router.commit("world").await.unwrap();
    assert_eq!(router.stop().await.unwrap(), StopOutcome::Committed);

    assert_eq!(
        addon.calls(),
        vec![
            "focus_token".to_string(),
            "preedit:t1:hel".to_string(),
            "commit:t1:hello".to_string(),
            "commit:t1: world".to_string(),
            "preedit:t1:".to_string(),
        ]
    );
    assert!(paste.pasted().is_empty());
    assert!(paste.copied().is_empty());
}

#[tokio::test]
async fn auto_without_focus_copies_once_at_stop() {
    let addon = FakeAddon::new(None);
    let paste = Arc::new(FakePaste::default());
    let mut router = Router::new(
        addon.clone(),
        external_window(),
        paste.clone(),
        FakeNotify::default(),
        settings(InjectMode::Auto),
    );

    assert_eq!(
        router.start(DictationVerb::Toggle).await.unwrap(),
        StartOutcome::Deferred
    );
    router.commit("hello").await.unwrap();
    router.commit("world").await.unwrap();
    assert_eq!(router.stop().await.unwrap(), StopOutcome::Copied);
    assert_eq!(paste.copied(), vec!["hello world"]);
    assert!(paste.pasted().is_empty());
    assert_eq!(addon.calls(), vec!["focus_token".to_string()]);
}

#[tokio::test]
async fn live_without_focus_copies_and_never_pastes() {
    let addon = FakeAddon::new(None);
    let paste = Arc::new(FakePaste::default());
    let mut router = Router::new(
        addon.clone(),
        external_window(),
        paste.clone(),
        FakeNotify::default(),
        settings(InjectMode::Live),
    );

    match router.start(DictationVerb::Toggle).await.unwrap() {
        StartOutcome::LiveUnavailable { status, .. } => assert_eq!(status, Status::FocusLost),
        other => panic!("expected LiveUnavailable, got {other:?}"),
    }
    router.commit("hello").await.unwrap();
    assert_eq!(router.stop().await.unwrap(), StopOutcome::Copied);
    assert_eq!(paste.copied(), vec!["hello"]);
    assert!(paste.pasted().is_empty());
    assert_eq!(addon.calls(), vec!["focus_token".to_string()]);
}

#[tokio::test]
async fn deferred_commits_whole_text_through_token() {
    let addon = FakeAddon::new(Some("t1"));
    let paste = Arc::new(FakePaste::default());
    let mut router = Router::new(
        addon.clone(),
        external_window(),
        paste.clone(),
        FakeNotify::default(),
        settings(InjectMode::Deferred),
    );

    assert_eq!(
        router.start(DictationVerb::Start).await.unwrap(),
        StartOutcome::Deferred
    );
    router.partial("ignored live preedit").await.unwrap();
    router.commit("hello").await.unwrap();
    router.commit("world").await.unwrap();
    assert_eq!(router.stop().await.unwrap(), StopOutcome::Committed);
    assert_eq!(
        addon.calls(),
        vec![
            "focus_token".to_string(),
            "commit:t1:hello world".to_string()
        ]
    );
    assert!(paste.copied().is_empty());
    assert!(paste.pasted().is_empty());
}

#[tokio::test]
async fn deferred_focus_change_copies_instead_of_committing() {
    let addon = FakeAddon::new(Some("t1"));
    let window = external_window();
    let paste = Arc::new(FakePaste::default());
    let notify = Arc::new(FakeNotify::default());
    let mut router = Router::new(
        addon.clone(),
        window.clone(),
        paste.clone(),
        notify.clone(),
        settings(InjectMode::Deferred),
    );

    router.start(DictationVerb::Start).await.unwrap();
    router.commit("hello").await.unwrap();
    window.set("win-2", "firefox");
    assert_eq!(router.stop().await.unwrap(), StopOutcome::Copied);
    assert_eq!(paste.copied(), vec!["hello"]);
    assert!(paste.pasted().is_empty());
    assert_eq!(addon.calls(), vec!["focus_token".to_string()]);
    let messages = notify.messages();
    assert_eq!(messages.len(), 1);
    assert!(messages[0].contains("focus_lost"));
    assert!(!messages[0].contains("hello"));
}

#[tokio::test]
async fn deferred_stale_token_copies_remainder_once() {
    let addon = FakeAddon::new(Some("t1"));
    let paste = Arc::new(FakePaste::default());
    let notify = Arc::new(FakeNotify::default());
    let mut router = Router::new(
        addon.clone(),
        external_window(),
        paste.clone(),
        notify.clone(),
        settings(InjectMode::Deferred),
    );

    router.start(DictationVerb::Start).await.unwrap();
    router.commit("hello").await.unwrap();
    addon.invalidate_token();
    assert_eq!(router.stop().await.unwrap(), StopOutcome::Copied);
    assert_eq!(paste.copied(), vec!["hello"]);
    assert!(paste.pasted().is_empty());
    assert_eq!(
        addon.calls(),
        vec!["focus_token".to_string(), "commit:t1:hello".to_string()]
    );
    let messages = notify.messages();
    assert_eq!(messages.len(), 1);
    assert!(messages[0].contains("focus_lost"));
    assert!(!messages[0].contains("hello"));
    // A second stop after the copied outcome does not copy again.
    assert_eq!(router.stop().await.unwrap(), StopOutcome::Nothing);
    assert_eq!(paste.copied(), vec!["hello"]);
}

#[tokio::test]
async fn auto_hold_live_false_defers_to_token_at_stop() {
    let addon = FakeAddon::new(Some("t1"));
    let paste = Arc::new(FakePaste::default());
    let mut router = Router::new(
        addon.clone(),
        external_window(),
        paste.clone(),
        FakeNotify::default(),
        InjectSettings {
            mode: InjectMode::Auto,
            live_preedit: true,
            hold_live: false,
            clipboard: ClipboardMode::Keep,
            paste_settle_ms: 0,
        },
    );

    assert_eq!(
        router.start(DictationVerb::Start).await.unwrap(),
        StartOutcome::Deferred
    );
    router.partial("no live preedit").await.unwrap();
    router.commit("hello").await.unwrap();
    assert_eq!(router.stop().await.unwrap(), StopOutcome::Committed);
    assert_eq!(
        addon.calls(),
        vec!["focus_token".to_string(), "commit:t1:hello".to_string()]
    );
    assert!(paste.copied().is_empty());
    assert!(paste.pasted().is_empty());
}

#[tokio::test]
async fn live_hold_live_false_disables_live_and_copies() {
    let addon = FakeAddon::new(Some("t1"));
    let paste = Arc::new(FakePaste::default());
    let mut router = Router::new(
        addon.clone(),
        external_window(),
        paste.clone(),
        FakeNotify::default(),
        InjectSettings {
            mode: InjectMode::Live,
            live_preedit: true,
            hold_live: false,
            clipboard: ClipboardMode::Keep,
            paste_settle_ms: 0,
        },
    );

    match router.start(DictationVerb::Start).await.unwrap() {
        StartOutcome::LiveUnavailable { status, detail } => {
            assert_eq!(status, Status::LiveDisabled);
            assert!(detail.contains("push-to-talk"));
        }
        other => panic!("expected LiveUnavailable, got {other:?}"),
    }
    router.commit("hello").await.unwrap();
    assert_eq!(router.stop().await.unwrap(), StopOutcome::Copied);
    assert_eq!(paste.copied(), vec!["hello"]);
    assert!(paste.pasted().is_empty());
    assert!(
        addon.calls().is_empty(),
        "live-disabled for a hold must not touch the addon"
    );
}

#[tokio::test]
async fn toggle_stays_live_capable_with_hold_live_false() {
    let addon = FakeAddon::new(Some("t1"));
    let paste = Arc::new(FakePaste::default());
    let mut router = Router::new(
        addon.clone(),
        external_window(),
        paste.clone(),
        FakeNotify::default(),
        InjectSettings {
            mode: InjectMode::Auto,
            live_preedit: true,
            hold_live: false,
            clipboard: ClipboardMode::Keep,
            paste_settle_ms: 0,
        },
    );

    assert_eq!(
        router.start(DictationVerb::Toggle).await.unwrap(),
        StartOutcome::Live
    );
    router.commit("hello").await.unwrap();
    assert_eq!(router.stop().await.unwrap(), StopOutcome::Committed);
    assert_eq!(
        addon.calls(),
        vec![
            "focus_token".to_string(),
            "commit:t1:hello".to_string(),
            "preedit:t1:".to_string(),
        ]
    );
    assert!(paste.copied().is_empty());
    assert!(paste.pasted().is_empty());
}

#[tokio::test]
async fn focus_change_mid_live_clears_and_copies_the_remainder() {
    let addon = FakeAddon::new(Some("t1"));
    let window = external_window();
    let paste = Arc::new(FakePaste::default());
    let notify = Arc::new(FakeNotify::default());
    let mut router = Router::new(
        addon.clone(),
        window.clone(),
        paste.clone(),
        notify.clone(),
        settings(InjectMode::Auto),
    );

    router.start(DictationVerb::Toggle).await.unwrap();
    router.commit("committed").await.unwrap();
    window.set("win-2", "firefox");
    router.commit("remainder").await.unwrap();

    assert!(paste.pasted().is_empty());
    assert_eq!(paste.copied(), vec![" remainder"]);
    let messages = notify.messages();
    assert_eq!(messages.len(), 1);
    assert!(messages[0].contains("focus_lost"));
    assert!(!messages[0].contains("remainder"));
    assert_eq!(
        addon.calls(),
        vec![
            "focus_token".to_string(),
            "commit:t1:committed".to_string(),
            "preedit:t1:".to_string(),
        ]
    );
    assert_eq!(router.stop().await.unwrap(), StopOutcome::Copied);
    assert_eq!(paste.copied(), vec![" remainder"]);
}

#[tokio::test]
async fn focus_change_before_partial_triggers_live_lost() {
    let addon = FakeAddon::new(Some("t1"));
    let window = external_window();
    let paste = Arc::new(FakePaste::default());
    let notify = Arc::new(FakeNotify::default());
    let mut router = Router::new(
        addon.clone(),
        window.clone(),
        paste.clone(),
        notify.clone(),
        settings(InjectMode::Live),
    );

    router.start(DictationVerb::Toggle).await.unwrap();
    router.partial("first").await.unwrap();
    window.set("win-2", "firefox");
    router.partial("second").await.unwrap();
    let messages = notify.messages();
    assert_eq!(messages.len(), 1);
    assert!(messages[0].contains("focus_lost"));
    assert!(!messages[0].contains("first") && !messages[0].contains("second"));
    assert!(paste.copied().is_empty());
    assert!(paste.pasted().is_empty());
    assert_eq!(router.stop().await.unwrap(), StopOutcome::Nothing);
}

#[tokio::test]
async fn commit_rejection_mid_live_copies_remainder_once() {
    let addon = FakeAddon::new(Some("t1"));
    let paste = Arc::new(FakePaste::default());
    let notify = Arc::new(FakeNotify::default());
    let mut router = Router::new(
        addon.clone(),
        external_window(),
        paste.clone(),
        notify.clone(),
        settings(InjectMode::Live),
    );

    router.start(DictationVerb::Toggle).await.unwrap();
    addon.fail_commit(AddonError::FocusLost);
    router.commit("hello").await.unwrap();
    assert_eq!(paste.copied(), vec!["hello"]);
    assert!(paste.pasted().is_empty());
    assert_eq!(router.stop().await.unwrap(), StopOutcome::Copied);
    assert_eq!(paste.copied(), vec!["hello"]);
    let messages = notify.messages();
    assert!(messages[0].contains("focus_lost"));
    assert!(!messages[0].contains("hello"));
}

#[tokio::test]
async fn preedit_error_mid_live_triggers_lost_live() {
    let addon = FakeAddon::new(Some("t1"));
    let paste = Arc::new(FakePaste::default());
    let notify = Arc::new(FakeNotify::default());
    let mut router = Router::new(
        addon.clone(),
        external_window(),
        paste.clone(),
        notify.clone(),
        settings(InjectMode::Live),
    );

    router.start(DictationVerb::Toggle).await.unwrap();
    addon.fail_preedit(AddonError::Failed("preedit rejected".to_string()));
    router.partial("hello").await.unwrap();
    assert!(paste.copied().is_empty(), "no committed remainder yet");
    assert!(paste.pasted().is_empty());
    let messages = notify.messages();
    assert_eq!(messages.len(), 1);
    assert!(messages[0].contains("commit_failed"));
    assert!(!messages[0].contains("hello"));
    assert_eq!(
        addon.calls(),
        vec![
            "focus_token".to_string(),
            "preedit:t1:hello".to_string(),
            "preedit:t1:".to_string(),
        ]
    );
    router.commit("hello").await.unwrap();
    assert_eq!(router.stop().await.unwrap(), StopOutcome::Copied);
    assert_eq!(paste.copied(), vec!["hello"]);
    assert!(paste.pasted().is_empty());
}

#[tokio::test]
async fn addon_loss_mid_live_names_status_and_copies_once() {
    let addon = FakeAddon::new(Some("t1"));
    let paste = Arc::new(FakePaste::default());
    let notify = Arc::new(FakeNotify::default());
    let mut router = Router::new(
        addon.clone(),
        external_window(),
        paste.clone(),
        notify.clone(),
        settings(InjectMode::Live),
    );

    router.start(DictationVerb::Toggle).await.unwrap();
    addon.fail_commit(AddonError::AddonMissing("no /warp_scribe".to_string()));
    router.commit("hello").await.unwrap();
    assert_eq!(paste.copied(), vec!["hello"]);
    assert!(paste.pasted().is_empty());
    let messages = notify.messages();
    assert_eq!(messages.len(), 1);
    assert!(messages[0].contains("addon_missing"));
    assert!(!messages[0].contains("hello"));
    assert_eq!(router.stop().await.unwrap(), StopOutcome::Copied);
    assert_eq!(paste.copied().len(), 1);
}

#[tokio::test]
async fn live_with_missing_addon_names_the_status() {
    let addon = FakeAddon::new(Some("t1"));
    addon.fail_focus(AddonError::AddonMissing("no /warp_scribe".to_string()));
    let paste = Arc::new(FakePaste::default());
    let mut router = Router::new(
        addon.clone(),
        external_window(),
        paste.clone(),
        FakeNotify::default(),
        settings(InjectMode::Live),
    );

    match router.start(DictationVerb::Toggle).await.unwrap() {
        StartOutcome::LiveUnavailable { status, detail } => {
            assert_eq!(status, Status::AddonMissing);
            assert!(detail.contains("no /warp_scribe"));
        }
        other => panic!("expected LiveUnavailable, got {other:?}"),
    }
    router.commit("hello").await.unwrap();
    assert_eq!(router.stop().await.unwrap(), StopOutcome::Copied);
    assert_eq!(paste.copied(), vec!["hello"]);
    assert!(paste.pasted().is_empty());
}

#[tokio::test]
async fn auto_with_missing_addon_defers_then_copies() {
    let addon = FakeAddon::new(Some("t1"));
    addon.fail_focus(AddonError::FcitxDown("no bus".to_string()));
    let paste = Arc::new(FakePaste::default());
    let mut router = Router::new(
        addon.clone(),
        external_window(),
        paste.clone(),
        FakeNotify::default(),
        settings(InjectMode::Auto),
    );

    assert_eq!(
        router.start(DictationVerb::Toggle).await.unwrap(),
        StartOutcome::Deferred
    );
    router.commit("hello").await.unwrap();
    assert_eq!(router.stop().await.unwrap(), StopOutcome::Copied);
    assert_eq!(paste.copied(), vec!["hello"]);
    assert!(paste.pasted().is_empty());
    assert_eq!(addon.calls(), vec!["focus_token".to_string()]);
}

#[tokio::test]
async fn live_unavailable_with_no_text_does_not_touch_the_clipboard() {
    let addon = FakeAddon::new(None);
    let paste = Arc::new(FakePaste::default());
    let mut router = Router::new(
        addon,
        external_window(),
        paste.clone(),
        FakeNotify::default(),
        settings(InjectMode::Live),
    );

    router.start(DictationVerb::Toggle).await.unwrap();
    assert_eq!(router.stop().await.unwrap(), StopOutcome::Nothing);
    assert!(paste.copied().is_empty());
    assert!(paste.pasted().is_empty());
}

#[tokio::test]
async fn cancel_clears_the_preedit_without_committing() {
    let addon = FakeAddon::new(Some("t1"));
    let paste = Arc::new(FakePaste::default());
    let mut router = Router::new(
        addon.clone(),
        external_window(),
        paste.clone(),
        FakeNotify::default(),
        settings(InjectMode::Live),
    );

    router.start(DictationVerb::Toggle).await.unwrap();
    router.partial("yarim").await.unwrap();
    router.cancel().await;
    assert_eq!(
        addon.calls(),
        vec![
            "focus_token".to_string(),
            "preedit:t1:yarim".to_string(),
            "preedit:t1:".to_string(),
        ]
    );
    assert!(!addon.calls().iter().any(|call| call.starts_with("commit:")));
    assert_eq!(router.stop().await.unwrap(), StopOutcome::Nothing);
    assert!(paste.copied().is_empty() && paste.pasted().is_empty());
}

#[tokio::test]
async fn abort_copies_the_remainder_without_pasting_or_notifying() {
    let addon = FakeAddon::new(Some("t1"));
    let paste = Arc::new(FakePaste::default());
    let notify = Arc::new(FakeNotify::default());
    let mut router = Router::new(
        addon.clone(),
        external_window(),
        paste.clone(),
        notify.clone(),
        settings(InjectMode::Deferred),
    );

    router.start(DictationVerb::Toggle).await.unwrap();
    router.commit("hello").await.unwrap();
    router.abort().await.unwrap();
    assert_eq!(paste.copied(), vec!["hello"]);
    assert!(paste.pasted().is_empty());
    assert!(notify.messages().is_empty());
    assert_eq!(addon.calls(), vec!["focus_token".to_string()]);
    assert_eq!(router.stop().await.unwrap(), StopOutcome::Nothing);
    assert_eq!(paste.copied(), vec!["hello"]);
}

#[tokio::test]
async fn stop_after_a_lost_live_session_does_not_copy_twice() {
    let addon = FakeAddon::new(Some("t1"));
    let window = external_window();
    let paste = Arc::new(FakePaste::default());
    let mut router = Router::new(
        addon,
        window.clone(),
        paste.clone(),
        FakeNotify::default(),
        settings(InjectMode::Live),
    );

    router.start(DictationVerb::Toggle).await.unwrap();
    router.commit("first").await.unwrap();
    window.set("win-2", "firefox");
    router.commit("second").await.unwrap();
    assert_eq!(router.stop().await.unwrap(), StopOutcome::Copied);
    assert_eq!(paste.copied(), vec![" second"]);
    assert!(paste.pasted().is_empty());
}

#[tokio::test]
async fn post_loss_commits_are_included_in_the_final_copy_on_stop() {
    let addon = FakeAddon::new(Some("t1"));
    let window = external_window();
    let paste = Arc::new(FakePaste::default());
    let notify = Arc::new(FakeNotify::default());
    let mut router = Router::new(
        addon.clone(),
        window.clone(),
        paste.clone(),
        notify.clone(),
        settings(InjectMode::Live),
    );

    router.start(DictationVerb::Toggle).await.unwrap();
    router.commit("committed").await.unwrap();
    // Focus moves away: this commit is the first uncommitted remainder, and
    // live_lost immediately copies it.
    window.set("win-2", "firefox");
    router.commit("lost").await.unwrap();
    assert_eq!(paste.copied(), vec![" lost"]);

    // Two more commits arrive after live loss; they are appended to pending.
    router.commit("after-one").await.unwrap();
    router.commit("after-two").await.unwrap();
    assert_eq!(
        router.pending(),
        " lost after-one after-two",
        "all post-loss text stays pending"
    );

    // Stop must copy the complete pending text, not only the first remainder.
    assert_eq!(router.stop().await.unwrap(), StopOutcome::Copied);
    assert_eq!(
        paste.copied(),
        vec![" lost", " lost after-one after-two"],
        "the final clipboard copy includes post-loss commits"
    );
    assert!(paste.pasted().is_empty());
    assert_eq!(
        addon.calls(),
        vec![
            "focus_token".to_string(),
            "commit:t1:committed".to_string(),
            "preedit:t1:".to_string(),
        ],
        "no post-loss text is committed to the addon and nothing is pasted"
    );
    assert!(
        notify.messages()[0].contains("focus_lost")
            && !notify.messages()[0].contains("after-one")
            && !notify.messages()[0].contains("after-two")
    );
    // A second stop does not copy again.
    assert_eq!(router.stop().await.unwrap(), StopOutcome::Nothing);
    assert_eq!(paste.copied(), vec![" lost", " lost after-one after-two"]);
}

#[tokio::test]
async fn post_loss_commit_is_included_in_the_final_copy_on_abort() {
    let addon = FakeAddon::new(Some("t1"));
    let window = external_window();
    let paste = Arc::new(FakePaste::default());
    let notify = Arc::new(FakeNotify::default());
    let mut router = Router::new(
        addon.clone(),
        window.clone(),
        paste.clone(),
        notify.clone(),
        settings(InjectMode::Live),
    );

    router.start(DictationVerb::Toggle).await.unwrap();
    window.set("win-2", "firefox");
    router.commit("lost").await.unwrap();
    assert_eq!(paste.copied(), vec!["lost"]);
    router.commit("after").await.unwrap();

    router.abort().await.unwrap();
    assert_eq!(
        paste.copied(),
        vec!["lost", "lost after"],
        "abort copies the pending text appended after live loss"
    );
    assert!(paste.pasted().is_empty());
    assert_eq!(
        addon.calls(),
        vec!["focus_token".to_string(), "preedit:t1:".to_string()]
    );
    assert!(
        notify
            .messages()
            .iter()
            .all(|message| !message.contains("after"))
    );
    assert_eq!(router.stop().await.unwrap(), StopOutcome::Nothing);
}

#[tokio::test]
async fn focus_loss_notification_never_contains_the_transcript() {
    let addon = FakeAddon::new(Some("t1"));
    let window = external_window();
    let paste = Arc::new(FakePaste::default());
    let notify = Arc::new(FakeNotify::default());
    let mut router = Router::new(
        addon,
        window.clone(),
        paste,
        notify.clone(),
        settings(InjectMode::Live),
    );

    router.start(DictationVerb::Toggle).await.unwrap();
    router.partial("kisa").await.unwrap();
    window.set("win-2", "firefox");
    router.commit("gizli metin").await.unwrap();

    let messages = notify.messages();
    assert_eq!(messages.len(), 1);
    assert!(messages[0].contains("focus_lost"));
    assert!(!messages[0].contains("gizli"));
    assert!(!messages[0].contains("kisa"));
}

#[tokio::test]
async fn own_window_at_start_is_never_injected() {
    for (mode, verb) in [
        (InjectMode::Auto, DictationVerb::Toggle),
        (InjectMode::Deferred, DictationVerb::Start),
        (InjectMode::Live, DictationVerb::Toggle),
    ] {
        let addon = FakeAddon::new(Some("t1"));
        let window = FakeWindow::new("own-1", "warp-scribe");
        let paste = Arc::new(FakePaste::default());
        let mut router = Router::new(
            addon.clone(),
            window,
            paste.clone(),
            FakeNotify::default(),
            settings(mode),
        );
        match router.start(verb).await.unwrap() {
            StartOutcome::Live => panic!("live must not start in Warp Scribe's own window"),
            StartOutcome::Deferred => {}
            StartOutcome::LiveUnavailable { status, detail } => {
                assert_eq!(status, Status::FocusLost);
                assert!(detail.contains("Warp Scribe"));
            }
        }
        router.commit("own text").await.unwrap();
        assert_eq!(router.stop().await.unwrap(), StopOutcome::Copied);
        assert_eq!(paste.copied(), vec!["own text"]);
        assert!(paste.pasted().is_empty());
        assert!(
            addon.calls().is_empty(),
            "own window must not touch the addon: {:?}",
            addon.calls()
        );
    }
}

#[tokio::test]
async fn own_window_becoming_active_mid_live_never_injected() {
    let addon = FakeAddon::new(Some("t1"));
    let window = external_window();
    let paste = Arc::new(FakePaste::default());
    let notify = Arc::new(FakeNotify::default());
    let mut router = Router::new(
        addon.clone(),
        window.clone(),
        paste.clone(),
        notify,
        settings(InjectMode::Live),
    );

    router.start(DictationVerb::Toggle).await.unwrap();
    router.commit("first").await.unwrap();
    window.set("own-1", "warp-scribe");
    router.commit("second").await.unwrap();
    assert_eq!(paste.copied(), vec![" second"]);
    assert!(paste.pasted().is_empty());
    assert_eq!(
        addon.calls(),
        vec![
            "focus_token".to_string(),
            "commit:t1:first".to_string(),
            "preedit:t1:".to_string(),
        ]
    );
    assert_eq!(router.stop().await.unwrap(), StopOutcome::Copied);
    assert_eq!(paste.copied(), vec![" second"]);
}

#[tokio::test]
async fn deferred_own_window_change_copies_instead_of_commit() {
    let addon = FakeAddon::new(Some("t1"));
    let window = external_window();
    let paste = Arc::new(FakePaste::default());
    let notify = Arc::new(FakeNotify::default());
    let mut router = Router::new(
        addon.clone(),
        window.clone(),
        paste.clone(),
        notify.clone(),
        settings(InjectMode::Deferred),
    );

    router.start(DictationVerb::Start).await.unwrap();
    router.commit("hello").await.unwrap();
    window.set("own-1", "warp-scribe");
    assert_eq!(router.stop().await.unwrap(), StopOutcome::Copied);
    assert_eq!(paste.copied(), vec!["hello"]);
    assert!(paste.pasted().is_empty());
    assert_eq!(addon.calls(), vec!["focus_token".to_string()]);
    assert!(notify.messages()[0].contains("focus_lost"));
}

#[tokio::test]
async fn window_probe_error_fails_start_with_focus_lost_status() {
    let addon = FakeAddon::new(Some("t1"));
    let paste = Arc::new(FakePaste::default());
    let mut router = Router::new(
        addon.clone(),
        FakeWindow::empty(),
        paste.clone(),
        FakeNotify::default(),
        settings(InjectMode::Auto),
    );
    let error = router.start(DictationVerb::Toggle).await.unwrap_err();
    assert_eq!(error, InjectError::NoWindow);
    assert_eq!(error.status(), Status::FocusLost);
    assert!(addon.calls().is_empty());
    assert_eq!(router.stop().await.unwrap(), StopOutcome::Nothing);
    assert!(paste.copied().is_empty() && paste.pasted().is_empty());
}

#[tokio::test]
async fn clipboard_failure_maps_to_clipboard_failed_status() {
    let addon = FakeAddon::new(None);
    let paste = Arc::new(FakePaste::default());
    paste.fail_copy(InjectError::Clipboard("wl-copy missing".to_string()));
    let mut router = Router::new(
        addon,
        external_window(),
        paste.clone(),
        FakeNotify::default(),
        settings(InjectMode::Auto),
    );
    router.start(DictationVerb::Toggle).await.unwrap();
    router.commit("hello").await.unwrap();
    let error = router.stop().await.unwrap_err();
    assert_eq!(error, InjectError::Clipboard("wl-copy missing".to_string()));
    assert_eq!(error.status(), Status::ClipboardFailed);
    assert_eq!(error.status().as_str(), "clipboard_failed");
    assert!(paste.pasted().is_empty());
}

#[test]
fn default_route_is_clipboard_only_and_paste_is_never_enabled() {
    const {
        assert!(
            !PASTE_FALLBACK_ENABLED,
            "T06: the guarded paste fallback must stay disabled"
        )
    };
    let clipboard = WaylandClipboard::new(ClipboardMode::Keep, Duration::ZERO);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let error = runtime
        .block_on(clipboard.paste_disabled("text"))
        .unwrap_err();
    assert_eq!(error.status(), Status::PasteFailed);
    assert_eq!(error.status().as_str(), "paste_failed");
}

#[tokio::test]
async fn default_paste_sink_paste_refuses_with_paste_failed() {
    // The trait's default `paste` must refuse without any synthetic key path.
    let sink = CopyOnlyPasteSink;
    let error = sink.paste("must not be pasted").await.unwrap_err();
    assert!(
        matches!(error, InjectError::Paste(_)),
        "default paste must return PasteError: {error:?}"
    );
    assert_eq!(error.status(), Status::PasteFailed);
    assert_eq!(error.status().as_str(), "paste_failed");
    assert!(error.to_string().contains("clipboard-only"));

    // WaylandClipboard inherits the same default refusal.
    let clipboard = WaylandClipboard::new(ClipboardMode::Keep, Duration::ZERO);
    let error = clipboard.paste("also refused").await.unwrap_err();
    assert!(matches!(error, InjectError::Paste(_)));
    assert_eq!(error.status(), Status::PasteFailed);
}

#[test]
fn statuses_are_named_and_distinct() {
    let all = [
        Status::AddonMissing,
        Status::FcitxDown,
        Status::FocusLost,
        Status::CommitFailed,
        Status::PasteFailed,
        Status::ClipboardFailed,
        Status::LiveDisabled,
    ];
    let names: Vec<&str> = all.iter().map(|status| status.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "addon_missing",
            "fcitx_down",
            "focus_lost",
            "commit_failed",
            "paste_failed",
            "clipboard_failed",
            "live_disabled",
        ]
    );
    let mut unique = names.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(unique.len(), names.len());

    assert_eq!(
        InjectError::from(AddonError::AddonMissing("x".into())).status(),
        Status::AddonMissing
    );
    assert_eq!(
        InjectError::from(AddonError::FcitxDown("x".into())).status(),
        Status::FcitxDown
    );
    assert_eq!(
        InjectError::from(AddonError::FocusLost).status(),
        Status::FocusLost
    );
    assert_eq!(
        InjectError::from(AddonError::Timeout(Duration::from_millis(250))).status(),
        Status::CommitFailed
    );
    assert_eq!(
        InjectError::from(AddonError::Failed("x".into())).status(),
        Status::CommitFailed
    );
    assert_eq!(InjectError::Paste("x".into()).status(), Status::PasteFailed);
    assert_eq!(
        InjectError::Clipboard("x".into()).status(),
        Status::ClipboardFailed
    );
    assert_eq!(InjectError::NoWindow.status(), Status::FocusLost);
}

#[test]
fn inject_settings_come_from_core_settings() {
    let core = warp_scribe_core::settings::Settings::default();
    let inject = InjectSettings::from(&core);
    assert_eq!(inject.mode, core.inject);
    assert_eq!(inject.live_preedit, core.live_preedit);
    assert_eq!(inject.hold_live, core.hold_live);
    assert_eq!(inject.clipboard, core.clipboard);
    assert_eq!(inject.paste_settle_ms, core.paste_settle_ms);
    assert_eq!(inject, InjectSettings::default());
}

#[test]
fn batch_mode_forces_the_deferred_end_of_take_injection_path() {
    let core = warp_scribe_core::settings::Settings {
        dictation_mode: warp_scribe_core::settings::DictationMode::Batch,
        inject: warp_scribe_core::settings::InjectMode::Live,
        ..warp_scribe_core::settings::Settings::default()
    };
    let inject = InjectSettings::from(&core);
    assert_eq!(
        inject.mode,
        warp_scribe_core::settings::InjectMode::Deferred,
        "batch has no live transcript, so even inject=live inserts once at stop"
    );
    let clipboard = warp_scribe_core::settings::Settings {
        dictation_mode: warp_scribe_core::settings::DictationMode::Batch,
        inject: warp_scribe_core::settings::InjectMode::Clipboard,
        ..warp_scribe_core::settings::Settings::default()
    };
    assert_eq!(
        InjectSettings::from(&clipboard).mode,
        warp_scribe_core::settings::InjectMode::Clipboard,
        "clipboard mode stays clipboard-only in batch mode"
    );
    let overlay = warp_scribe_core::settings::Settings {
        dictation_mode: warp_scribe_core::settings::DictationMode::Batch,
        inject: warp_scribe_core::settings::InjectMode::Overlay,
        ..warp_scribe_core::settings::Settings::default()
    };
    assert_eq!(
        InjectSettings::from(&overlay).mode,
        warp_scribe_core::settings::InjectMode::Overlay,
        "overlay mode stays copy-only in batch mode"
    );
}

#[tokio::test]
async fn overlay_mode_copies_once_without_addon_or_window_target() {
    let addon = FakeAddon::new(Some("t1"));
    let paste = Arc::new(FakePaste::default());
    let notify = Arc::new(FakeNotify::default());
    let mut router = Router::new(
        addon.clone(),
        FakeWindow::empty(),
        paste.clone(),
        notify.clone(),
        settings(InjectMode::Overlay),
    );

    assert_eq!(
        router.start(DictationVerb::Toggle).await.unwrap(),
        StartOutcome::Deferred
    );
    router.partial("volatile").await.unwrap();
    router.commit("merhaba").await.unwrap();
    router.commit("dünya").await.unwrap();
    assert_eq!(router.stop().await.unwrap(), StopOutcome::Copied);
    assert_eq!(paste.copied(), vec!["merhaba dünya"]);
    assert!(paste.pasted().is_empty());
    assert!(addon.calls().is_empty());
    assert!(notify.messages().is_empty());

    let history = router.paste_history("geçmiş").await.unwrap();
    assert!(!history.is_committed());
    assert_eq!(history.outcome.as_str(), "copied");
    assert!(
        history.message.contains("Overlay injection mode"),
        "{}",
        history.message
    );
    assert_eq!(paste.copied(), vec!["merhaba dünya", "geçmiş"]);
    assert!(addon.calls().is_empty());
}

#[tokio::test]
async fn clipboard_mode_copies_once_without_addon_or_window_target() {
    for window in [
        FakeWindow::empty(),
        FakeWindow::new("own-1", "warp-scribe"),
        external_window(),
    ] {
        let addon = FakeAddon::new(Some("t1"));
        let paste = Arc::new(FakePaste::default());
        let notify = Arc::new(FakeNotify::default());
        let mut router = Router::new(
            addon.clone(),
            window,
            paste.clone(),
            notify.clone(),
            settings(InjectMode::Clipboard),
        );

        assert_eq!(
            router.start(DictationVerb::Toggle).await.unwrap(),
            StartOutcome::Deferred
        );
        router.partial("volatile").await.unwrap();
        router.commit("merhaba").await.unwrap();
        router.commit("dünya").await.unwrap();
        assert_eq!(
            router.stop().await.unwrap(),
            StopOutcome::Copied,
            "the finished transcript is copied once at stop"
        );
        assert_eq!(paste.copied(), vec!["merhaba dünya"]);
        assert!(paste.pasted().is_empty(), "clipboard mode never pastes");
        assert!(addon.calls().is_empty(), "no addon or focus token is used");
        assert!(
            notify.messages().is_empty(),
            "there is no failure notice in clipboard mode"
        );
        assert_eq!(router.stop().await.unwrap(), StopOutcome::Nothing);
        assert_eq!(paste.copied().len(), 1, "a second stop does not re-copy");

        // Recovered retry and history re-paste also copy instead of inserting.
        assert_eq!(
            router.deliver_recovered("kurtarılan").await.unwrap(),
            StopOutcome::Copied
        );
        let history = router.paste_history("geçmiş").await.unwrap();
        assert!(!history.is_committed());
        assert_eq!(history.outcome.as_str(), "copied");
        assert!(
            history.message.contains("Clipboard injection mode"),
            "{}",
            history.message
        );
        assert_eq!(
            paste.copied(),
            vec!["merhaba dünya", "kurtarılan", "geçmiş"]
        );
        assert!(paste.pasted().is_empty());
        assert!(addon.calls().is_empty());
        assert!(notify.messages().is_empty());
    }
}

#[cfg(unix)]
mod clipboard_tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    // Tokio's process spawn forks from a multithreaded test process; a child
    // forked while another thread has a just-written fake executable open for
    // writing can briefly hold a writer fd on that inode and make the exec
    // fail with ETXTBSY. Serialize the script-based tests so no other fake
    // executable is being written while one is spawned.
    static CLIPBOARD_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    fn script(dir: &Path, name: &str, body: &str) {
        let path = dir.join(name);
        fs::write(&path, format!("#!/bin/sh\nDIR=$(dirname \"$0\")\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn calls(dir: &Path) -> Vec<String> {
        fs::read_to_string(dir.join("calls.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn install_copy(dir: &Path) {
        script(
            dir,
            "wl-copy",
            r#"printf 'wl-copy\n' >> "$DIR/calls.log"
printf 'args:%s\n' "$*" >> "$DIR/calls.log"
cat > "$DIR/wl-copy.stdin""#,
        );
    }

    fn install_paste(dir: &Path, output: Option<&str>) {
        let body = match output {
            Some(text) => format!(
                "printf 'wl-paste %s\\n' \"$*\" >> \"$DIR/calls.log\"\nprintf '%s' '{}'",
                text.replace('\'', "")
            ),
            None => "printf 'wl-paste %s\\n' \"$*\" >> \"$DIR/calls.log\"\nexit 1".to_string(),
        };
        script(dir, "wl-paste", &body);
    }

    #[tokio::test]
    async fn copy_uses_stdin_for_leading_dash_and_long_text() {
        let _guard = CLIPBOARD_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        install_copy(dir.path());
        let clipboard =
            WaylandClipboard::new(ClipboardMode::Keep, Duration::ZERO).with_bin_dir(dir.path());

        let leading_dash = "-starts with a dash";
        clipboard.copy_text(leading_dash).await.unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join("wl-copy.stdin")).unwrap(),
            leading_dash
        );

        let long = "x".repeat(40_000);
        clipboard.copy_text(&long).await.unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join("wl-copy.stdin")).unwrap(),
            long
        );
        let logged = calls(dir.path());
        assert_eq!(logged.iter().filter(|line| *line == "wl-copy").count(), 2);
        assert!(
            logged
                .iter()
                .all(|line| !line.contains("starts with a dash")),
            "text must never be passed as an argv: {logged:?}"
        );
        assert!(
            logged
                .iter()
                .filter(|line| line.starts_with("args:"))
                .all(|line| line == "args:"),
            "wl-copy gets no text argument: {logged:?}"
        );
    }

    #[tokio::test]
    async fn keep_mode_does_not_read_the_clipboard() {
        let _guard = CLIPBOARD_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        install_copy(dir.path());
        install_paste(dir.path(), Some("old text"));
        let clipboard =
            WaylandClipboard::new(ClipboardMode::Keep, Duration::ZERO).with_bin_dir(dir.path());
        assert_eq!(clipboard.previous_text().await, None);
        assert!(
            calls(dir.path())
                .iter()
                .all(|line| !line.starts_with("wl-paste")),
            "keep must not read the previous clipboard"
        );
    }

    #[tokio::test]
    async fn restore_mode_reads_text_only_and_restores_best_effort() {
        let _guard = CLIPBOARD_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        install_copy(dir.path());
        install_paste(dir.path(), Some("old text"));
        let clipboard =
            WaylandClipboard::new(ClipboardMode::Restore, Duration::ZERO).with_bin_dir(dir.path());
        assert_eq!(
            clipboard.previous_text().await,
            Some("old text".to_string())
        );
        let logged = calls(dir.path());
        assert_eq!(
            logged,
            vec!["wl-paste --no-newline --type text/plain;charset=utf-8".to_string()]
        );
        clipboard.restore_text("old text").await;
        assert_eq!(
            fs::read_to_string(dir.path().join("wl-copy.stdin")).unwrap(),
            "old text"
        );
        assert!(calls(dir.path()).iter().any(|line| line == "wl-copy"));

        // Best effort: a failing restore must not panic or report an error.
        script(dir.path(), "wl-copy", "exit 1");
        clipboard.restore_text("old text").await;
    }

    #[tokio::test]
    async fn restore_mode_leaves_non_text_clipboard_alone() {
        let _guard = CLIPBOARD_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        install_copy(dir.path());
        install_paste(dir.path(), None);
        let clipboard =
            WaylandClipboard::new(ClipboardMode::Restore, Duration::ZERO).with_bin_dir(dir.path());
        assert_eq!(clipboard.previous_text().await, None);
        assert_eq!(
            calls(dir.path()),
            vec![
                "wl-paste --no-newline --type text/plain;charset=utf-8".to_string(),
                "wl-paste --no-newline --type text/plain".to_string(),
                "wl-paste --no-newline --type text".to_string(),
            ]
        );
        assert!(
            !dir.path().join("wl-copy.stdin").exists(),
            "non-text clipboard must not be overwritten"
        );
    }

    #[tokio::test]
    async fn clipboard_copy_failure_maps_to_clipboard_failed() {
        let _guard = CLIPBOARD_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        script(dir.path(), "wl-copy", "exit 1");
        let clipboard =
            WaylandClipboard::new(ClipboardMode::Keep, Duration::ZERO).with_bin_dir(dir.path());
        let error = clipboard.copy_text("hello").await.unwrap_err();
        assert_eq!(error.status(), Status::ClipboardFailed);
        assert!(matches!(error, InjectError::Clipboard(_)));

        // A missing fake executable is isolated: the directory is the whole
        // world, so the real wl-copy is never invoked.
        let empty = tempfile::tempdir().unwrap();
        let isolated =
            WaylandClipboard::new(ClipboardMode::Keep, Duration::ZERO).with_bin_dir(empty.path());
        let error = isolated.copy_text("hello").await.unwrap_err();
        assert_eq!(error.status(), Status::ClipboardFailed);
    }

    #[tokio::test]
    async fn clipboard_from_settings_uses_policy_and_settle() {
        let _guard = CLIPBOARD_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        install_copy(dir.path());
        let settings = InjectSettings {
            clipboard: ClipboardMode::Restore,
            paste_settle_ms: 1,
            ..InjectSettings::default()
        };
        let clipboard = WaylandClipboard::from_settings(&settings).with_bin_dir(dir.path());
        clipboard.copy_text("hello").await.unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join("wl-copy.stdin")).unwrap(),
            "hello"
        );
    }
}

// ---------------------------------------------------------------------------
// T25: history paste requires a verifiable tracker; dictation token fallback
// stays unchanged when the probe cannot verify a target.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn history_paste_copies_when_the_window_probe_cannot_verify_a_target() {
    let addon = FakeAddon::new(Some("tok-1"));
    let window = external_window().without_tracker();
    let paste = Arc::new(FakePaste::default());
    let mut router = Router::new(
        addon.clone(),
        window,
        paste.clone(),
        FakeNotify::default(),
        settings(InjectMode::Auto),
    );

    let result = router.paste_history("geçmiş metin").await.unwrap();
    assert!(!result.is_committed());
    assert_eq!(result.outcome.as_str(), "copied");
    assert!(
        result.message.contains("window tracker is unavailable"),
        "{}",
        result.message
    );
    assert!(!result.message.contains("geçmiş metin"));
    assert!(
        addon.calls().is_empty(),
        "an unverifiable tracker must not even query a focus token"
    );
    assert_eq!(paste.copied(), vec!["geçmiş metin"]);
    assert!(paste.pasted().is_empty());
}

#[tokio::test]
async fn dictation_token_fallback_is_unchanged_without_a_window_tracker() {
    let addon = FakeAddon::new(Some("tok-1"));
    let window = FakeWindow::new("addon-token-only", "external").without_tracker();
    let paste = Arc::new(FakePaste::default());
    let mut router = Router::new(
        addon.clone(),
        window,
        paste.clone(),
        FakeNotify::default(),
        settings(InjectMode::Auto),
    );

    assert_eq!(
        router.start(DictationVerb::Toggle).await.unwrap(),
        StartOutcome::Live
    );
    router.partial("mer").await.unwrap();
    router.commit("merhaba").await.unwrap();
    assert_eq!(router.stop().await.unwrap(), StopOutcome::Committed);
    assert_eq!(
        addon.calls(),
        vec![
            "focus_token".to_string(),
            "preedit:tok-1:mer".to_string(),
            "commit:tok-1:merhaba".to_string(),
            "preedit:tok-1:".to_string(),
        ]
    );
    assert!(paste.copied().is_empty());
    assert!(paste.pasted().is_empty());
}

#[tokio::test]
async fn verified_history_paste_still_commits_once_with_a_tracker() {
    let addon = FakeAddon::new(Some("fresh-token"));
    let window = external_window();
    assert!(window.can_verify_target());
    let paste = Arc::new(FakePaste::default());
    let mut router = Router::new(
        addon.clone(),
        window,
        paste.clone(),
        FakeNotify::default(),
        settings(InjectMode::Auto),
    );
    let result = router.paste_history("tam metin").await.unwrap();
    assert!(result.is_committed());
    assert_eq!(result.outcome.as_str(), "committed");
    assert_eq!(
        addon.calls(),
        vec![
            "focus_token".to_string(),
            "commit:fresh-token:tam metin".to_string()
        ]
    );
    assert!(paste.copied().is_empty());
}
