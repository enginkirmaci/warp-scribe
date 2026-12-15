//! Opt-in live smoke test — excluded from CI by `#[ignore]`. It makes one free
//! realtime `session_started` handshake (no audio upload) with a real key and
//! prints no key or transcript. Run only with:
//!
//! ```sh
//! WARP_SCRIBE_LIVE_SMOKE=1 ELEVENLABS_API_KEY=... \
//!   cargo test --locked -p warp-scribe-core --test provider_live_smoke -- --ignored
//! ```

use warp_scribe_core::key::ApiKey;
use warp_scribe_core::provider::{LiveOptions, ScribeProvider};
use warp_scribe_core::settings::Settings;

#[tokio::test]
#[ignore = "opt-in live smoke: needs a real ELEVENLABS_API_KEY, network and WARP_SCRIBE_LIVE_SMOKE=1"]
async fn live_realtime_key_verification_handshake_no_audio() {
    if std::env::var("WARP_SCRIBE_LIVE_SMOKE").as_deref() != Ok("1") {
        eprintln!("skipped: set WARP_SCRIBE_LIVE_SMOKE=1 to run the live smoke test");
        return;
    }
    let raw = std::env::var("ELEVENLABS_API_KEY").expect("ELEVENLABS_API_KEY must be set");
    let key = ApiKey::new(raw).expect("ELEVENLABS_API_KEY must not be empty");
    let options = LiveOptions::from_settings(&Settings::default());
    let check = ScribeProvider::new().check_key(&options, &key).await;
    assert!(check.is_valid(), "{}", check.line());
}
