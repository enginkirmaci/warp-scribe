// SPDX-License-Identifier: MIT
//! Windows media backend: System Media Transport Controls (SMTC) behind the
//! same [`Backend`] trait the MPRIS implementation uses on Linux (T42.5, D5).
//!
//! D5 is best-effort pause/resume only for players that expose SMTC. Sessions
//! are addressed by a stable `bus` derived from their SourceAppUserModelId;
//! players that publish no usable app id, no readable playback info, or no
//! enabled pause/play control are skipped. SMTC has no per-session volume
//! property, so `volume` is always `None` and `set_volume` always declines;
//! device and sink volume are never touched, so a player that cannot pause is
//! left alone instead of being blindly muted.
//!
//! Every WinRT call runs on a blocking worker in an MTA, with a bounded wait
//! from the async side, so the tokio runtime is never blocked and the shared
//! ticket rules in [`super::media`] stay unchanged. The session title is read
//! only for the internal same-track resume check; it is never logged and
//! never placed in `bus`, `identity`, status summaries, or error text.

use std::collections::HashSet;
use std::time::Duration;

use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession, GlobalSystemMediaTransportControlsSessionManager,
    GlobalSystemMediaTransportControlsSessionPlaybackInfo,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus,
};
use windows::Win32::Foundation::S_OK;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

use super::media::{Backend, BackendFuture, Mpris, Playback, PlayerState};

/// Upper bound for one SMTC backend call. It is deliberately more generous
/// than the local D-Bus calls behind MPRIS: the first session-manager request
/// can be slower, and a false timeout would lose a real pause. A wedged
/// session manager still cannot hold the engage step indefinitely. A worker
/// that outlives the bound keeps running detached and its late result is
/// dropped; it never blocks the tokio runtime.
const SMTC_CALL_TIMEOUT: Duration = Duration::from_secs(2);

/// Visible name for a session whose app id is empty or only an opaque GUID.
const UNKNOWN_IDENTITY: &str = "Media player";

/// Own-COM-init guard for one blocking worker.
struct ApartmentGuard {
    owned: bool,
}

impl ApartmentGuard {
    fn enter() -> Self {
        // SAFETY: `None` asks for no reserved pointer, and COM is initialized
        // for the current blocking worker thread only.
        let result = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        // S_FALSE means the thread was already initialized and RPC_E_CHANGED_MODE
        // means another apartment is active. In both cases someone else owns
        // the initialization, so it must not be balanced with CoUninitialize.
        Self {
            owned: result == S_OK,
        }
    }
}

impl Drop for ApartmentGuard {
    fn drop(&mut self) {
        if self.owned {
            // SAFETY: balances the successful CoInitializeEx on this thread.
            unsafe { CoUninitialize() };
        }
    }
}

/// Run one blocking WinRT operation off the async runtime and wait at most
/// [`SMTC_CALL_TIMEOUT`]. Falls back to a named detached thread when called
/// without a tokio runtime.
async fn run_smtc<T, F>(work: F) -> Option<T>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let job = move || {
        let _apartment = ApartmentGuard::enter();
        let _ = sender.send(work());
    };
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        // Dropping the JoinHandle detaches the work: a call that outlives the
        // bound finishes on its own without blocking the runtime.
        drop(handle.spawn_blocking(job));
        match tokio::time::timeout(SMTC_CALL_TIMEOUT, receiver).await {
            Ok(Ok(value)) => Some(value),
            _ => None,
        }
    } else {
        let mut builder = std::thread::Builder::new();
        builder = builder.name("warp-scribe-smtc".to_string());
        drop(builder.spawn(job).ok()?);
        receiver.await.ok()
    }
}

/// A reliable SMTC bus identifier: the trimmed, non-empty source app id.
fn bus_from_app_id(app_id: &str) -> Option<String> {
    let id = trimmed(app_id);
    (!id.is_empty()).then(|| id.to_string())
}

/// Trim whitespace and NUL padding/terminators from a WinRT string.
fn trimmed(raw: &str) -> &str {
    raw.trim_matches(|ch: char| ch == '\0' || ch.is_whitespace())
}

/// Derive a readable identity from the app id alone (never from media
/// properties). Packaged apps look like `PackageFamily!EntryPoint`; a generic
/// entry point such as `App` falls back to the package name without its
/// publisher hash. Win32 ids such as `MSEdge` or `player.exe` are used as-is.
fn identity_from_bus(bus: &str) -> String {
    let bus = trimmed(bus);
    if bus.is_empty() {
        return UNKNOWN_IDENTITY.to_string();
    }

    let Some((package, entry)) = bus.rsplit_once('!') else {
        // Win32 apps usually publish a plain app id or executable name.
        return tidy_identity(bus).unwrap_or_else(|| UNKNOWN_IDENTITY.to_string());
    };
    let entry = trimmed(entry);
    if !is_generic_entry(entry)
        && let Some(identity) = tidy_identity(entry)
    {
        return identity;
    }

    let package = trimmed(package);
    let without_publisher = match package.rsplit_once('_') {
        // Packaged family names end in a 13-character publisher hash.
        Some((name, publisher_hash))
            if !name.is_empty()
                && publisher_hash.len() == 13
                && publisher_hash
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric()) =>
        {
            name
        }
        _ => package,
    };
    let leaf = without_publisher
        .rsplit('.')
        .next()
        .unwrap_or(without_publisher);
    tidy_identity(leaf).unwrap_or_else(|| UNKNOWN_IDENTITY.to_string())
}

fn is_generic_entry(entry: &str) -> bool {
    entry.is_empty()
        || entry.eq_ignore_ascii_case("app")
        || entry.eq_ignore_ascii_case("application")
        || entry.eq_ignore_ascii_case("appentry")
        || entry.eq_ignore_ascii_case("default")
        || entry.eq_ignore_ascii_case("main")
}

fn tidy_identity(raw: &str) -> Option<String> {
    let raw = trimmed(raw);
    if raw.is_empty() {
        return None;
    }
    // A bare AppUserModelId GUID is opaque, not a readable player name.
    if raw.starts_with('{') && raw.ends_with('}') {
        return None;
    }
    let name = match raw.get(raw.len().saturating_sub(4)..) {
        Some(suffix) if suffix.eq_ignore_ascii_case(".exe") => &raw[..raw.len() - 4],
        _ => raw,
    };
    let name = name.trim();
    (!name.is_empty()).then(|| name.to_string())
}

/// Normalize a media title for the internal same-track check. Blank titles are
/// absent; the returned value is never logged or shown in status.
fn normalize_title(raw: &str) -> Option<String> {
    let title = trimmed(raw);
    (!title.is_empty()).then(|| title.to_string())
}

/// Map the SMTC playback enum onto the shared three-state model. Only an
/// actively Playing session is a pause candidate; Closed, Opened, Changing,
/// Stopped, and unknown values are all inactive.
fn playback_from_smtc(status: GlobalSystemMediaTransportControlsSessionPlaybackStatus) -> Playback {
    if status == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing {
        Playback::Playing
    } else if status == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Paused {
        Playback::Paused
    } else {
        Playback::Stopped
    }
}

/// A control flag that is missing, unreadable, or false does not authorize a
/// command. Only an explicit `true` makes a session reliable for that action.
fn control_enabled(enabled: Option<bool>) -> bool {
    matches!(enabled, Some(true))
}

fn session_manager() -> Option<GlobalSystemMediaTransportControlsSessionManager> {
    let operation = GlobalSystemMediaTransportControlsSessionManager::RequestAsync().ok()?;
    operation.join().ok()
}

type FoundSession = (String, GlobalSystemMediaTransportControlsSession);

/// Every reliable session the manager reports, including the current session
/// when the session list omits it. A session is reliable only when it exposes
/// a stable app id and readable playback info; duplicate app ids keep the
/// first reliable session. Results are sorted by bus for deterministic order.
fn reliable_sessions(
    manager: &GlobalSystemMediaTransportControlsSessionManager,
) -> Vec<FoundSession> {
    let mut found: Vec<FoundSession> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    let mut consider = |session: GlobalSystemMediaTransportControlsSession| {
        let Ok(app_id) = session.SourceAppUserModelId() else {
            return;
        };
        let Some(bus) = bus_from_app_id(&app_id.to_string_lossy()) else {
            return;
        };
        if seen.contains(&bus) {
            return;
        }
        // Unreadable playback info is an unreliable session: skip it rather
        // than guessing a state or sending it a command.
        if session.GetPlaybackInfo().is_err() {
            return;
        }
        seen.insert(bus.clone());
        found.push((bus, session));
    };

    if let Ok(sessions) = manager.GetSessions() {
        let count = sessions.Size().unwrap_or(0);
        for index in 0..count {
            if let Ok(session) = sessions.GetAt(index) {
                consider(session);
            }
        }
    }
    if let Ok(current) = manager.GetCurrentSession() {
        consider(current);
    }
    found.sort_by(|(left, _), (right, _)| left.cmp(right));
    found
}

fn find_session(
    manager: &GlobalSystemMediaTransportControlsSessionManager,
    bus: &str,
) -> Option<GlobalSystemMediaTransportControlsSession> {
    reliable_sessions(manager)
        .into_iter()
        .find_map(|(id, session)| (id == bus).then_some(session))
}

fn pause_is_enabled(info: &GlobalSystemMediaTransportControlsSessionPlaybackInfo) -> bool {
    let Ok(controls) = info.Controls() else {
        return false;
    };
    control_enabled(controls.IsPauseEnabled().ok())
}

fn play_is_enabled(info: &GlobalSystemMediaTransportControlsSessionPlaybackInfo) -> bool {
    let Ok(controls) = info.Controls() else {
        return false;
    };
    control_enabled(controls.IsPlayEnabled().ok())
}

/// Read the media title for the internal same-track resume check only. A
/// failure (or an app that exposes no title) is simply an absent title.
fn read_title(session: &GlobalSystemMediaTransportControlsSession) -> Option<String> {
    let operation = session.TryGetMediaPropertiesAsync().ok()?;
    let properties = operation.join().ok()?;
    let title = properties.Title().ok()?;
    normalize_title(&title.to_string_lossy())
}

fn read_state(
    session: &GlobalSystemMediaTransportControlsSession,
    bus: &str,
) -> Option<PlayerState> {
    let info = session.GetPlaybackInfo().ok()?;
    let playback = playback_from_smtc(info.PlaybackStatus().ok()?);
    let can_pause = pause_is_enabled(&info);
    let title = if matches!(playback, Playback::Playing | Playback::Paused) {
        read_title(session)
    } else {
        None
    };
    Some(PlayerState {
        bus: bus.to_string(),
        identity: identity_from_bus(bus),
        title,
        playback,
        can_pause,
        // SMTC exposes no per-session volume, so muting is never attempted.
        volume: None,
    })
}

fn players_blocking() -> Vec<PlayerState> {
    let Some(manager) = session_manager() else {
        return Vec::new();
    };
    reliable_sessions(&manager)
        .into_iter()
        .filter_map(|(bus, session)| read_state(&session, &bus))
        .collect()
}

fn state_blocking(bus: &str) -> Option<PlayerState> {
    let manager = session_manager()?;
    let session = find_session(&manager, bus)?;
    read_state(&session, bus)
}

fn pause_blocking(bus: &str) -> bool {
    let Some(manager) = session_manager() else {
        return false;
    };
    let Some(session) = find_session(&manager, bus) else {
        return false;
    };
    let Ok(info) = session.GetPlaybackInfo() else {
        return false;
    };
    if !pause_is_enabled(&info) {
        return false;
    }
    let Ok(operation) = session.TryPauseAsync() else {
        return false;
    };
    matches!(operation.join(), Ok(true))
}

fn play_blocking(bus: &str) -> bool {
    let Some(manager) = session_manager() else {
        return false;
    };
    let Some(session) = find_session(&manager, bus) else {
        return false;
    };
    let Ok(info) = session.GetPlaybackInfo() else {
        return false;
    };
    if !play_is_enabled(&info) {
        return false;
    }
    let Ok(operation) = session.TryPlayAsync() else {
        return false;
    };
    matches!(operation.join(), Ok(true))
}

fn addressable(bus: &str) -> bool {
    !trimmed(bus).is_empty()
}

impl Backend for Mpris {
    fn players(&self) -> BackendFuture<'_, Vec<PlayerState>> {
        Box::pin(async move { run_smtc(players_blocking).await.unwrap_or_default() })
    }

    fn state<'a>(&'a self, bus: &'a str) -> BackendFuture<'a, Option<PlayerState>> {
        let bus = bus.to_string();
        Box::pin(async move {
            if !addressable(&bus) {
                return None;
            }
            run_smtc(move || state_blocking(&bus)).await.flatten()
        })
    }

    fn pause<'a>(&'a self, bus: &'a str) -> BackendFuture<'a, bool> {
        let bus = bus.to_string();
        Box::pin(async move {
            if !addressable(&bus) {
                return false;
            }
            run_smtc(move || pause_blocking(&bus))
                .await
                .unwrap_or(false)
        })
    }

    fn play<'a>(&'a self, bus: &'a str) -> BackendFuture<'a, bool> {
        let bus = bus.to_string();
        Box::pin(async move {
            if !addressable(&bus) {
                return false;
            }
            run_smtc(move || play_blocking(&bus)).await.unwrap_or(false)
        })
    }

    fn set_volume<'a>(&'a self, _bus: &'a str, _volume: f64) -> BackendFuture<'a, bool> {
        // SMTC has no per-session volume and device volume is never touched.
        Box::pin(async { false })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::{HeldPlayer, Hold};
    use windows::Media::Control::GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status;

    #[test]
    fn playback_status_maps_playing_paused_and_everything_else_to_stopped() {
        assert_eq!(playback_from_smtc(Status::Playing), Playback::Playing);
        assert_eq!(playback_from_smtc(Status::Paused), Playback::Paused);
        for inactive in [
            Status::Closed,
            Status::Opened,
            Status::Changing,
            Status::Stopped,
            Status(99),
        ] {
            assert_eq!(playback_from_smtc(inactive), Playback::Stopped);
        }
    }

    #[test]
    fn only_explicitly_enabled_controls_authorize_commands() {
        assert!(control_enabled(Some(true)));
        assert!(!control_enabled(Some(false)));
        assert!(!control_enabled(None));
    }

    #[test]
    fn stable_bus_and_identity_come_from_the_app_id_only() {
        let bus = bus_from_app_id("  SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify\0")
            .expect("a non-empty app id is a stable bus");
        assert_eq!(bus, "SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify");
        assert_eq!(identity_from_bus(&bus), "Spotify");
        assert!(bus_from_app_id(" \0 ").is_none());

        // Packaged apps with a generic entry point fall back to the package.
        assert_eq!(
            identity_from_bus("Microsoft.Windows.Photos_8wekyb3d8bbwe!App"),
            "Photos"
        );
        // Win32 apps often expose a plain app id or executable name.
        assert_eq!(identity_from_bus("MSEdge"), "MSEdge");
        assert_eq!(identity_from_bus("Spotify.exe"), "Spotify");
        assert_eq!(identity_from_bus("Some_Player"), "Some_Player");
        // A bare GUID is not readable, and an empty bus gets a fixed label.
        assert_eq!(
            identity_from_bus("{8A0A4E7C-0000-0000-0000-000000000000}"),
            UNKNOWN_IDENTITY
        );
        assert_eq!(identity_from_bus(""), UNKNOWN_IDENTITY);
    }

    #[test]
    fn title_is_trimmed_internal_state_only_and_never_reaches_status() {
        assert_eq!(
            normalize_title("  Nightcall \0"),
            Some("Nightcall".to_string())
        );
        assert_eq!(normalize_title(" \t\0 "), None);

        let bus = bus_from_app_id("SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify")
            .expect("fixture app id is non-empty");
        let state = PlayerState {
            identity: identity_from_bus(&bus),
            bus: bus.clone(),
            title: normalize_title("Private Track Title"),
            playback: Playback::Paused,
            can_pause: true,
            volume: None,
        };
        assert_eq!(
            state.title.as_deref(),
            Some("Private Track Title"),
            "the title exists only for the internal same-track resume check"
        );
        assert_eq!(state.identity, "Spotify");
        assert!(!state.identity.contains("Private Track Title"));
        assert!(!state.bus.contains("Private Track Title"));
        assert!(state.volume.is_none());

        let held = HeldPlayer {
            bus: state.bus.clone(),
            identity: state.identity.clone(),
            title: state.title.clone(),
            hold: Hold::Paused,
        };
        let summary = held.summary();
        let json = serde_json::to_string(&summary).expect("summary serializes");
        assert!(!json.contains("Private Track Title"), "{json}");
        assert!(!format!("{summary:?}").contains("Private Track Title"));
        assert_eq!(summary.identity, "Spotify");
        assert_eq!(summary.mode, "paused");
    }

    #[tokio::test]
    async fn windows_backend_declines_volume_and_never_addresses_an_empty_session() {
        let backend = Mpris::new();
        assert!(!backend.set_volume("Spotify", 0.0).await);
        assert!(backend.state("").await.is_none());
        assert!(!backend.pause("  ").await);
        assert!(!backend.play("").await);
    }
}
