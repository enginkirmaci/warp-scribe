//! T27 media ticket against a fake player backend (no session bus or players).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use warp_scribe_core::media::{
    Backend, BackendFuture, HeldPlayer, Hold, MEDIA_RESUME_DELAY, Media, Playback, PlayerState,
    TICKET_VERSION,
};
use warp_scribe_core::paths::Paths;
use warp_scribe_core::settings::Settings;

const BUS: &str = "org.mpris.MediaPlayer2.spotify";
const OTHER: &str = "org.mpris.MediaPlayer2.firefox.instance_1_2";

#[derive(Clone)]
struct Fake {
    players: Arc<Mutex<Vec<PlayerState>>>,
    calls: Arc<Mutex<Vec<String>>>,
    vanish_on_pause: Arc<AtomicBool>,
    hide_state: Arc<AtomicBool>,
}

impl Fake {
    fn new(players: Vec<PlayerState>) -> Self {
        Self {
            players: Arc::new(Mutex::new(players)),
            calls: Arc::new(Mutex::new(Vec::new())),
            vanish_on_pause: Arc::new(AtomicBool::new(false)),
            hide_state: Arc::new(AtomicBool::new(false)),
        }
    }

    fn one() -> Self {
        Self::new(vec![player(
            BUS,
            "Spotify",
            Some("Nightcall"),
            Playback::Playing,
            true,
            Some(0.8),
        )])
    }

    fn state(&self, bus: &str) -> PlayerState {
        self.players
            .lock()
            .unwrap()
            .iter()
            .find(|player| player.bus == bus)
            .expect("the fake player exists")
            .clone()
    }

    fn set(&self, bus: &str, change: impl FnOnce(&mut PlayerState)) {
        let mut players = self.players.lock().unwrap();
        let player = players
            .iter_mut()
            .find(|player| player.bus == bus)
            .expect("the fake player exists");
        change(player);
    }

    fn remove(&self, bus: &str) {
        self.players
            .lock()
            .unwrap()
            .retain(|player| player.bus != bus);
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn called(&self, call: &str) -> bool {
        self.calls().iter().any(|recorded| recorded == call)
    }

    fn vanish_after_pause(&self) {
        self.vanish_on_pause.store(true, Ordering::SeqCst);
    }
}

fn player(
    bus: &str,
    identity: &str,
    title: Option<&str>,
    playback: Playback,
    can_pause: bool,
    volume: Option<f64>,
) -> PlayerState {
    PlayerState {
        bus: bus.to_string(),
        identity: identity.to_string(),
        title: title.map(str::to_string),
        playback,
        can_pause,
        volume,
    }
}

impl Backend for Fake {
    fn players<'a>(&'a self) -> BackendFuture<'a, Vec<PlayerState>> {
        Box::pin(async move { self.players.lock().unwrap().clone() })
    }

    fn state<'a>(&'a self, bus: &'a str) -> BackendFuture<'a, Option<PlayerState>> {
        Box::pin(async move {
            if self.hide_state.load(Ordering::SeqCst) {
                return None;
            }
            self.players
                .lock()
                .unwrap()
                .iter()
                .find(|player| player.bus == bus)
                .cloned()
        })
    }

    fn pause<'a>(&'a self, bus: &'a str) -> BackendFuture<'a, bool> {
        Box::pin(async move {
            self.calls.lock().unwrap().push(format!("pause:{bus}"));
            let mut players = self.players.lock().unwrap();
            let Some(player) = players.iter_mut().find(|player| player.bus == bus) else {
                return false;
            };
            if player.can_pause {
                player.playback = Playback::Paused;
                if self.vanish_on_pause.load(Ordering::SeqCst) {
                    self.hide_state.store(true, Ordering::SeqCst);
                }
                true
            } else {
                false
            }
        })
    }

    fn play<'a>(&'a self, bus: &'a str) -> BackendFuture<'a, bool> {
        Box::pin(async move {
            self.calls.lock().unwrap().push(format!("play:{bus}"));
            let mut players = self.players.lock().unwrap();
            let Some(player) = players.iter_mut().find(|player| player.bus == bus) else {
                return false;
            };
            player.playback = Playback::Playing;
            true
        })
    }

    fn set_volume<'a>(&'a self, bus: &'a str, volume: f64) -> BackendFuture<'a, bool> {
        Box::pin(async move {
            self.calls
                .lock()
                .unwrap()
                .push(format!("volume:{bus}:{volume}"));
            let mut players = self.players.lock().unwrap();
            let Some(player) = players.iter_mut().find(|player| player.bus == bus) else {
                return false;
            };
            player.volume = Some(volume);
            true
        })
    }
}

fn paths(dir: &tempfile::TempDir) -> Paths {
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    Paths::for_home(&home)
}

fn media_with(fake: &Fake, paths: &Paths, pause_media: bool) -> Media {
    Media::new_with_backend(
        &Settings {
            pause_media,
            ..Settings::default()
        },
        paths,
        Arc::new(fake.clone()),
    )
    .verify_delay(Duration::ZERO)
}

fn media(fake: &Fake, paths: &Paths) -> Media {
    media_with(fake, paths, true)
}

#[test]
fn media_delay_and_verify_constants_match_the_old_behaviour() {
    assert_eq!(MEDIA_RESUME_DELAY, Duration::from_secs(2));
    assert_eq!(
        warp_scribe_core::media::ENGAGE_WAIT,
        Duration::from_millis(900)
    );
    assert_eq!(
        warp_scribe_core::media::PAUSE_VERIFY,
        Duration::from_millis(300)
    );
}

#[tokio::test]
async fn a_playing_player_is_paused_and_ticketed() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::one();
    let paths = paths(&dir);
    let media = media(&fake, &paths);

    assert!(media.engage().await, "a playing player is held");
    assert_eq!(fake.state(BUS).playback, Playback::Paused);
    let ticket = media.ticket().expect("a ticket is written");
    assert_eq!(ticket.version, TICKET_VERSION);
    assert_eq!(ticket.players.len(), 1);
    assert_eq!(ticket.players[0].identity, "Spotify");
    assert_eq!(ticket.players[0].title.as_deref(), Some("Nightcall"));
    assert_eq!(ticket.players[0].hold, Hold::Paused);
    assert_eq!(media.ticket_path(), paths.media_pause_file.as_path());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(media.ticket_path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
    #[cfg(windows)]
    assert!(std::fs::metadata(media.ticket_path()).unwrap().is_file());
}

#[tokio::test]
async fn engage_and_wait_confirms_the_pause_before_returning() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::one();
    let paths = paths(&dir);
    let media = Media::new_with_backend(&Settings::default(), &paths, Arc::new(fake.clone()))
        .verify_delay(Duration::from_millis(20));
    media.engage_and_wait(Duration::from_millis(500)).await;
    assert_eq!(fake.state(BUS).playback, Playback::Paused);
    assert!(media.ticket().is_some());
}

#[tokio::test]
async fn a_player_that_cannot_pause_is_muted_and_its_volume_kept() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(vec![player(
        BUS,
        "Radio",
        None,
        Playback::Playing,
        false,
        Some(0.6),
    )]);
    let media = media(&fake, &paths(&dir));

    assert!(media.engage().await);
    assert_eq!(fake.state(BUS).volume, Some(0.0));
    assert!(!fake.called(&format!("pause:{BUS}")), "no pointless pause");
    let ticket = media.ticket().expect("a ticket is written");
    assert_eq!(ticket.players[0].hold, Hold::Muted { volume: 0.6 });
    // Only the player's own MPRIS Volume is touched; no sink/device volume.
    assert_eq!(
        fake.calls(),
        vec![format!("volume:{BUS}:0"), format!("volume:{BUS}:0.6")]
            .into_iter()
            .take(1)
            .collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn a_player_that_neither_pauses_nor_mutes_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(vec![player(
        BUS,
        "Game",
        None,
        Playback::Playing,
        false,
        None,
    )]);
    let media = media(&fake, &paths(&dir));

    assert!(!media.engage().await);
    assert!(media.ticket().is_none());
    assert!(fake.calls().is_empty());
}

#[tokio::test]
async fn a_player_that_misses_the_verification_read_is_held_as_paused() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::one();
    fake.vanish_after_pause();
    let media = media(&fake, &paths(&dir));

    assert!(media.engage().await);
    let ticket = media.ticket().expect("a ticket is written");
    assert_eq!(
        ticket.players[0].hold,
        Hold::Paused,
        "a player that answered Pause is not muted just because the check timed out"
    );
    assert!(!fake.called(&format!("volume:{BUS}:0")));
}

#[tokio::test]
async fn a_player_already_paused_is_not_ours_to_resume() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(vec![player(
        BUS,
        "Spotify",
        None,
        Playback::Paused,
        true,
        Some(0.8),
    )]);
    let media = media(&fake, &paths(&dir));

    assert!(!media.engage().await);
    assert!(media.ticket().is_none());
    assert!(fake.calls().is_empty());
}

#[tokio::test]
async fn release_resumes_only_the_players_we_paused() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(vec![
        player(BUS, "Spotify", None, Playback::Playing, true, Some(0.8)),
        player(OTHER, "Firefox", None, Playback::Paused, true, Some(0.8)),
    ]);
    let media = media(&fake, &paths(&dir));

    media.engage().await;
    let id = media.ticket().expect("a ticket is written").id;
    assert!(media.release(Some(&id)).await);
    assert_eq!(fake.state(BUS).playback, Playback::Playing);
    assert_eq!(fake.state(OTHER).playback, Playback::Paused);
    assert!(media.ticket().is_none());
}

#[tokio::test]
async fn release_skips_a_player_whose_track_changed() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::one();
    let media = media(&fake, &paths(&dir));

    media.engage().await;
    let id = media.ticket().expect("a ticket is written").id;
    fake.set(BUS, |player| {
        player.title = Some("Başka bir parça".to_string())
    });
    assert!(media.release(Some(&id)).await);
    assert_eq!(fake.state(BUS).playback, Playback::Paused);
    assert!(!fake.called(&format!("play:{BUS}")));
}

#[tokio::test]
async fn a_muted_player_is_restored_when_still_silent() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(vec![player(
        BUS,
        "Radio",
        None,
        Playback::Playing,
        false,
        Some(0.6),
    )]);
    let media = media(&fake, &paths(&dir));

    media.engage().await;
    let id = media.ticket().expect("a ticket is written").id;
    assert!(media.release(Some(&id)).await);
    assert_eq!(fake.state(BUS).volume, Some(0.6));
}

#[tokio::test]
async fn a_muted_player_the_user_turned_up_is_not_restored() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(vec![player(
        BUS,
        "Radio",
        None,
        Playback::Playing,
        false,
        Some(0.6),
    )]);
    let media = media(&fake, &paths(&dir));

    media.engage().await;
    let id = media.ticket().expect("a ticket is written").id;
    fake.set(BUS, |player| player.volume = Some(0.3));
    assert!(media.release(Some(&id)).await);
    assert_eq!(fake.state(BUS).volume, Some(0.3));
}

#[tokio::test]
async fn a_second_dictation_keeps_holding_the_same_players_and_stale_timer_is_ignored() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::one();
    let media = media(&fake, &paths(&dir));

    media.engage().await;
    let first = media.ticket().expect("a ticket is written").id;
    media.engage().await;
    let second = media.ticket().expect("a ticket is written");
    assert_ne!(first, second.id);
    assert_eq!(second.players.len(), 1, "the held player is carried over");
    assert!(!media.release(Some(&first)).await, "the old timer is stale");
    assert_eq!(fake.state(BUS).playback, Playback::Paused);
    assert!(media.release(Some(&second.id)).await);
    assert_eq!(fake.state(BUS).playback, Playback::Playing);
}

#[tokio::test]
async fn release_after_delays_and_a_new_take_within_the_window_keeps_the_hold() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::one();
    let media = media(&fake, &paths(&dir));

    media.engage().await;
    media.release_after(Duration::from_millis(40));
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert!(media.engage().await, "second take carries the hold");
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(
        fake.state(BUS).playback,
        Playback::Paused,
        "the first take's delayed release must not resume the second take"
    );
    assert!(media.ticket().is_some());
    assert!(media.release(None).await);
    assert_eq!(fake.state(BUS).playback, Playback::Playing);
}

#[tokio::test]
async fn release_after_still_releases_when_pause_media_is_turned_off_during_the_delay() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::one();
    let mut media = media(&fake, &paths(&dir));
    assert!(media.engage().await);
    media.release_after(Duration::from_millis(60));
    // The live setting is turned off while the release timer is pending.
    media.set_enabled(false);
    tokio::time::sleep(Duration::from_millis(140)).await;
    assert_eq!(
        fake.state(BUS).playback,
        Playback::Playing,
        "a pending release must still run after pause_media is disabled"
    );
    assert!(media.ticket().is_none());
    assert!(
        !media.engage().await,
        "disabled media does not engage again"
    );
}

#[tokio::test]
async fn release_after_releases_a_ticket_when_called_while_disabled() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::one();
    let mut media = media(&fake, &paths(&dir));
    assert!(media.engage().await);
    media.set_enabled(false);
    media.release_after(Duration::ZERO);
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(fake.state(BUS).playback, Playback::Playing);
    assert!(media.ticket().is_none());
}

#[tokio::test]
async fn a_user_resumed_player_is_skipped_on_release() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::one();
    let media = media(&fake, &paths(&dir));
    assert!(media.engage().await);
    let id = media.ticket().expect("a ticket is written").id;
    // The user resumes playback themselves during the take.
    fake.set(BUS, |player| player.playback = Playback::Playing);
    assert!(media.release(Some(&id)).await);
    assert_eq!(fake.state(BUS).playback, Playback::Playing);
    assert!(
        !fake.called(&format!("play:{BUS}")),
        "release must not call Play on a player the user already resumed"
    );
    assert!(media.ticket().is_none());
}

#[tokio::test]
async fn nothing_playing_writes_no_ticket() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(Vec::new());
    let media = media(&fake, &paths(&dir));
    assert!(!media.engage().await);
    assert!(media.ticket().is_none());
}

#[tokio::test]
async fn recovery_resumes_a_ticket_left_by_another_process() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::one();
    let paths = paths(&dir);
    {
        let first = media(&fake, &paths);
        first.engage().await;
    }
    let later = media(&fake, &paths);
    assert!(later.recover().await);
    assert_eq!(fake.state(BUS).playback, Playback::Playing);
    assert!(later.ticket().is_none());
}

#[tokio::test]
async fn disabled_media_does_nothing_but_still_recovers_an_old_ticket() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::one();
    let paths = paths(&dir);
    {
        let first = media(&fake, &paths);
        assert!(first.engage().await);
    }
    let disabled = media_with(&fake, &paths, false);
    assert!(!disabled.engage().await);
    assert!(
        paths.media_pause_file.exists(),
        "a disabled engage is a no-op and must not disturb the old ticket"
    );
    assert_eq!(fake.state(BUS).playback, Playback::Paused);

    // The disabled instance still recovers the crash ticket left by the first.
    assert!(disabled.recover().await);
    assert_eq!(fake.state(BUS).playback, Playback::Playing);
    assert!(disabled.ticket().is_none());
    assert!(!disabled.engage().await);
}

#[tokio::test]
async fn status_lists_only_players_still_held_and_summaries_hide_titles() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::one();
    let media = media(&fake, &paths(&dir));

    media.engage().await;
    let held: Vec<HeldPlayer> = media.status().await.expect("a held player is reported");
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].identity, "Spotify");
    let summaries = media.summaries().await;
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].identity, "Spotify");
    assert_eq!(summaries[0].mode, "paused");
    let json = serde_json::to_string(&summaries).unwrap();
    assert!(!json.contains("Nightcall"), "{json}");
    assert!(!json.contains("org.mpris"), "{json}");

    fake.set(BUS, |player| player.playback = Playback::Playing);
    assert!(media.status().await.is_none());
    assert!(media.summaries().await.is_empty());
}

#[tokio::test]
async fn a_player_that_disappeared_is_dropped_on_release() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::one();
    let media = media(&fake, &paths(&dir));

    media.engage().await;
    fake.remove(BUS);
    assert!(media.release(None).await);
    assert!(media.ticket().is_none());
}
