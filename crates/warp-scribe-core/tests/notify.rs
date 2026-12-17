//! T28 generic desktop failure notifications: fake backend and fake notify-send
//! program only (never a real notification daemon).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use warp_scribe_core::inject::Notifier as InjectNotifier;
use warp_scribe_core::notify::{
    Backend, InjectionNotifier, NOTICE_SUMMARY, Outcome, RETRY_ACTION_ID, Request, SystemNotifier,
    show_failure,
};

#[derive(Clone)]
struct FakeNotifier {
    supported: Arc<AtomicBool>,
    requests: Arc<Mutex<Vec<Request>>>,
    outcome: Arc<Mutex<Result<Outcome, String>>>,
}

impl FakeNotifier {
    fn new(supported: bool, outcome: Result<Outcome, String>) -> Self {
        Self {
            supported: Arc::new(AtomicBool::new(supported)),
            requests: Arc::new(Mutex::new(Vec::new())),
            outcome: Arc::new(Mutex::new(outcome)),
        }
    }

    fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }
}

impl Backend for FakeNotifier {
    fn actions_supported<'a>(&'a self) -> warp_scribe_core::notify::NotifyFuture<'a, bool> {
        let supported = self.supported.load(Ordering::SeqCst);
        Box::pin(async move { supported })
    }

    fn notify<'a>(
        &'a self,
        request: &'a Request,
    ) -> warp_scribe_core::notify::NotifyFuture<
        'a,
        Result<Outcome, warp_scribe_core::notify::NotifyError>,
    > {
        let requests = self.requests.clone();
        let outcome = self.outcome.lock().unwrap().clone();
        let request = request.clone();
        Box::pin(async move {
            requests.lock().unwrap().push(request);
            outcome.map_err(warp_scribe_core::notify::NotifyError::Failed)
        })
    }
}

#[tokio::test]
async fn supported_backend_gets_retry_action_and_routes_the_choice() {
    let backend = FakeNotifier::new(true, Ok(Outcome::Action(RETRY_ACTION_ID.to_string())));
    let mut selected = Vec::new();
    let outcome = show_failure(
        &backend,
        "cannot reach ElevenLabs: no transcript here",
        |id| {
            selected.push(id.to_string());
        },
    )
    .await
    .unwrap();
    assert_eq!(outcome, Outcome::Action("retry".to_string()));
    assert_eq!(selected, vec!["retry"]);
    let requests = backend.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].summary, "Dictation failed");
    assert_eq!(requests[0].app_name, "Warp Scribe");
    assert_eq!(requests[0].actions.len(), 1);
    assert_eq!(requests[0].actions[0].id, "retry");
    assert_eq!(requests[0].actions[0].label, "Retry");
    // The body is the bounded error sentence; no extra state is added.
    assert!(requests[0].body.contains("cannot reach ElevenLabs"));
    assert!(!format!("{:?}", requests[0]).contains("cannot reach ElevenLabs"));
}

#[tokio::test]
async fn unsupported_actions_use_the_plain_fallback() {
    let backend = FakeNotifier::new(false, Ok(Outcome::Dismissed));
    let mut selected = Vec::new();
    let outcome = show_failure(&backend, "server error", |id| selected.push(id.to_string()))
        .await
        .unwrap();
    assert_eq!(outcome, Outcome::Dismissed);
    assert!(selected.is_empty());
    let requests = backend.requests();
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0].actions.is_empty(),
        "an unsupported server must get a plain notification"
    );
    assert_eq!(requests[0].summary, "Dictation failed");
    assert_eq!(requests[0].body, "server error");
}

#[tokio::test]
async fn backend_failures_do_not_panic_or_route_an_action() {
    let backend = FakeNotifier::new(true, Err("daemon unavailable".to_string()));
    let mut selected = Vec::new();
    let error = show_failure(&backend, "auth failed", |id| selected.push(id.to_string()))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("daemon unavailable"));
    assert!(selected.is_empty());
}

#[tokio::test]
async fn empty_and_long_errors_are_bounded_one_line_bodies() {
    let backend = FakeNotifier::new(false, Ok(Outcome::Dismissed));
    show_failure(&backend, " \n\t ", |_| {}).await.unwrap();
    let long = "x".repeat(500);
    show_failure(&backend, &long, |_| {}).await.unwrap();
    let requests = backend.requests();
    assert_eq!(requests[0].body, "The session ended with an error.");
    assert_eq!(requests[1].body.chars().count(), 301);
    assert!(requests[1].body.ends_with('…'));
}

#[cfg(unix)]
fn script(dir: &std::path::Path, name: &str, body: &str) -> std::path::PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\nset -eu\n{body}\n")).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[cfg(unix)]
fn quoted(path: &std::path::Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"))
}

#[cfg(unix)]
#[tokio::test]
async fn system_notifier_action_success_returns_the_selected_action() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("notify.log");
    let program = script(
        dir.path(),
        "notify-send",
        &format!(
            "if [ \"$1\" = \"--help\" ]; then echo '  -A, --action=[NAME=]Text'; exit 0; fi\n\
             printf '%s\\n' \"$*\" >> {}\n\
             printf 'retry\\n'",
            quoted(&log)
        ),
    );
    let notifier = SystemNotifier::with_program(&program);
    assert!(notifier.actions_supported().await);
    let request = Request::failure("network failed", true);
    assert_eq!(
        notifier.notify(&request).await.unwrap(),
        Outcome::Action("retry".to_string())
    );
    let logged = std::fs::read_to_string(&log).unwrap();
    assert!(logged.contains("--app-name Warp Scribe"), "{logged}");
    assert!(logged.contains("--action=retry=Retry"), "{logged}");
    assert!(logged.contains("Dictation failed"), "{logged}");
    assert!(logged.contains("network failed"), "{logged}");
}

#[cfg(unix)]
#[tokio::test]
async fn system_notifier_falls_back_to_plain_when_action_mode_fails() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("notify.log");
    let program = script(
        dir.path(),
        "notify-send",
        &format!(
            "if [ \"$1\" = \"--help\" ]; then echo '--action'; exit 0; fi\n\
             printf '%s\\n' \"$*\" >> {}\n\
             case \"$*\" in\n\
               *--action*) exit 1 ;;\n\
               *) exit 0 ;;\n\
             esac",
            quoted(&log)
        ),
    );
    let notifier = SystemNotifier::with_program(&program);
    let request = Request::failure("network failed", true);
    assert_eq!(notifier.notify(&request).await.unwrap(), Outcome::Dismissed);
    let logged = std::fs::read_to_string(&log).unwrap();
    assert_eq!(logged.lines().count(), 2, "{logged}");
    assert!(logged.lines().next().unwrap().contains("--action"));
    assert!(!logged.lines().nth(1).unwrap().contains("--action"));
    assert!(logged.lines().nth(1).unwrap().contains("network failed"));
}

#[cfg(unix)]
#[tokio::test]
async fn system_notifier_missing_program_is_unavailable_not_a_crash() {
    let notifier = SystemNotifier::with_program("/nonexistent/notify-send");
    assert!(!notifier.actions_supported().await);
    let request = Request::failure("network failed", false);
    let error = notifier.notify(&request).await.unwrap_err();
    assert!(matches!(
        error,
        warp_scribe_core::notify::NotifyError::Unavailable(_)
    ));
}

#[cfg(windows)]
#[tokio::test]
async fn windows_system_notifier_never_advertises_retry_actions() {
    // Only the capability probe is exercised here; no toast is displayed.
    let notifier = SystemNotifier::new();
    assert!(!notifier.actions_supported().await);
}

#[derive(Clone)]
struct BlockingNotifier {
    requests: Arc<Mutex<Vec<Request>>>,
    release: Arc<tokio::sync::Notify>,
    fail: Arc<AtomicBool>,
}

impl Backend for BlockingNotifier {
    fn actions_supported<'a>(&'a self) -> warp_scribe_core::notify::NotifyFuture<'a, bool> {
        Box::pin(async { false })
    }

    fn notify<'a>(
        &'a self,
        request: &'a Request,
    ) -> warp_scribe_core::notify::NotifyFuture<
        'a,
        Result<Outcome, warp_scribe_core::notify::NotifyError>,
    > {
        let requests = self.requests.clone();
        let release = self.release.clone();
        let fail = self.fail.load(Ordering::SeqCst);
        let request = request.clone();
        Box::pin(async move {
            requests.lock().unwrap().push(request);
            release.notified().await;
            if fail {
                Err(warp_scribe_core::notify::NotifyError::Failed(
                    "daemon unavailable".to_string(),
                ))
            } else {
                Ok(Outcome::Dismissed)
            }
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn injection_notifier_is_plain_background_and_non_fatal() {
    let backend = BlockingNotifier {
        requests: Arc::new(Mutex::new(Vec::new())),
        release: Arc::new(tokio::sync::Notify::new()),
        fail: Arc::new(AtomicBool::new(false)),
    };
    let notifier = InjectionNotifier::new(Arc::new(backend.clone()));
    let started = std::time::Instant::now();
    notifier.notify("Focus changed (focus_lost); transcript copied instead of inserted");
    assert!(
        started.elapsed() < Duration::from_millis(100),
        "notify must not wait for the notification backend"
    );
    // The request arrives in the background even while the backend is blocked.
    for _ in 0..100 {
        if !backend.requests.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let requests = backend.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.summary, NOTICE_SUMMARY);
    assert_eq!(request.app_name, "Warp Scribe");
    assert!(
        request.actions.is_empty(),
        "copy notices must have no Retry action"
    );
    assert!(request.body.contains("Focus changed"));
    assert!(!request.body.contains("fixture-secret-key"));
    assert!(!request.body.contains("transcript text"));
    assert!(!format!("{request:?}").contains("Focus changed"));
    backend.release.notify_waiters();
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(backend.requests.lock().unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn injection_notifier_ignores_backend_failure_and_sanitizes_message() {
    let backend = BlockingNotifier {
        requests: Arc::new(Mutex::new(Vec::new())),
        release: Arc::new(tokio::sync::Notify::new()),
        fail: Arc::new(AtomicBool::new(true)),
    };
    backend.release.notify_waiters();
    let notifier = InjectionNotifier::new(Arc::new(backend.clone()));
    let long = format!("Live typing stopped (addon_missing): {}", "x".repeat(500));
    notifier.notify(&long);
    notifier.notify("second notice");
    for _ in 0..100 {
        if backend.requests.lock().unwrap().len() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let requests = backend.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].body.chars().count(), 301);
    assert!(requests[0].body.ends_with('…'));
    assert!(requests.iter().all(|request| request.actions.is_empty()));
    // The notifier stays usable after the backend fails (no panic/no poison).
    notifier.notify("third notice");
    for _ in 0..100 {
        if backend.requests.lock().unwrap().len() >= 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(backend.requests.lock().unwrap().len(), 3);
}
