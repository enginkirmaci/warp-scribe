//! T15: the real zbus addon client against a peer-to-peer fake service.
//!
//! The test owns both ends of a Unix socket pair, so it exercises the proxy,
//! method names, checked methods and error mapping without the user's session
//! bus, fcitx5 or the old `/scribe` addon. The old object is served alongside
//! the new one to prove the client never touches it.

use std::sync::Arc;
#[cfg(target_os = "linux")]
use std::sync::Mutex;
#[cfg(target_os = "linux")]
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(target_os = "linux")]
use std::time::Duration;

#[cfg(target_os = "linux")]
use warp_scribe_core::fcitx::ZbusAddonClient;
use warp_scribe_core::fcitx::{
    ADDON_INTERFACE, ADDON_OBJECT, AddonClient, AddonError, AddonFuture, OLD_ADDON_INTERFACE,
    OLD_ADDON_OBJECT,
};

#[cfg(target_os = "linux")]
#[derive(Clone, Default)]
struct FakeAddon {
    calls: Arc<Mutex<Vec<String>>>,
    token: Arc<Mutex<String>>,
    focused: Arc<AtomicBool>,
    delay_ms: Arc<AtomicU64>,
    fail: Arc<AtomicBool>,
}

#[cfg(target_os = "linux")]
impl FakeAddon {
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn set_token(&self, token: &str) {
        *self.token.lock().unwrap() = token.to_string();
    }

    fn set_focused(&self, focused: bool) {
        self.focused.store(focused, Ordering::SeqCst);
    }

    fn set_delay_ms(&self, delay_ms: u64) {
        self.delay_ms.store(delay_ms, Ordering::SeqCst);
    }

    fn set_fail(&self, fail: bool) {
        self.fail.store(fail, Ordering::SeqCst);
    }

    fn record(&self, call: String) {
        self.calls.lock().unwrap().push(call);
    }

    async fn delay(&self) {
        let delay = self.delay_ms.load(Ordering::SeqCst);
        if delay > 0 {
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
    }

    fn accepts(&self, token: &str) -> bool {
        self.focused.load(Ordering::SeqCst) && self.token.lock().unwrap().as_str() == token
    }
}

#[cfg(target_os = "linux")]
#[zbus::interface(name = "io.github.enginkirmaci.WarpScribe1")]
impl FakeAddon {
    #[zbus(name = "GetFocusToken")]
    async fn get_focus_token(&self) -> zbus::fdo::Result<String> {
        self.record("token".to_string());
        self.delay().await;
        if self.fail.load(Ordering::SeqCst) {
            return Err(zbus::fdo::Error::Failed("backend failure".into()));
        }
        if self.focused.load(Ordering::SeqCst) {
            Ok(self.token.lock().unwrap().clone())
        } else {
            Ok(String::new())
        }
    }

    #[zbus(name = "SetPreeditFor")]
    async fn set_preedit_for(&self, token: String, text: String) -> zbus::fdo::Result<bool> {
        self.record(format!("preedit:{token}:{text}"));
        self.delay().await;
        if self.fail.load(Ordering::SeqCst) {
            return Err(zbus::fdo::Error::Failed("backend failure".into()));
        }
        Ok(self.accepts(&token))
    }

    #[zbus(name = "CommitStringFor")]
    async fn commit_string_for(&self, token: String, text: String) -> zbus::fdo::Result<bool> {
        self.record(format!("commit:{token}:{text}"));
        self.delay().await;
        if self.fail.load(Ordering::SeqCst) {
            return Err(zbus::fdo::Error::Failed("backend failure".into()));
        }
        Ok(self.accepts(&token))
    }
}

#[cfg(target_os = "linux")]
#[derive(Clone, Default)]
struct FakeOldAddon {
    calls: Arc<Mutex<Vec<String>>>,
}

#[cfg(target_os = "linux")]
impl FakeOldAddon {
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

#[cfg(target_os = "linux")]
#[zbus::interface(name = "io.github.omarchy.Scribe1")]
impl FakeOldAddon {
    #[zbus(name = "CommitString")]
    fn commit_string(&self, text: String) -> bool {
        self.calls.lock().unwrap().push(format!("commit:{text}"));
        true
    }

    #[zbus(name = "SetPreedit")]
    fn set_preedit(&self, text: String) -> bool {
        self.calls.lock().unwrap().push(format!("preedit:{text}"));
        true
    }
}

#[cfg(target_os = "linux")]
#[zbus::proxy(
    interface = "io.github.omarchy.Scribe1",
    default_service = "org.fcitx.Fcitx5",
    default_path = "/scribe"
)]
trait OldScribe {
    #[zbus(name = "CommitString")]
    fn commit_string(&self, text: &str) -> zbus::Result<bool>;
}

#[cfg(target_os = "linux")]
struct FakeBus {
    client: ZbusAddonClient,
    connection: zbus::Connection,
    fake: FakeAddon,
    old: FakeOldAddon,
    server: zbus::Connection,
}

/// Build a connected pair. `object` is where the new fake exports its
/// interface; `None` exports it elsewhere so `/warp_scribe` is missing. The
/// old `/scribe` object is always served alongside.
#[cfg(target_os = "linux")]
async fn fake_bus(object: Option<&str>) -> FakeBus {
    let fake = FakeAddon::default();
    let old = FakeOldAddon::default();
    let (server_stream, client_stream) = tokio::net::UnixStream::pair().unwrap();

    let mut server_builder = zbus::connection::Builder::unix_stream(server_stream)
        .server(zbus::Guid::generate())
        .unwrap()
        .p2p();
    if let Some(path) = object {
        server_builder = server_builder.serve_at(path, fake.clone()).unwrap();
    }
    // The old object is always present and must stay untouched.
    server_builder = server_builder
        .serve_at(OLD_ADDON_OBJECT, old.clone())
        .unwrap();
    let client_builder = zbus::connection::Builder::unix_stream(client_stream).p2p();

    let (server, client_connection) =
        tokio::try_join!(server_builder.build(), client_builder.build()).unwrap();
    let probe_connection = client_connection.clone();
    FakeBus {
        client: ZbusAddonClient::with_connection(client_connection, Duration::from_millis(500)),
        connection: probe_connection,
        fake,
        old,
        server,
    }
}

#[cfg(target_os = "linux")]
async fn old_object_responds(bus: &FakeBus) -> bool {
    let proxy = OldScribeProxy::new(&bus.connection).await.unwrap();
    proxy.commit_string("eski").await.unwrap()
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn focus_token_and_checked_calls_reach_only_the_new_object() {
    let bus = fake_bus(Some(ADDON_OBJECT)).await;
    bus.fake.set_token("7");
    bus.fake.set_focused(true);

    assert_eq!(bus.client.focus_token().await.unwrap(), "7");
    assert_eq!(bus.client.checked_focus_token().await.unwrap(), "7");
    bus.client.set_preedit_for("7", "mer").await.unwrap();
    bus.client.commit_string_for("7", "merhaba").await.unwrap();
    bus.client.probe().await.unwrap();

    assert_eq!(
        bus.fake.calls(),
        vec![
            "token".to_string(),
            "token".to_string(),
            "preedit:7:mer".to_string(),
            "commit:7:merhaba".to_string(),
            "token".to_string(),
        ]
    );
    assert!(
        bus.old.calls().is_empty(),
        "the new client must not call /scribe"
    );
    assert!(
        old_object_responds(&bus).await,
        "the old /scribe object stays available and untouched"
    );
    assert_eq!(bus.old.calls(), vec!["commit:eski".to_string()]);
    let _ = &bus.server;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn an_empty_token_is_healthy_but_checked_is_focus_lost() {
    let bus = fake_bus(Some(ADDON_OBJECT)).await;
    bus.fake.set_token("7");
    bus.fake.set_focused(false);

    assert_eq!(bus.client.focus_token().await.unwrap(), "");
    bus.client.probe().await.unwrap();
    assert_eq!(
        bus.client.checked_focus_token().await.unwrap_err(),
        AddonError::FocusLost
    );
    assert_eq!(
        bus.client.set_preedit_for("7", "x").await.unwrap_err(),
        AddonError::FocusLost
    );
    assert_eq!(
        bus.client.commit_string_for("7", "x").await.unwrap_err(),
        AddonError::FocusLost
    );
    assert!(
        bus.old.calls().is_empty(),
        "focus errors never fall back to the old /scribe object"
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_stale_token_is_focus_lost_and_never_retargets() {
    let bus = fake_bus(Some(ADDON_OBJECT)).await;
    bus.fake.set_token("2");
    bus.fake.set_focused(true);

    assert_eq!(
        bus.client.set_preedit_for("1", "x").await.unwrap_err(),
        AddonError::FocusLost
    );
    assert_eq!(
        bus.client.commit_string_for("1", "x").await.unwrap_err(),
        AddonError::FocusLost
    );
    bus.client.commit_string_for("2", "ok").await.unwrap();
    assert_eq!(
        bus.fake.calls(),
        vec![
            "preedit:1:x".to_string(),
            "commit:1:x".to_string(),
            "commit:2:ok".to_string(),
        ]
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_service_without_the_object_is_addon_missing() {
    let bus = fake_bus(Some("/other")).await;
    let error = bus.client.focus_token().await.unwrap_err();
    assert!(
        matches!(error, AddonError::AddonMissing(_)),
        "expected AddonMissing, got {error:?}"
    );
    assert_eq!(error.status_name(), "addon_missing");
    assert_eq!(
        bus.client
            .commit_string_for("7", "x")
            .await
            .unwrap_err()
            .status_name(),
        "addon_missing"
    );
    assert!(old_object_responds(&bus).await);
    let _ = &bus.server;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_closed_connection_is_fcitx_down() {
    let FakeBus { client, server, .. } = fake_bus(Some(ADDON_OBJECT)).await;
    drop(server);
    tokio::task::yield_now().await;
    let error = match client.focus_token().await {
        Ok(token) => panic!("expected fcitx5 down, got token {token:?}"),
        Err(error) => error,
    };
    assert!(
        matches!(error, AddonError::FcitxDown(_)),
        "expected FcitxDown, got {error:?}"
    );
    assert_eq!(error.status_name(), "fcitx5_down");
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_failed_method_is_a_failed_error() {
    let bus = fake_bus(Some(ADDON_OBJECT)).await;
    bus.fake.set_fail(true);
    let error = bus.client.focus_token().await.unwrap_err();
    assert!(
        matches!(error, AddonError::Failed(_)),
        "expected Failed, got {error:?}"
    );
    assert!(error.to_string().contains("backend failure"), "{error}");
    assert_eq!(error.status_name(), "failed");
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_slow_call_times_out_and_is_bounded() {
    let bus = fake_bus(Some(ADDON_OBJECT)).await;
    bus.fake.set_token("7");
    bus.fake.set_focused(true);
    bus.fake.set_delay_ms(500);
    let client =
        ZbusAddonClient::with_connection(bus.connection.clone(), Duration::from_millis(50));
    let started = std::time::Instant::now();
    let error = client.commit_string_for("7", "x").await.unwrap_err();
    assert!(
        matches!(error, AddonError::Timeout(timeout) if timeout == Duration::from_millis(50)),
        "expected Timeout, got {error:?}"
    );
    assert_eq!(error.status_name(), "timeout");
    assert!(
        started.elapsed() < Duration::from_millis(400),
        "timeout was not bounded: {:?}",
        started.elapsed()
    );
    let _ = &bus.server;
}

#[tokio::test]
async fn the_client_trait_is_object_safe_and_fakeable() {
    struct Stub {
        token: String,
        accept: bool,
    }
    impl AddonClient for Stub {
        fn focus_token(&self) -> AddonFuture<'_, Result<String, AddonError>> {
            Box::pin(async move { Ok(self.token.clone()) })
        }

        fn set_preedit_for<'a>(
            &'a self,
            _token: &'a str,
            _text: &'a str,
        ) -> AddonFuture<'a, Result<(), AddonError>> {
            Box::pin(async move {
                if self.accept {
                    Ok(())
                } else {
                    Err(AddonError::FocusLost)
                }
            })
        }

        fn commit_string_for<'a>(
            &'a self,
            _token: &'a str,
            _text: &'a str,
        ) -> AddonFuture<'a, Result<(), AddonError>> {
            Box::pin(async move {
                if self.accept {
                    Ok(())
                } else {
                    Err(AddonError::FocusLost)
                }
            })
        }

        fn probe(&self) -> AddonFuture<'_, Result<(), AddonError>> {
            Box::pin(async move { Ok(()) })
        }
    }

    let client: Arc<dyn AddonClient> = Arc::new(Stub {
        token: "9".to_string(),
        accept: true,
    });
    assert_eq!(client.focus_token().await.unwrap(), "9");
    assert_eq!(client.checked_focus_token().await.unwrap(), "9");
    client.set_preedit_for("9", "x").await.unwrap();
    client.commit_string_for("9", "y").await.unwrap();
    client.probe().await.unwrap();

    let empty: Arc<dyn AddonClient> = Arc::new(Stub {
        token: String::new(),
        accept: false,
    });
    assert_eq!(
        empty.checked_focus_token().await.unwrap_err(),
        AddonError::FocusLost
    );
    assert_eq!(
        empty.commit_string_for("", "x").await.unwrap_err(),
        AddonError::FocusLost
    );
}

#[test]
fn protocol_constants_are_distinct_from_the_old_addon() {
    assert_eq!(ADDON_INTERFACE, "io.github.enginkirmaci.WarpScribe1");
    assert_eq!(ADDON_OBJECT, "/warp_scribe");
    assert_eq!(OLD_ADDON_INTERFACE, "io.github.omarchy.Scribe1");
    assert_eq!(OLD_ADDON_OBJECT, "/scribe");
    assert_ne!(ADDON_OBJECT, OLD_ADDON_OBJECT);
    assert_ne!(ADDON_INTERFACE, OLD_ADDON_INTERFACE);
}
