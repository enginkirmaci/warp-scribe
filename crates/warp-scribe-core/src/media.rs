// SPDX-License-Identifier: MIT
//
// Portions of this module are derived from omarchy-scribe (MIT,
// Copyright (c) 2026 Scribe contributors). The behaviour is kept compatible;
// the ticket lives in Warp Scribe's own private tree. See LICENSE/NOTICE.
//! MPRIS media pause/resume and the crash-safe media ticket (T27).
//!
//! When a dictation starts, [`Media::engage_and_wait`] asks the session bus
//! which MPRIS players are playing, pauses them (or mutes the ones that cannot
//! pause) and writes what it held to `~/.warp/scribe/media-pause.json`. When
//! the dictation ends, the ticket is read back and only the players it
//! recorded, still paused on the same track, are resumed. A ticket left behind
//! by a crash is released on the next start by [`Media::recover`].
//!
//! Two rules keep this safe: the ticket is the source of truth (so a manual
//! `MediaResume` or app restart can give players back), and every engage gets
//! a fresh id (so a delayed release from an earlier take never touches a later
//! one). The session bus and players are behind [`Backend`], so the rules are
//! tested without a desktop; [`Mpris`] is the real implementation. No device or
//! sink volume is ever touched: only a player's own `Volume` property is used
//! when it cannot pause.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::future::Future;
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::sync::Mutex as AsyncMutex;

use crate::paths::Paths;
use crate::settings::Settings;

/// The ticket file name under the app folder.
pub const TICKET_FILE: &str = "media-pause.json";
/// The ticket document version. A ticket from another version is ignored.
pub const TICKET_VERSION: u32 = 1;
/// How long a pause is given before its result is checked.
pub const PAUSE_VERIFY: Duration = Duration::from_millis(300);
/// How long a dictation waits for the pause before opening the microphone.
///
/// The pause itself is a few milliseconds; the bound covers a slow player
/// without letting one hold up dictation. A pause that outlives it keeps
/// running in the background and still writes its ticket.
pub const ENGAGE_WAIT: Duration = Duration::from_millis(900);
/// One MPRIS call (connect, property read, method call) may take this long.
pub const MPRIS_TIMEOUT: Duration = Duration::from_millis(500);
/// The old app's release delay: a quick next toggle keeps the players held.
pub const MEDIA_RESUME_DELAY: Duration = Duration::from_secs(2);
/// Below this, a player's volume counts as silenced by us.
pub const VOLUME_EPSILON: f64 = 0.01;
const MPRIS_PREFIX: &str = "org.mpris.MediaPlayer2.";
const MPRIS_PATH: &str = "/org/mpris/MediaPlayer2";
const PLAYER_INTERFACE: &str = "org.mpris.MediaPlayer2.Player";
const ROOT_INTERFACE: &str = "org.mpris.MediaPlayer2";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Playback {
    /// Audio is playing now; this is the only state worth pausing.
    Playing,
    /// Paused, by us or by the user.
    Paused,
    /// No current track, or a player that reports an unknown state.
    Stopped,
}

impl Playback {
    fn parse(raw: &str) -> Self {
        match raw {
            "Playing" => Self::Playing,
            "Paused" => Self::Paused,
            _ => Self::Stopped,
        }
    }
}

/// One player as the bus reports it, with only the fields the rules need.
#[derive(Debug, Clone, PartialEq)]
pub struct PlayerState {
    pub bus: String,
    pub identity: String,
    pub title: Option<String>,
    pub playback: Playback,
    pub can_pause: bool,
    pub volume: Option<f64>,
}

/// How a player was silenced, and what is needed to undo it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum Hold {
    /// `Pause` succeeded; the player is paused.
    Paused,
    /// The player cannot pause, so its volume was set to zero.
    Muted { volume: f64 },
}

impl Hold {
    /// Stable wire/diagnostic name (`paused` or `muted`).
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Paused => "paused",
            Self::Muted { .. } => "muted",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HeldPlayer {
    pub bus: String,
    pub identity: String,
    pub title: Option<String>,
    /// How the player was silenced.
    pub hold: Hold,
}

impl HeldPlayer {
    /// Public status summary: identity and paused/muted mode only. The bus
    /// name and media title stay out of the door status.
    pub fn summary(&self) -> HeldPlayerSummary {
        HeldPlayerSummary {
            identity: self.identity.clone(),
            mode: self.hold.as_str().to_string(),
        }
    }
}

/// One held player as exposed by the door/status contract. Only the player's
/// visible identity and the hold mode are included (no bus name, track title,
/// key or transcript).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldPlayerSummary {
    pub identity: String,
    /// `paused` or `muted`.
    pub mode: String,
}

/// What one dictation is holding, written to disk and read back on release.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Ticket {
    pub version: u32,
    /// Unique per engage; a delayed release only acts on its own id.
    pub id: String,
    pub players: Vec<HeldPlayer>,
}

impl Ticket {
    fn new(id: String, players: Vec<HeldPlayer>) -> Self {
        Self {
            version: TICKET_VERSION,
            id,
            players,
        }
    }

    /// Identity + mode summaries for status.
    pub fn summaries(&self) -> Vec<HeldPlayerSummary> {
        self.players.iter().map(HeldPlayer::summary).collect()
    }
}

/// The five calls [`Media`] makes of a player service.
pub type BackendFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait Backend: Send + Sync + 'static {
    /// Every MPRIS player that answered, in bus order.
    fn players<'a>(&'a self) -> BackendFuture<'a, Vec<PlayerState>>;
    /// One player's current state, or `None` when it is gone.
    fn state<'a>(&'a self, bus: &'a str) -> BackendFuture<'a, Option<PlayerState>>;
    /// `Pause`; `true` when the call itself succeeded.
    fn pause<'a>(&'a self, bus: &'a str) -> BackendFuture<'a, bool>;
    /// `Play`; `true` when the call itself succeeded.
    fn play<'a>(&'a self, bus: &'a str) -> BackendFuture<'a, bool>;
    /// Set the player volume; `true` when the call itself succeeded.
    fn set_volume<'a>(&'a self, bus: &'a str, volume: f64) -> BackendFuture<'a, bool>;
}

/// The real backend: MPRIS over the user's session bus.
#[derive(Debug, Clone, Copy, Default)]
pub struct Mpris;

impl Mpris {
    pub fn new() -> Self {
        Self
    }
}

impl Backend for Mpris {
    fn players(&self) -> BackendFuture<'_, Vec<PlayerState>> {
        Box::pin(async move {
            let Some(connection) = connect(MPRIS_TIMEOUT).await else {
                return Vec::new();
            };
            collect(&connection, MPRIS_TIMEOUT).await
        })
    }

    fn state<'a>(&'a self, bus: &'a str) -> BackendFuture<'a, Option<PlayerState>> {
        Box::pin(async move {
            let connection = connect(MPRIS_TIMEOUT).await?;
            read_state(&connection, bus, MPRIS_TIMEOUT).await
        })
    }

    fn pause<'a>(&'a self, bus: &'a str) -> BackendFuture<'a, bool> {
        Box::pin(async move {
            let Some(connection) = connect(MPRIS_TIMEOUT).await else {
                return false;
            };
            let Some(proxy) = call(
                MPRIS_TIMEOUT,
                zbus::Proxy::new(&connection, bus, MPRIS_PATH, PLAYER_INTERFACE),
            )
            .await
            else {
                return false;
            };
            call(MPRIS_TIMEOUT, proxy.call_method("Pause", &()))
                .await
                .is_some()
        })
    }

    fn play<'a>(&'a self, bus: &'a str) -> BackendFuture<'a, bool> {
        Box::pin(async move {
            let Some(connection) = connect(MPRIS_TIMEOUT).await else {
                return false;
            };
            let Some(proxy) = call(
                MPRIS_TIMEOUT,
                zbus::Proxy::new(&connection, bus, MPRIS_PATH, PLAYER_INTERFACE),
            )
            .await
            else {
                return false;
            };
            call(MPRIS_TIMEOUT, proxy.call_method("Play", &()))
                .await
                .is_some()
        })
    }

    fn set_volume<'a>(&'a self, bus: &'a str, volume: f64) -> BackendFuture<'a, bool> {
        Box::pin(async move {
            let Some(connection) = connect(MPRIS_TIMEOUT).await else {
                return false;
            };
            let Some(proxy) = call(
                MPRIS_TIMEOUT,
                zbus::Proxy::new(&connection, bus, MPRIS_PATH, PLAYER_INTERFACE),
            )
            .await
            else {
                return false;
            };
            call(MPRIS_TIMEOUT, proxy.set_property("Volume", volume))
                .await
                .is_some()
        })
    }
}

async fn connect(timeout: Duration) -> Option<zbus::Connection> {
    tokio::time::timeout(timeout, zbus::Connection::session())
        .await
        .ok()?
        .ok()
}

async fn call<T, E>(timeout: Duration, future: impl Future<Output = Result<T, E>>) -> Option<T> {
    tokio::time::timeout(timeout, future).await.ok()?.ok()
}

async fn collect(connection: &zbus::Connection, timeout: Duration) -> Vec<PlayerState> {
    let Ok(Ok(dbus)) = tokio::time::timeout(timeout, zbus::fdo::DBusProxy::new(connection)).await
    else {
        return Vec::new();
    };
    let Ok(Ok(names)) = tokio::time::timeout(timeout, dbus.list_names()).await else {
        return Vec::new();
    };
    let mut players = Vec::new();
    for name in names {
        let bus = name.as_str();
        if !bus.starts_with(MPRIS_PREFIX) {
            continue;
        }
        if let Some(state) = read_state(connection, bus, timeout).await {
            players.push(state);
        }
    }
    players
}

async fn read_state(
    connection: &zbus::Connection,
    bus: &str,
    timeout: Duration,
) -> Option<PlayerState> {
    let player = call(
        timeout,
        zbus::Proxy::new(connection, bus, MPRIS_PATH, PLAYER_INTERFACE),
    )
    .await?;
    let playback = call(timeout, player.get_property::<String>("PlaybackStatus")).await?;
    let can_pause = call(timeout, player.get_property::<bool>("CanPause"))
        .await
        .unwrap_or(false);
    let volume = call(timeout, player.get_property::<f64>("Volume")).await;
    let title = match call(
        timeout,
        player.get_property::<HashMap<String, zbus::zvariant::OwnedValue>>("Metadata"),
    )
    .await
    {
        Some(metadata) => metadata
            .get("xesam:title")
            .and_then(|value| String::try_from(value.clone()).ok()),
        None => None,
    };
    let identity = match call(
        timeout,
        zbus::Proxy::new(connection, bus, MPRIS_PATH, ROOT_INTERFACE),
    )
    .await
    {
        Some(root) => call(timeout, root.get_property::<String>("Identity"))
            .await
            .unwrap_or_else(|| fallback_identity(bus)),
        None => fallback_identity(bus),
    };
    Some(PlayerState {
        bus: bus.to_string(),
        identity,
        title,
        playback: Playback::parse(&playback),
        can_pause,
        volume,
    })
}

/// A readable name for a player whose `Identity` could not be read.
fn fallback_identity(bus: &str) -> String {
    let name = bus.strip_prefix(MPRIS_PREFIX).unwrap_or(bus);
    let name = name.split_once(".instance_").map_or(name, |(head, _)| head);
    name.replace('.', " ")
}

/// The ticket-based controller the core keeps.
///
/// Cloning is cheap and shares the engaged id, the lock and the backend, so a
/// spawned task can finish an operation after the caller has moved on.
#[derive(Clone)]
pub struct Media {
    enabled: bool,
    path: PathBuf,
    backend: Arc<dyn Backend>,
    lock: Arc<AsyncMutex<()>>,
    engaged: Arc<Mutex<Option<String>>>,
    verify: Duration,
}

impl Media {
    /// Build from the running settings; `pause_media = false` makes every
    /// command except `recover`/`release` a no-op, but crash-ticket recovery
    /// still runs.
    pub fn new(settings: &Settings, paths: &Paths) -> Self {
        Self::build(
            paths,
            settings.pause_media,
            Arc::new(Mpris::new()),
            PAUSE_VERIFY,
        )
    }

    /// Build with an explicit player backend. Tests use this; production never
    /// does.
    pub fn new_with_backend(settings: &Settings, paths: &Paths, backend: Arc<dyn Backend>) -> Self {
        Self::build(paths, settings.pause_media, backend, PAUSE_VERIFY)
    }

    /// Build with explicit backend and verification delay.
    pub fn with_backend_and_verify(
        settings: &Settings,
        paths: &Paths,
        backend: Arc<dyn Backend>,
        verify: Duration,
    ) -> Self {
        Self::build(paths, settings.pause_media, backend, verify)
    }

    fn build(paths: &Paths, enabled: bool, backend: Arc<dyn Backend>, verify: Duration) -> Self {
        Self {
            enabled,
            path: paths.media_pause_file.clone(),
            backend,
            lock: Arc::new(AsyncMutex::new(())),
            engaged: Arc::new(Mutex::new(None)),
            verify,
        }
    }

    /// Replace the verification delay. Tests use zero; production keeps
    /// [`PAUSE_VERIFY`] so a player that ignores `Pause` is caught.
    pub fn verify_delay(mut self, delay: Duration) -> Self {
        self.verify = delay;
        self
    }

    /// Replace the player backend, keeping the ticket path and enabled flag.
    pub fn with_backend(mut self, backend: Arc<dyn Backend>) -> Self {
        self.backend = backend;
        self
    }

    /// Apply a live settings change. A held ticket is not dropped here; it is
    /// released on the normal take-completion path or `MediaResume`.
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// True while an engage id is active (even if a slow pause is still
    /// finishing in the background). Used by the controller to decide whether
    /// this take has media to give back.
    pub fn engaged(&self) -> bool {
        lock_std(&self.engaged).is_some()
    }

    /// Where the ticket lives, for diagnostics and tests.
    pub fn ticket_path(&self) -> &Path {
        &self.path
    }

    /// The ticket currently on disk, if any. A corrupt or future-version
    /// ticket is removed and reported as absent.
    pub fn ticket(&self) -> Option<Ticket> {
        self.read_ticket()
    }

    /// Pause the playing players and write the ticket. Returns whether
    /// anything is held.
    pub async fn engage(&self) -> bool {
        let Some(id) = self.begin() else {
            return false;
        };
        self.engage_with(id).await
    }

    /// Pause the playing players and wait for the confirmation, bounded.
    pub async fn engage_and_wait(&self, wait: Duration) {
        if !self.enabled {
            return;
        }
        let Some(id) = self.begin() else {
            return;
        };
        let this = self.clone();
        let task = tokio::spawn(async move {
            this.engage_with(id).await;
        });
        let _ = tokio::time::timeout(wait, task).await;
    }

    fn begin(&self) -> Option<String> {
        if !self.enabled {
            return None;
        }
        let id = new_id();
        *lock_std(&self.engaged) = Some(id.clone());
        Some(id)
    }

    async fn engage_with(&self, id: String) -> bool {
        let _guard = self.lock.lock().await;
        let previous = self.read_ticket();
        let players = self.backend.players().await;

        let mut held: Vec<HeldPlayer> = Vec::new();
        if let Some(previous) = &previous {
            for entry in &previous.players {
                if let Some(state) = players.iter().find(|player| player.bus == entry.bus) {
                    if still_held(state, &entry.hold) {
                        held.push(entry.clone());
                    }
                }
            }
        }

        let mut candidates: Vec<PlayerState> = players
            .iter()
            .filter(|player| player.playback == Playback::Playing)
            .filter(|player| !held.iter().any(|entry| entry.bus == player.bus))
            .filter(|player| player.can_pause || player.volume.is_some())
            .cloned()
            .collect();

        let mut paused: HashSet<String> = HashSet::new();
        for player in &candidates {
            if player.can_pause && self.backend.pause(&player.bus).await {
                paused.insert(player.bus.clone());
            }
        }
        let paused_requested = !paused.is_empty();
        if paused_requested && !self.verify.is_zero() {
            tokio::time::sleep(self.verify).await;
        }

        for player in candidates.drain(..) {
            let state = self.backend.state(&player.bus).await;
            // A player that answered `Pause` but then missed the verification
            // read is treated as paused: muting it would leave it silent while
            // the ticket says `Muted`, which has no `Play` to come back from.
            let playback = match &state {
                Some(state) => state.playback,
                None if paused.contains(&player.bus) => Playback::Paused,
                None => Playback::Playing,
            };
            if playback == Playback::Paused {
                held.push(HeldPlayer {
                    bus: player.bus,
                    identity: player.identity,
                    title: player.title,
                    hold: Hold::Paused,
                });
                continue;
            }
            let volume = state
                .as_ref()
                .and_then(|state| state.volume)
                .or(player.volume);
            let Some(volume) = volume.filter(|volume| *volume > VOLUME_EPSILON) else {
                continue;
            };
            if self.backend.set_volume(&player.bus, 0.0).await {
                held.push(HeldPlayer {
                    bus: player.bus,
                    identity: player.identity,
                    title: player.title,
                    hold: Hold::Muted { volume },
                });
            }
        }

        if held.is_empty() {
            self.remove_ticket();
            self.clear_engaged(Some(&id));
            return false;
        }

        let ticket = Ticket::new(id.clone(), held);
        if self.write_ticket(&ticket).is_err() {
            // Without a ticket there is nothing to recover from, so give the
            // players back instead of leaving them silent.
            for entry in &ticket.players {
                self.release_one(entry).await;
            }
            self.clear_engaged(Some(&id));
            return false;
        }
        true
    }

    /// Give the recorded players back and remove the ticket.
    ///
    /// `expect` makes the release conditional on the ticket id: a debounce
    /// timer from an earlier dictation must not resume a later one. Pass
    /// `None` for a manual or recovery release.
    pub async fn release(&self, expect: Option<&str>) -> bool {
        let _guard = self.lock.lock().await;
        let Some(ticket) = self.read_ticket() else {
            self.clear_engaged(expect);
            return false;
        };
        if let Some(expect) = expect {
            if ticket.id != expect {
                return false;
            }
        }
        for entry in &ticket.players {
            self.release_one(entry).await;
        }
        self.remove_ticket();
        self.clear_engaged(Some(&ticket.id));
        true
    }

    /// Schedule [`Media::release`] after `delay`, unless another dictation
    /// replaces the ticket first.
    ///
    /// Releasing is cleanup, not new pause behaviour: it must still run when
    /// `pause_media` was turned off while the delay was pending (or before the
    /// scheduler was called), otherwise the held players would stay silent
    /// until a crash-recovery start. Only `engage`/`engage_and_wait` check the
    /// enabled flag.
    pub fn release_after(&self, delay: Duration) {
        let Some(id) = lock_std(&self.engaged).clone() else {
            return;
        };
        let this = self.clone();
        tokio::spawn(async move {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            this.release(Some(&id)).await;
        });
    }

    /// Release a ticket left behind by a crash or a stopped daemon. Runs even
    /// when the feature is disabled: it is cleanup, not new behaviour.
    pub async fn recover(&self) -> bool {
        self.release(None).await
    }

    /// The players the ticket still holds, for status and the tray. Players
    /// the user has already resumed are left out.
    pub async fn status(&self) -> Option<Vec<HeldPlayer>> {
        let ticket = self.read_ticket()?;
        let mut held = Vec::new();
        for entry in ticket.players {
            let Some(state) = self.backend.state(&entry.bus).await else {
                continue;
            };
            if still_held(&state, &entry.hold) {
                held.push(entry);
            }
        }
        (!held.is_empty()).then_some(held)
    }

    /// Status summaries (identity + paused/muted mode) for the door contract.
    pub async fn summaries(&self) -> Vec<HeldPlayerSummary> {
        self.status()
            .await
            .unwrap_or_default()
            .iter()
            .map(HeldPlayer::summary)
            .collect()
    }

    /// Ticket-only summaries without querying players (cheap, for startup).
    pub fn ticket_summaries(&self) -> Vec<HeldPlayerSummary> {
        self.read_ticket()
            .map(|ticket| ticket.summaries())
            .unwrap_or_default()
    }

    async fn release_one(&self, entry: &HeldPlayer) {
        let Some(state) = self.backend.state(&entry.bus).await else {
            return;
        };
        match &entry.hold {
            Hold::Paused => {
                if state.playback != Playback::Paused {
                    return;
                }
                if let (Some(held), Some(current)) = (&entry.title, &state.title) {
                    if held != current {
                        return;
                    }
                }
                self.backend.play(&entry.bus).await;
            }
            Hold::Muted { volume } => {
                let silent = state.volume.is_none_or(|current| current <= VOLUME_EPSILON);
                if !silent {
                    return;
                }
                self.backend.set_volume(&entry.bus, *volume).await;
            }
        }
    }

    fn clear_engaged(&self, id: Option<&str>) {
        let mut engaged = lock_std(&self.engaged);
        let matches = match (engaged.as_deref(), id) {
            (Some(current), Some(id)) => current == id,
            (_, None) => true,
            _ => false,
        };
        if matches {
            *engaged = None;
        }
    }

    fn read_ticket(&self) -> Option<Ticket> {
        let text = fs::read_to_string(&self.path).ok()?;
        match serde_json::from_str::<Ticket>(&text) {
            Ok(ticket) if ticket.version == TICKET_VERSION => Some(ticket),
            Ok(_) | Err(_) => {
                let _ = fs::remove_file(&self.path);
                None
            }
        }
    }

    fn write_ticket(&self, ticket: &Ticket) -> io::Result<()> {
        let parent = self
            .path
            .parent()
            .ok_or_else(|| io::Error::other("ticket path has no parent"))?;
        fs::create_dir_all(parent)?;
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;

        let temp = self.path.with_extension("json.tmp");
        let _ = fs::remove_file(&temp);
        {
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temp)?;
            let text = serde_json::to_string(ticket).map_err(io::Error::other)?;
            file.write_all(text.as_bytes())?;
            file.write_all(b"\n")?;
            file.sync_all()?;
        }
        fs::rename(&temp, &self.path)?;
        fs::set_permissions(&self.path, fs::Permissions::from_mode(0o600))?;
        Ok(())
    }

    fn remove_ticket(&self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn still_held(state: &PlayerState, hold: &Hold) -> bool {
    match hold {
        Hold::Paused => state.playback == Playback::Paused,
        Hold::Muted { .. } => state.volume.is_none_or(|volume| volume <= VOLUME_EPSILON),
    }
}

fn new_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    format!("{nanos}-{}", std::process::id())
}

fn lock_std<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_summaries_are_identity_and_mode_only() {
        let held = HeldPlayer {
            bus: "org.mpris.MediaPlayer2.spotify".to_string(),
            identity: "Spotify".to_string(),
            title: Some("Secret Track".to_string()),
            hold: Hold::Paused,
        };
        let summary = held.summary();
        assert_eq!(summary.identity, "Spotify");
        assert_eq!(summary.mode, "paused");
        let json = serde_json::to_string(&summary).unwrap();
        assert!(!json.contains("Secret Track"));
        assert!(!json.contains("org.mpris"));
        let muted = HeldPlayer {
            hold: Hold::Muted { volume: 0.5 },
            ..held
        };
        assert_eq!(muted.summary().mode, "muted");
    }
}
