//! T34/T25: target-verified history re-paste helper and History::remove.
//! All tests use scripted addon/window/clipboard fakes and a scratch history
//! file; no live fcitx5, compositor, clipboard, app or transcript is touched.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use warp_scribe_core::door::{Request, Response};
use warp_scribe_core::fcitx::{AddonClient, AddonError, AddonFuture};
use warp_scribe_core::history::{Entry, History, now_ms};
use warp_scribe_core::inject::{
    HistoryPasteOutcome, InjectError, InjectSettings, Notifier, PasteSink, Router, Window,
    WindowProbe,
};

struct FakeAddon {
    token: Mutex<Result<String, AddonError>>,
    commit_error: Mutex<Option<AddonError>>,
    calls: Mutex<Vec<String>>,
}

impl FakeAddon {
    fn new(token: Result<String, AddonError>, commit_error: Option<AddonError>) -> Arc<Self> {
        Arc::new(Self {
            token: Mutex::new(token),
            commit_error: Mutex::new(commit_error),
            calls: Mutex::new(Vec::new()),
        })
    }

    fn calls(&self) -> Vec<String> {
        self.calls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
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
            self.token
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        })
    }

    fn set_preedit_for<'a>(
        &'a self,
        _token: &'a str,
        _text: &'a str,
    ) -> AddonFuture<'a, Result<(), AddonError>> {
        Box::pin(async move {
            self.record("preedit".to_string());
            Ok(())
        })
    }

    fn commit_string_for<'a>(
        &'a self,
        token: &'a str,
        text: &'a str,
    ) -> AddonFuture<'a, Result<(), AddonError>> {
        let call = format!("commit:{token}:{text}");
        Box::pin(async move {
            self.record(call);
            if let Some(error) = self
                .commit_error
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
            {
                return Err(error);
            }
            Ok(())
        })
    }

    fn probe(&self) -> AddonFuture<'_, Result<(), AddonError>> {
        Box::pin(async { Ok(()) })
    }
}

enum WindowReply {
    Window(Window),
    Empty,
    Error,
}

struct FakeWindow {
    replies: Mutex<VecDeque<WindowReply>>,
    can_verify: std::sync::atomic::AtomicBool,
}

impl FakeWindow {
    fn new(replies: Vec<WindowReply>) -> Arc<Self> {
        Self::with_verifiable(replies, true)
    }

    fn with_verifiable(replies: Vec<WindowReply>, can_verify: bool) -> Arc<Self> {
        Arc::new(Self {
            replies: Mutex::new(replies.into()),
            can_verify: std::sync::atomic::AtomicBool::new(can_verify),
        })
    }
}

impl WindowProbe for FakeWindow {
    async fn active(&self) -> Result<Window, InjectError> {
        let reply = self
            .replies
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .pop_front();
        match reply {
            Some(WindowReply::Window(window)) => Ok(window),
            Some(WindowReply::Empty) | None => Err(InjectError::NoWindow),
            Some(WindowReply::Error) => Err(InjectError::NoWindow),
        }
    }

    fn can_verify_target(&self) -> bool {
        self.can_verify.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[derive(Default)]
struct FakePaste {
    copied: Mutex<Vec<String>>,
    pasted: Mutex<Vec<String>>,
    copy_error: Mutex<Option<InjectError>>,
}

impl FakePaste {
    fn with_copy_error(error: InjectError) -> Arc<Self> {
        Arc::new(Self {
            copied: Mutex::new(Vec::new()),
            pasted: Mutex::new(Vec::new()),
            copy_error: Mutex::new(Some(error)),
        })
    }

    fn copied(&self) -> Vec<String> {
        self.copied
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn pasted(&self) -> Vec<String> {
        self.pasted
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
            .push(text.to_string());
        Ok(())
    }

    async fn paste(&self, text: &str) -> Result<(), InjectError> {
        self.pasted
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(text.to_string());
        Ok(())
    }
}

struct FakeNotify;

impl Notifier for FakeNotify {
    fn notify(&self, _message: &str) {}
}

fn build_router(
    addon: Arc<FakeAddon>,
    window: Arc<FakeWindow>,
    paste: Arc<FakePaste>,
) -> Router<Arc<FakeAddon>, Arc<FakeWindow>, Arc<FakePaste>, Arc<FakeNotify>> {
    Router::new(
        addon,
        window,
        paste,
        Arc::new(FakeNotify),
        InjectSettings::default(),
    )
}

fn external(address: &str) -> WindowReply {
    WindowReply::Window(Window::new(address, "Alacritty"))
}

fn own() -> WindowReply {
    WindowReply::Window(Window::new("own", "warp-scribe"))
}

#[tokio::test]
async fn paste_history_commits_once_when_external_target_and_fresh_token_are_confirmed() {
    let addon = FakeAddon::new(Ok("fresh-token".to_string()), None);
    let window = FakeWindow::new(vec![external("win-1"), external("win-1")]);
    let paste = Arc::new(FakePaste::default());
    let mut router = build_router(addon.clone(), window, paste.clone());

    let result = router.paste_history("merhaba dünya").await.unwrap();

    assert_eq!(result.outcome, HistoryPasteOutcome::Committed { chars: 13 });
    assert_eq!(result.outcome.as_str(), "committed");
    assert!(result.is_committed());
    assert_eq!(result.message, "Pasted 13 characters.");
    assert_eq!(result.line(), result.message);
    assert_eq!(
        addon.calls(),
        vec![
            "focus_token".to_string(),
            "commit:fresh-token:merhaba dünya".to_string()
        ],
        "one token fetch and exactly one commit"
    );
    assert!(paste.copied().is_empty(), "no clipboard copy on commit");
    assert!(paste.pasted().is_empty(), "no synthetic paste port call");
    assert!(!result.message.contains("merhaba"));
}

#[tokio::test]
async fn paste_history_copies_for_own_window_or_missing_tracker() {
    // Own window: never calls the addon, copies once with a clear reason.
    let addon = FakeAddon::new(Ok("tok".to_string()), None);
    let window = FakeWindow::new(vec![own()]);
    let paste = Arc::new(FakePaste::default());
    let mut router = build_router(addon.clone(), window, paste.clone());
    let result = router.paste_history("gizli metin").await.unwrap();
    assert_eq!(
        result.outcome,
        HistoryPasteOutcome::Copied {
            reason: "Warp Scribe is focused".to_string()
        }
    );
    assert_eq!(result.outcome.as_str(), "copied");
    assert!(!result.is_committed());
    assert_eq!(
        result.message,
        "Copied to clipboard instead: Warp Scribe is focused."
    );
    assert!(!result.message.contains("gizli"));
    assert!(
        addon.calls().is_empty(),
        "own window never queries the addon"
    );
    assert_eq!(paste.copied(), vec!["gizli metin".to_string()]);
    assert!(paste.pasted().is_empty());

    // Missing tracker / no active window: also copies and never inserts.
    let addon = FakeAddon::new(Ok("tok".to_string()), None);
    let window = FakeWindow::new(vec![WindowReply::Error]);
    let paste = Arc::new(FakePaste::default());
    let mut router = build_router(addon.clone(), window, paste.clone());
    let result = router.paste_history("metin").await.unwrap();
    assert_eq!(
        result.outcome,
        HistoryPasteOutcome::Copied {
            reason: "no external target could be confirmed".to_string()
        }
    );
    assert!(addon.calls().is_empty());
    assert_eq!(paste.copied(), vec!["metin".to_string()]);
    assert!(paste.pasted().is_empty());

    let addon = FakeAddon::new(Ok("tok".to_string()), None);
    let window = FakeWindow::new(vec![WindowReply::Empty]);
    let paste = Arc::new(FakePaste::default());
    let mut router = build_router(addon, window, paste.clone());
    let result = router.paste_history("metin").await.unwrap();
    assert_eq!(result.outcome.as_str(), "copied");
    assert!(paste.pasted().is_empty());
}

#[tokio::test]
async fn paste_history_copies_when_the_probe_cannot_verify_a_target() {
    let addon = FakeAddon::new(Ok("tok".to_string()), None);
    let window = FakeWindow::with_verifiable(vec![external("win-1")], false);
    let paste = Arc::new(FakePaste::default());
    let mut router = build_router(addon.clone(), window, paste.clone());

    let result = router.paste_history("metin").await.unwrap();
    assert_eq!(
        result.outcome,
        HistoryPasteOutcome::Copied {
            reason: "the window tracker is unavailable".to_string()
        }
    );
    assert_eq!(
        result.message,
        "Copied to clipboard instead: the window tracker is unavailable."
    );
    assert!(!result.is_committed());
    assert!(
        addon.calls().is_empty(),
        "no focus token or commit is attempted without a tracker"
    );
    assert_eq!(paste.copied(), vec!["metin".to_string()]);
    assert!(paste.pasted().is_empty());
}

#[tokio::test]
async fn paste_history_copies_when_the_focus_token_is_missing_or_the_addon_is_down() {
    let addon = FakeAddon::new(Ok(String::new()), None);
    let window = FakeWindow::new(vec![external("win-1")]);
    let paste = Arc::new(FakePaste::default());
    let mut router = build_router(addon.clone(), window, paste.clone());
    let result = router.paste_history("metin").await.unwrap();
    assert_eq!(
        result.outcome,
        HistoryPasteOutcome::Copied {
            reason: "no focused text input".to_string()
        }
    );
    assert_eq!(addon.calls(), vec!["focus_token".to_string()]);
    assert_eq!(paste.copied(), vec!["metin".to_string()]);

    let addon = FakeAddon::new(
        Err(AddonError::FcitxDown("no session bus".to_string())),
        None,
    );
    let window = FakeWindow::new(vec![external("win-1")]);
    let paste = Arc::new(FakePaste::default());
    let mut router = build_router(addon.clone(), window, paste.clone());
    let result = router.paste_history("metin").await.unwrap();
    assert_eq!(
        result.outcome,
        HistoryPasteOutcome::Copied {
            reason: "the focus token is unavailable (fcitx5_down)".to_string()
        }
    );
    assert!(result.message.contains("Copied to clipboard instead"));
    assert_eq!(addon.calls(), vec!["focus_token".to_string()]);
    assert!(paste.pasted().is_empty());
}

#[tokio::test]
async fn paste_history_copies_when_the_target_changes_before_the_commit() {
    let addon = FakeAddon::new(Ok("tok".to_string()), None);
    let window = FakeWindow::new(vec![external("win-1"), external("win-2")]);
    let paste = Arc::new(FakePaste::default());
    let mut router = build_router(addon.clone(), window, paste.clone());

    let result = router.paste_history("metin").await.unwrap();

    assert_eq!(
        result.outcome,
        HistoryPasteOutcome::Copied {
            reason: "focus changed".to_string()
        }
    );
    assert_eq!(
        addon.calls(),
        vec!["focus_token".to_string()],
        "must not commit after the target changed"
    );
    assert_eq!(paste.copied(), vec!["metin".to_string()]);
    assert!(paste.pasted().is_empty());
}

#[tokio::test]
async fn paste_history_copies_once_when_the_commit_is_refused_and_never_retries() {
    for (error, expected_reason) in [
        (AddonError::FocusLost, "focus changed".to_string()),
        (
            AddonError::Timeout(Duration::from_millis(500)),
            "insertion failed (timeout)".to_string(),
        ),
        (
            AddonError::Failed("call failed".to_string()),
            "insertion failed (failed)".to_string(),
        ),
    ] {
        let addon = FakeAddon::new(Ok("tok".to_string()), Some(error));
        let window = FakeWindow::new(vec![external("win-1"), external("win-1")]);
        let paste = Arc::new(FakePaste::default());
        let mut router = build_router(addon.clone(), window, paste.clone());

        let result = router.paste_history("metin").await.unwrap();

        assert_eq!(
            result.outcome,
            HistoryPasteOutcome::Copied {
                reason: expected_reason.clone()
            }
        );
        assert_eq!(
            result.message,
            format!("Copied to clipboard instead: {expected_reason}.")
        );
        assert_eq!(
            addon.calls(),
            vec!["focus_token".to_string(), "commit:tok:metin".to_string()],
            "one commit attempt only; no retry"
        );
        assert_eq!(paste.copied(), vec!["metin".to_string()]);
        assert!(paste.pasted().is_empty());
        assert!(!result.message.contains("metin"));
    }
}

#[tokio::test]
async fn paste_history_clipboard_failure_is_an_error_and_does_not_retry_insertion() {
    let addon = FakeAddon::new(Ok("tok".to_string()), Some(AddonError::FocusLost));
    let window = FakeWindow::new(vec![external("win-1"), external("win-1")]);
    let paste = FakePaste::with_copy_error(InjectError::Clipboard("wl-copy exited 1".to_string()));
    let mut router = build_router(addon.clone(), window, paste.clone());

    let error = router.paste_history("metin").await.unwrap_err();

    assert_eq!(
        error,
        InjectError::Clipboard("wl-copy exited 1".to_string())
    );
    assert!(!error.to_string().contains("metin"));
    assert_eq!(
        addon.calls(),
        vec!["focus_token".to_string(), "commit:tok:metin".to_string()],
        "no second insertion attempt after the clipboard failure"
    );
    assert!(paste.pasted().is_empty());
}

#[tokio::test]
async fn paste_history_refuses_empty_text() {
    let addon = FakeAddon::new(Ok("tok".to_string()), None);
    let window = FakeWindow::new(vec![external("win-1"), external("win-1")]);
    let paste = Arc::new(FakePaste::default());
    let mut router = build_router(addon.clone(), window, paste.clone());

    let error = router.paste_history("   ").await.unwrap_err();

    assert!(error.to_string().contains("no text to paste"));
    assert!(addon.calls().is_empty());
    assert!(paste.copied().is_empty());
    assert!(paste.pasted().is_empty());
}

// ---------------------------------------------------------------------------
// History::remove (T25 Delete row helper)
// ---------------------------------------------------------------------------

fn entry(id: &str, text: &str, ended_at: u64) -> Entry {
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

#[test]
fn history_remove_deletes_one_entry_and_reports_missing_ids() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.json");
    let (mut history, warnings) = History::open(&path);
    assert!(warnings.is_empty());
    history
        .append(entry("a", "birinci", now_ms() - 2_000))
        .unwrap();
    history
        .append(entry("b", "ikinci", now_ms() - 1_000))
        .unwrap();
    history.append(entry("c", "ucuncu", now_ms())).unwrap();
    assert_eq!(history.len(), 3);

    // Missing id is a no-op: no write, file stays byte-identical.
    let before = std::fs::read(&path).unwrap();
    assert!(!history.remove("missing").unwrap());
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert_eq!(history.len(), 3);

    // Removing an older entry is persisted atomically and reloads correctly.
    assert!(history.remove("b").unwrap());
    assert_eq!(history.len(), 2);
    assert!(history.entries().iter().all(|entry| entry.id != "b"));
    let (reloaded, warnings) = History::open(&path);
    assert!(warnings.is_empty());
    assert_eq!(
        reloaded
            .entries()
            .iter()
            .map(|entry| entry.id.as_str())
            .collect::<Vec<_>>(),
        vec!["a", "c"]
    );
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("birinci"));
    assert!(text.contains("ucuncu"));
    assert!(!text.contains("ikinci"));

    // The newest entry (the UI's default id) is removable too.
    assert!(history.remove("c").unwrap());
    assert!(history.remove("c").unwrap() == false);
    let (reloaded, _) = History::open(&path);
    assert_eq!(reloaded.len(), 1);
    assert_eq!(reloaded.entries()[0].id, "a");
}

#[test]
fn history_remove_from_an_empty_or_missing_file_succeeds_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.json");
    let (mut history, warnings) = History::open(&path);
    assert!(warnings.is_empty());
    assert!(!history.remove("nope").unwrap());
    assert!(!path.exists(), "a failed remove must not create the file");
}

#[test]
fn history_commands_use_explicit_wire_payloads_for_cli_and_ui() {
    // paste-last: optional id; no confirm field on the wire.
    let newest = serde_json::to_value(Request::paste_last("tok", None)).unwrap();
    assert_eq!(newest["command"], "paste_last");
    assert!(newest.get("id").is_none());
    assert!(newest.get("confirm").is_none());

    let selected = serde_json::to_value(Request::paste_last("tok", Some("entry-old"))).unwrap();
    assert_eq!(selected["command"], "paste_last");
    assert_eq!(selected["id"], "entry-old");
    assert!(selected.get("confirm").is_none());

    // history clear: confirm false is omitted (the count-only request), true
    // is explicit.
    let count = serde_json::to_value(Request::history_clear("tok", false)).unwrap();
    assert_eq!(count["command"], "history_clear");
    assert!(count.get("confirm").is_none());
    let clear = serde_json::to_value(Request::history_clear("tok", true)).unwrap();
    assert_eq!(clear["command"], "history_clear");
    assert_eq!(clear["confirm"], true);
    assert!(clear.get("id").is_none());

    // Response carries the machine-readable count/outcome fields for T25.
    let count_response = Response::pong().with_history_entries(7);
    let value = serde_json::to_value(&count_response).unwrap();
    assert_eq!(value["history_entries"], 7);
    assert!(value.get("paste_outcome").is_none());
    let pasted = Response::pong()
        .with_note("Pasted 13 characters.")
        .with_paste_outcome("committed");
    let value = serde_json::to_value(&pasted).unwrap();
    assert_eq!(value["paste_outcome"], "committed");
    assert_eq!(value["note"], "Pasted 13 characters.");
    let copied = Response::pong().with_paste_outcome("copied");
    let value = serde_json::to_value(&copied).unwrap();
    assert_eq!(value["paste_outcome"], "copied");
}
