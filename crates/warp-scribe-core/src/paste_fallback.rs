//! Guarded no-input-context paste fallback over wlroots foreign-toplevel and
//! virtual-keyboard protocols (T06 gate).
//!
//! This is the gate prototype. The target tracking and guard logic is pure and
//! unit-tested without a compositor; the Wayland client backend lives behind
//! it. The gate is not approved for production until the owner-assisted live
//! matrix in `docs/adr/0004-paste-focus.md` passes. Until then callers must
//! keep no-input-context cases clipboard-only; no blind paste is enabled by
//! this module.
//!
//! Safety rules implemented here:
//! - the active external toplevel is tracked through the wlroots
//!   foreign-toplevel protocol (no `hyprctl`, Hyprland IPC or Omarchy helper);
//! - Warp Scribe's own windows (app-id `warp-scribe*`) are never targets;
//! - a target is captured at take start and verified again at paste time,
//!   including a focus epoch so any activation change in between refuses the
//!   paste;
//! - exactly one Ctrl+V (or Ctrl+Shift+V for terminal app-ids) is sent through
//!   the wlroots virtual-keyboard protocol, followed by modifier release;
//! - missing protocols or a missing Wayland session return a named error and
//!   never fall back to a blind paste.

use std::collections::{BTreeMap, BTreeSet};

use thiserror::Error;

/// Warp Scribe's own Wayland app ids. Any prefix match is treated as ours and
/// is never a paste target.
pub const OWN_APP_ID_PREFIXES: &[&str] = &["warp-scribe", "warp_scribe"];
pub const OWN_APP_IDS: &[&str] = &[
    "dev.warp-suite.warpscribe",
    "io.github.enginkirmaci.warpscribe",
];

/// Known terminal app ids (matched case-insensitively). These receive
/// Ctrl+Shift+V instead of Ctrl+V.
pub const TERMINAL_APP_IDS: &[&str] = &[
    "alacritty",
    "com.gexperts.tilix",
    "com.mitchellh.ghostty",
    "contour",
    "dev.warp.warp",
    "foot",
    "ghostty",
    "gnome-terminal",
    "gnome-terminal-server",
    "io.elementary.terminal",
    "kgx",
    "kitty",
    "konsole",
    "org.codeberg.dnkl.foot",
    "org.contour.contour",
    "org.gnome.console",
    "org.gnome.terminal",
    "org.kde.konsole",
    "org.wezfurlong.wezterm",
    "qterminal",
    "rxvt",
    "sakura",
    "st",
    "st-256color",
    "terminator",
    "terminology",
    "tilix",
    "urxvt",
    "uxterm",
    "warp-terminal",
    "wezterm",
    "xterm",
];

/// The three globals this fallback needs from the compositor.
pub const REQUIRED_PROTOCOLS: [&str; 3] = [
    "wl_seat",
    "zwlr_foreign_toplevel_manager_v1",
    "zwp_virtual_keyboard_manager_v1",
];

/// Linux evdev keycode for the `v` key (wl_keyboard-style keycode; xkbcommon
/// adds the +8 offset internally).
pub const EVDEV_KEY_V: u32 = 47;

/// How long the synthetic `v` press is held before its release.
#[cfg(target_os = "linux")]
const KEY_PRESS_HOLD_MS: u64 = 10;

pub fn is_own_app_id(app_id: &str) -> bool {
    let normalized = app_id.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return false;
    }
    OWN_APP_ID_PREFIXES
        .iter()
        .any(|prefix| normalized.starts_with(prefix))
        || OWN_APP_IDS.iter().any(|own| normalized == *own)
}

pub fn is_terminal_app_id(app_id: &str) -> bool {
    let normalized = app_id.trim().to_ascii_lowercase();
    TERMINAL_APP_IDS
        .iter()
        .any(|terminal| normalized == *terminal)
}

fn is_own_window(app_id: &str, title: &str) -> bool {
    // The app sets app_id = "warp-scribe" on its main window and overlay. The
    // empty-app-id title fallback protects against a window that failed to set
    // an app id; a real terminal titled "Warp Scribe ..." with no app id is
    // refused rather than risking injection into our own UI.
    is_own_app_id(app_id)
        || (app_id.trim().is_empty()
            && title.trim().to_ascii_lowercase().starts_with("warp scribe"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasteChord {
    CtrlV,
    CtrlShiftV,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasteTarget {
    /// Opaque foreign-toplevel handle id (stable while the toplevel exists).
    pub handle: u64,
    pub app_id: String,
    pub title: String,
    pub terminal: bool,
    /// Set from the tracker's focus epoch at capture time. Any activation
    /// change after capture changes the epoch and refuses the paste.
    pub focus_epoch: u64,
}

impl PasteTarget {
    pub fn chord(&self) -> PasteChord {
        if self.terminal {
            PasteChord::CtrlShiftV
        } else {
            PasteChord::CtrlV
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActiveTarget {
    /// No toplevel is reported active (for example a layer-shell overlay or
    /// lock screen has focus).
    None,
    /// Exactly one external toplevel is active.
    External(PasteTarget),
    /// An active toplevel belongs to Warp Scribe. Never paste anywhere.
    OwnWindow,
    /// More than one external toplevel is reported active. Refuse rather than
    /// guess.
    Ambiguous,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToplevelEvent<'a> {
    Created { handle: u64 },
    Title { handle: u64, title: &'a str },
    AppId { handle: u64, app_id: &'a str },
    Activated { handle: u64, activated: bool },
    Done { handle: u64 },
    Closed { handle: u64 },
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct ToplevelProps {
    app_id: String,
    title: String,
    activated: bool,
}

#[derive(Debug, Default, Clone)]
struct ToplevelEntry {
    committed: ToplevelProps,
    pending: ToplevelProps,
}

/// Pure tracker for the active external toplevel. Events arrive in
/// foreign-toplevel protocol order; properties are committed atomically on
/// `Done`, exactly as the protocol promises.
#[derive(Debug, Default, Clone)]
pub struct ToplevelTracker {
    entries: BTreeMap<u64, ToplevelEntry>,
    active: BTreeSet<u64>,
    focus_epoch: u64,
}

impl ToplevelTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn apply(&mut self, event: ToplevelEvent<'_>) {
        match event {
            ToplevelEvent::Created { handle } => {
                self.entries.insert(handle, ToplevelEntry::default());
            }
            ToplevelEvent::Title { handle, title } => {
                if let Some(entry) = self.entries.get_mut(&handle) {
                    entry.pending.title = title.to_owned();
                }
            }
            ToplevelEvent::AppId { handle, app_id } => {
                if let Some(entry) = self.entries.get_mut(&handle) {
                    entry.pending.app_id = app_id.to_owned();
                }
            }
            ToplevelEvent::Activated { handle, activated } => {
                if let Some(entry) = self.entries.get_mut(&handle) {
                    entry.pending.activated = activated;
                }
            }
            ToplevelEvent::Done { handle } => {
                let Some(entry) = self.entries.get_mut(&handle) else {
                    return;
                };
                if entry.pending == entry.committed {
                    return;
                }
                let was_active = entry.committed.activated;
                entry.committed = entry.pending.clone();
                let is_active = entry.committed.activated;
                if was_active != is_active {
                    if is_active {
                        self.active.insert(handle);
                    } else {
                        self.active.remove(&handle);
                    }
                    self.focus_epoch = self.focus_epoch.wrapping_add(1);
                }
            }
            ToplevelEvent::Closed { handle } => {
                if self.entries.remove(&handle).is_some() && self.active.remove(&handle) {
                    self.focus_epoch = self.focus_epoch.wrapping_add(1);
                }
            }
        }
    }

    pub fn focus_epoch(&self) -> u64 {
        self.focus_epoch
    }

    pub fn active_external(&self) -> ActiveTarget {
        if self.active.is_empty() {
            return ActiveTarget::None;
        }
        if self.active.iter().any(|handle| {
            self.entries
                .get(handle)
                .map(|entry| is_own_window(&entry.committed.app_id, &entry.committed.title))
                .unwrap_or(false)
        }) {
            return ActiveTarget::OwnWindow;
        }
        if self.active.len() > 1 {
            return ActiveTarget::Ambiguous;
        }
        let Some(handle) = self.active.iter().next().copied() else {
            return ActiveTarget::None;
        };
        let Some(entry) = self.entries.get(&handle) else {
            return ActiveTarget::None;
        };
        let app_id = entry.committed.app_id.clone();
        let terminal = is_terminal_app_id(&app_id);
        ActiveTarget::External(PasteTarget {
            handle,
            app_id,
            title: entry.committed.title.clone(),
            terminal,
            focus_epoch: self.focus_epoch,
        })
    }
}

pub trait TargetProbe {
    fn active_target(&mut self) -> Result<ActiveTarget, PasteError>;
}

impl TargetProbe for ToplevelTracker {
    fn active_target(&mut self) -> Result<ActiveTarget, PasteError> {
        Ok(self.active_external())
    }
}

pub trait KeyInjector {
    /// Inject exactly one paste chord and release every modifier it pressed.
    fn inject_chord(&mut self, chord: PasteChord) -> Result<(), PasteError>;
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PasteError {
    #[error("no Wayland session is available")]
    WaylandUnavailable,
    #[error("required Wayland protocol is missing: {0}")]
    ProtocolUnavailable(&'static str),
    #[error("no active external toplevel")]
    NoActiveTarget,
    #[error("the active toplevel belongs to Warp Scribe")]
    OwnWindowActive,
    #[error("more than one toplevel is reported active")]
    AmbiguousActiveWindow,
    #[error("the active toplevel changed since the target was captured")]
    TargetChanged,
    #[error("the virtual-keyboard keymap could not be prepared")]
    KeymapUnavailable,
    #[error("Wayland protocol error: {0}")]
    Wayland(String),
    #[error("virtual-keyboard injection failed: {0}")]
    InjectionFailed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasteOutcome {
    pub target: PasteTarget,
    pub chord: PasteChord,
}

/// One step of the virtual-keyboard chord. Kept as a pure plan so tests can
/// assert there is exactly one key press/release and a final modifier release.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InjectionStep {
    Modifiers { depressed: u32 },
    Key { keycode: u32, pressed: bool },
}

pub fn chord_modifier_mask(chord: PasteChord, ctrl_mask: u32, shift_mask: u32) -> u32 {
    match chord {
        PasteChord::CtrlV => ctrl_mask,
        PasteChord::CtrlShiftV => ctrl_mask | shift_mask,
    }
}

/// The single paste chord: modifiers down, one `v` press, one `v` release,
/// modifiers up. `v` is the only key sent.
pub fn chord_steps(chord: PasteChord, ctrl_mask: u32, shift_mask: u32) -> [InjectionStep; 4] {
    let depressed = chord_modifier_mask(chord, ctrl_mask, shift_mask);
    [
        InjectionStep::Modifiers { depressed },
        InjectionStep::Key {
            keycode: EVDEV_KEY_V,
            pressed: true,
        },
        InjectionStep::Key {
            keycode: EVDEV_KEY_V,
            pressed: false,
        },
        InjectionStep::Modifiers { depressed: 0 },
    ]
}

/// Decode the foreign-toplevel `state` array (u32 values in native endianness)
/// and report whether the `activated` state (2) is set.
pub fn state_has_activated(bytes: &[u8]) -> bool {
    bytes
        .chunks_exact(4)
        .any(|chunk| u32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) == 2)
}

/// Names from `REQUIRED_PROTOCOLS` that are absent from an advertised global
/// list. Used both by `connect` and by the protocol-absence tests.
pub fn missing_protocols<'a>(advertised: impl IntoIterator<Item = &'a str>) -> Vec<&'static str> {
    let advertised: Vec<&str> = advertised.into_iter().collect();
    REQUIRED_PROTOCOLS
        .iter()
        .copied()
        .filter(|required| !advertised.iter().any(|name| name == required))
        .collect()
}

pub fn capture_from_active(active: ActiveTarget) -> Result<PasteTarget, PasteError> {
    match active {
        ActiveTarget::External(target) => Ok(target),
        ActiveTarget::OwnWindow => Err(PasteError::OwnWindowActive),
        ActiveTarget::None => Err(PasteError::NoActiveTarget),
        ActiveTarget::Ambiguous => Err(PasteError::AmbiguousActiveWindow),
    }
}

/// Capture the external target at take start. Refuses with a named error when
/// there is no target, our own window is active, or activation is ambiguous.
pub fn capture_target<P: TargetProbe>(probe: &mut P) -> Result<PasteTarget, PasteError> {
    capture_from_active(probe.active_target()?)
}

/// Verify that `target` is still the active external toplevel with the same
/// focus epoch. Title changes are allowed (terminal titles change constantly);
/// handle, app-id, terminal classification and focus epoch must match.
pub fn verify_active(target: &PasteTarget, active: &ActiveTarget) -> Result<(), PasteError> {
    match active {
        ActiveTarget::None => Err(PasteError::TargetChanged),
        ActiveTarget::OwnWindow => Err(PasteError::OwnWindowActive),
        ActiveTarget::Ambiguous => Err(PasteError::AmbiguousActiveWindow),
        ActiveTarget::External(current) => {
            if current.handle == target.handle
                && current.app_id == target.app_id
                && current.terminal == target.terminal
                && current.focus_epoch == target.focus_epoch
            {
                Ok(())
            } else {
                Err(PasteError::TargetChanged)
            }
        }
    }
}

/// Pure guarded paste seam: re-probe the target, refuse on any change or own
/// window, then call the injector exactly once with the chord.
pub fn guarded_paste<P: TargetProbe, I: KeyInjector>(
    probe: &mut P,
    injector: &mut I,
    target: &PasteTarget,
) -> Result<PasteOutcome, PasteError> {
    let active = probe.active_target()?;
    verify_active(target, &active)?;
    injector.inject_chord(target.chord())?;
    Ok(PasteOutcome {
        target: target.clone(),
        chord: target.chord(),
    })
}

#[cfg(target_os = "linux")]
mod wayland_backend {
    use super::{
        ActiveTarget, EVDEV_KEY_V, InjectionStep, KEY_PRESS_HOLD_MS, PasteError, PasteOutcome,
        PasteTarget, TargetProbe, ToplevelEvent, ToplevelTracker, capture_from_active, chord_steps,
        missing_protocols, state_has_activated, verify_active,
    };
    use std::collections::HashMap;
    use std::io::{Seek, SeekFrom, Write};
    use std::os::fd::{AsFd, BorrowedFd};
    use std::sync::Arc;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};
    use wayland_client::backend::protocol::{
        AllowNull, Argument, ArgumentType, Interface, Message, MessageDesc, same_interface,
        wl_interface, wl_message,
    };
    use wayland_client::backend::smallvec::SmallVec;
    use wayland_client::backend::{InvalidId, ObjectData, ObjectId, WeakBackend};
    use wayland_client::protocol::wl_registry::{self, WlRegistry};
    use wayland_client::protocol::wl_seat::WlSeat;
    use wayland_client::{
        Connection, Dispatch, DispatchError, EventQueue, Proxy, QueueHandle, event_created_child,
    };
    use wayland_protocols_wlr::foreign_toplevel::v1::client::zwlr_foreign_toplevel_handle_v1::{
        self as handle_iface, ZwlrForeignToplevelHandleV1,
    };
    use wayland_protocols_wlr::foreign_toplevel::v1::client::zwlr_foreign_toplevel_manager_v1::{
        self as manager_iface, ZwlrForeignToplevelManagerV1,
    };
    use xkbcommon::xkb::{self, Context, Keymap};

    // The wlroots virtual keyboard protocol is not in wayland-protocols-wlr
    // 0.3.12. These are the interface descriptors and minimal client proxies
    // generated from wlr-virtual-keyboard-unstable-v1.xml, kept local so no
    // manifest change is needed. Only the requests we use are exposed.
    #[allow(dead_code, non_upper_case_globals)]
    mod vk {
        use super::{
            AllowNull, Arc, Argument, ArgumentType, BorrowedFd, Connection, Dispatch,
            DispatchError, Interface, InvalidId, Message, MessageDesc, ObjectData, ObjectId, Proxy,
            QueueHandle, SmallVec, WeakBackend, same_interface, wl_interface, wl_message,
        };
        use std::fmt;
        use std::ptr::null;
        use wayland_client::protocol::__interfaces::{WL_SEAT_INTERFACE, wl_seat_interface};

        struct SyncWrapper<T>(T);
        unsafe impl<T> Sync for SyncWrapper<T> {}

        static TYPES_NULL: SyncWrapper<[*const wl_interface; 4]> =
            SyncWrapper([null::<wl_interface>(); 4]);

        pub static ZWP_VIRTUAL_KEYBOARD_V1_INTERFACE: Interface = Interface {
            name: "zwp_virtual_keyboard_v1",
            version: 1,
            requests: &[
                MessageDesc {
                    name: "keymap",
                    signature: &[ArgumentType::Uint, ArgumentType::Fd, ArgumentType::Uint],
                    since: 1,
                    is_destructor: false,
                    child_interface: None,
                    arg_interfaces: &[],
                },
                MessageDesc {
                    name: "key",
                    signature: &[ArgumentType::Uint, ArgumentType::Uint, ArgumentType::Uint],
                    since: 1,
                    is_destructor: false,
                    child_interface: None,
                    arg_interfaces: &[],
                },
                MessageDesc {
                    name: "modifiers",
                    signature: &[
                        ArgumentType::Uint,
                        ArgumentType::Uint,
                        ArgumentType::Uint,
                        ArgumentType::Uint,
                    ],
                    since: 1,
                    is_destructor: false,
                    child_interface: None,
                    arg_interfaces: &[],
                },
                MessageDesc {
                    name: "destroy",
                    signature: &[],
                    since: 1,
                    is_destructor: true,
                    child_interface: None,
                    arg_interfaces: &[],
                },
            ],
            events: &[],
            c_ptr: Some(&zwp_virtual_keyboard_v1_interface),
        };

        static ZWP_VIRTUAL_KEYBOARD_V1_REQUESTS: SyncWrapper<[wl_message; 4]> = SyncWrapper([
            wl_message {
                name: b"keymap\0" as *const u8 as *const std::os::raw::c_char,
                signature: b"uhu\0" as *const u8 as *const std::os::raw::c_char,
                types: TYPES_NULL.0.as_ptr(),
            },
            wl_message {
                name: b"key\0" as *const u8 as *const std::os::raw::c_char,
                signature: b"uuu\0" as *const u8 as *const std::os::raw::c_char,
                types: TYPES_NULL.0.as_ptr(),
            },
            wl_message {
                name: b"modifiers\0" as *const u8 as *const std::os::raw::c_char,
                signature: b"uuuu\0" as *const u8 as *const std::os::raw::c_char,
                types: TYPES_NULL.0.as_ptr(),
            },
            wl_message {
                name: b"destroy\0" as *const u8 as *const std::os::raw::c_char,
                signature: b"\0" as *const u8 as *const std::os::raw::c_char,
                types: TYPES_NULL.0.as_ptr(),
            },
        ]);

        pub static zwp_virtual_keyboard_v1_interface: wl_interface = wl_interface {
            name: b"zwp_virtual_keyboard_v1\0" as *const u8 as *const std::os::raw::c_char,
            version: 1,
            request_count: 4,
            requests: ZWP_VIRTUAL_KEYBOARD_V1_REQUESTS.0.as_ptr(),
            event_count: 0,
            events: null::<wl_message>(),
        };

        pub static ZWP_VIRTUAL_KEYBOARD_MANAGER_V1_INTERFACE: Interface = Interface {
            name: "zwp_virtual_keyboard_manager_v1",
            version: 1,
            requests: &[MessageDesc {
                name: "create_virtual_keyboard",
                signature: &[ArgumentType::Object(AllowNull::No), ArgumentType::NewId],
                since: 1,
                is_destructor: false,
                child_interface: Some(&ZWP_VIRTUAL_KEYBOARD_V1_INTERFACE),
                arg_interfaces: &[&WL_SEAT_INTERFACE],
            }],
            events: &[],
            c_ptr: Some(&zwp_virtual_keyboard_manager_v1_interface),
        };

        static ZWP_VIRTUAL_KEYBOARD_MANAGER_V1_REQUESTS_CREATE_TYPES: SyncWrapper<
            [*const wl_interface; 2],
        > = SyncWrapper([
            &wl_seat_interface as *const wl_interface,
            &zwp_virtual_keyboard_v1_interface as *const wl_interface,
        ]);

        static ZWP_VIRTUAL_KEYBOARD_MANAGER_V1_REQUESTS: SyncWrapper<[wl_message; 1]> =
            SyncWrapper([wl_message {
                name: b"create_virtual_keyboard\0" as *const u8 as *const std::os::raw::c_char,
                signature: b"on\0" as *const u8 as *const std::os::raw::c_char,
                types: ZWP_VIRTUAL_KEYBOARD_MANAGER_V1_REQUESTS_CREATE_TYPES
                    .0
                    .as_ptr(),
            }]);

        pub static zwp_virtual_keyboard_manager_v1_interface: wl_interface = wl_interface {
            name: b"zwp_virtual_keyboard_manager_v1\0" as *const u8 as *const std::os::raw::c_char,
            version: 1,
            request_count: 1,
            requests: ZWP_VIRTUAL_KEYBOARD_MANAGER_V1_REQUESTS.0.as_ptr(),
            event_count: 0,
            events: null::<wl_message>(),
        };

        pub mod zwp_virtual_keyboard_v1 {
            use super::*;

            #[derive(Debug, Clone, Copy, PartialEq, Eq)]
            #[repr(u32)]
            pub enum Error {
                NoKeymap = 0,
            }

            #[derive(Debug)]
            pub enum Event {}

            #[derive(Debug)]
            pub enum Request<'a> {
                Keymap {
                    format: u32,
                    fd: BorrowedFd<'a>,
                    size: u32,
                },
                Key {
                    time: u32,
                    key: u32,
                    state: u32,
                },
                Modifiers {
                    mods_depressed: u32,
                    mods_latched: u32,
                    mods_locked: u32,
                    group: u32,
                },
                Destroy,
            }

            #[derive(Clone)]
            pub struct ZwpVirtualKeyboardV1 {
                id: ObjectId,
                version: u32,
                data: Option<Arc<dyn ObjectData>>,
                backend: WeakBackend,
            }

            impl fmt::Debug for ZwpVirtualKeyboardV1 {
                fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.debug_struct("ZwpVirtualKeyboardV1")
                        .field("id", &self.id)
                        .field("version", &self.version)
                        .finish()
                }
            }

            impl Proxy for ZwpVirtualKeyboardV1 {
                type Event = Event;
                type Request<'request> = Request<'request>;

                fn interface() -> &'static Interface {
                    &super::ZWP_VIRTUAL_KEYBOARD_V1_INTERFACE
                }
                fn id(&self) -> ObjectId {
                    self.id.clone()
                }
                fn version(&self) -> u32 {
                    self.version
                }
                fn data<U: Send + Sync + 'static>(&self) -> Option<&U> {
                    self.data
                        .as_ref()
                        .and_then(|arc| arc.data_as_any().downcast_ref::<U>())
                }
                fn object_data(&self) -> Option<&Arc<dyn ObjectData>> {
                    self.data.as_ref()
                }
                fn backend(&self) -> &WeakBackend {
                    &self.backend
                }
                fn send_request(&self, req: Self::Request<'_>) -> Result<(), InvalidId> {
                    let conn = Connection::from_backend(self.backend.upgrade().ok_or(InvalidId)?);
                    let id = conn.send_request(self, req, None)?;
                    if !id.is_null() {
                        return Err(InvalidId);
                    }
                    Ok(())
                }
                fn send_constructor<I: Proxy>(
                    &self,
                    req: Self::Request<'_>,
                    data: Arc<dyn ObjectData>,
                ) -> Result<I, InvalidId> {
                    let conn = Connection::from_backend(self.backend.upgrade().ok_or(InvalidId)?);
                    let id = conn.send_request(self, req, Some(data))?;
                    Proxy::from_id(&conn, id)
                }
                fn from_id(conn: &Connection, id: ObjectId) -> Result<Self, InvalidId> {
                    if !same_interface(id.interface(), Self::interface()) && !id.is_null() {
                        return Err(InvalidId);
                    }
                    let version = conn
                        .object_info(id.clone())
                        .map(|info| info.version)
                        .unwrap_or(0);
                    let data = conn.get_object_data(id.clone()).ok();
                    let backend = conn.backend().downgrade();
                    Ok(Self {
                        id,
                        version,
                        data,
                        backend,
                    })
                }
                fn inert(backend: WeakBackend) -> Self {
                    Self {
                        id: ObjectId::null(),
                        version: 0,
                        data: None,
                        backend,
                    }
                }
                fn parse_event(
                    conn: &Connection,
                    msg: Message<ObjectId, std::os::fd::OwnedFd>,
                ) -> Result<(Self, Self::Event), DispatchError> {
                    let _me = Self::from_id(conn, msg.sender_id.clone()).unwrap();
                    Err(DispatchError::BadMessage {
                        sender_id: msg.sender_id,
                        interface: Self::interface().name,
                        opcode: msg.opcode,
                    })
                }
                fn write_request<'a>(
                    &self,
                    _conn: &Connection,
                    req: Self::Request<'a>,
                ) -> Result<
                    (
                        Message<ObjectId, BorrowedFd<'a>>,
                        Option<(&'static Interface, u32)>,
                    ),
                    InvalidId,
                > {
                    match req {
                        Request::Keymap { format, fd, size } => {
                            let mut args = SmallVec::new();
                            args.push(Argument::Uint(format));
                            args.push(Argument::Fd(fd));
                            args.push(Argument::Uint(size));
                            Ok((
                                Message {
                                    sender_id: self.id.clone(),
                                    opcode: 0,
                                    args,
                                },
                                None,
                            ))
                        }
                        Request::Key { time, key, state } => {
                            let mut args = SmallVec::new();
                            args.push(Argument::Uint(time));
                            args.push(Argument::Uint(key));
                            args.push(Argument::Uint(state));
                            Ok((
                                Message {
                                    sender_id: self.id.clone(),
                                    opcode: 1,
                                    args,
                                },
                                None,
                            ))
                        }
                        Request::Modifiers {
                            mods_depressed,
                            mods_latched,
                            mods_locked,
                            group,
                        } => {
                            let mut args = SmallVec::new();
                            args.push(Argument::Uint(mods_depressed));
                            args.push(Argument::Uint(mods_latched));
                            args.push(Argument::Uint(mods_locked));
                            args.push(Argument::Uint(group));
                            Ok((
                                Message {
                                    sender_id: self.id.clone(),
                                    opcode: 2,
                                    args,
                                },
                                None,
                            ))
                        }
                        Request::Destroy => Ok((
                            Message {
                                sender_id: self.id.clone(),
                                opcode: 3,
                                args: SmallVec::new(),
                            },
                            None,
                        )),
                    }
                }
            }

            impl ZwpVirtualKeyboardV1 {
                fn send(&self, request: Request<'_>) {
                    let _ = <Self as Proxy>::send_request(self, request);
                }

                pub fn keymap(&self, format: u32, fd: BorrowedFd<'_>, size: u32) {
                    self.send(Request::Keymap { format, fd, size });
                }

                pub fn key(&self, time: u32, key: u32, state: u32) {
                    self.send(Request::Key { time, key, state });
                }

                pub fn modifiers(
                    &self,
                    mods_depressed: u32,
                    mods_latched: u32,
                    mods_locked: u32,
                    group: u32,
                ) {
                    self.send(Request::Modifiers {
                        mods_depressed,
                        mods_latched,
                        mods_locked,
                        group,
                    });
                }

                pub fn destroy(&self) {
                    self.send(Request::Destroy);
                }
            }
        }

        pub mod zwp_virtual_keyboard_manager_v1 {
            use super::*;
            use wayland_client::protocol::wl_seat::WlSeat;

            #[derive(Debug, Clone, Copy, PartialEq, Eq)]
            #[repr(u32)]
            pub enum Error {
                Unauthorized = 0,
            }

            #[derive(Debug)]
            pub enum Event {}

            #[derive(Debug)]
            pub enum Request {
                CreateVirtualKeyboard { seat: WlSeat },
            }

            #[derive(Clone)]
            pub struct ZwpVirtualKeyboardManagerV1 {
                id: ObjectId,
                version: u32,
                data: Option<Arc<dyn ObjectData>>,
                backend: WeakBackend,
            }

            impl fmt::Debug for ZwpVirtualKeyboardManagerV1 {
                fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.debug_struct("ZwpVirtualKeyboardManagerV1")
                        .field("id", &self.id)
                        .field("version", &self.version)
                        .finish()
                }
            }

            impl Proxy for ZwpVirtualKeyboardManagerV1 {
                type Event = Event;
                type Request<'request> = Request;

                fn interface() -> &'static Interface {
                    &super::ZWP_VIRTUAL_KEYBOARD_MANAGER_V1_INTERFACE
                }
                fn id(&self) -> ObjectId {
                    self.id.clone()
                }
                fn version(&self) -> u32 {
                    self.version
                }
                fn data<U: Send + Sync + 'static>(&self) -> Option<&U> {
                    self.data
                        .as_ref()
                        .and_then(|arc| arc.data_as_any().downcast_ref::<U>())
                }
                fn object_data(&self) -> Option<&Arc<dyn ObjectData>> {
                    self.data.as_ref()
                }
                fn backend(&self) -> &WeakBackend {
                    &self.backend
                }
                fn send_request(&self, req: Self::Request<'_>) -> Result<(), InvalidId> {
                    let conn = Connection::from_backend(self.backend.upgrade().ok_or(InvalidId)?);
                    let id = conn.send_request(self, req, None)?;
                    if !id.is_null() {
                        return Err(InvalidId);
                    }
                    Ok(())
                }
                fn send_constructor<I: Proxy>(
                    &self,
                    req: Self::Request<'_>,
                    data: Arc<dyn ObjectData>,
                ) -> Result<I, InvalidId> {
                    let conn = Connection::from_backend(self.backend.upgrade().ok_or(InvalidId)?);
                    let id = conn.send_request(self, req, Some(data))?;
                    Proxy::from_id(&conn, id)
                }
                fn from_id(conn: &Connection, id: ObjectId) -> Result<Self, InvalidId> {
                    if !same_interface(id.interface(), Self::interface()) && !id.is_null() {
                        return Err(InvalidId);
                    }
                    let version = conn
                        .object_info(id.clone())
                        .map(|info| info.version)
                        .unwrap_or(0);
                    let data = conn.get_object_data(id.clone()).ok();
                    let backend = conn.backend().downgrade();
                    Ok(Self {
                        id,
                        version,
                        data,
                        backend,
                    })
                }
                fn inert(backend: WeakBackend) -> Self {
                    Self {
                        id: ObjectId::null(),
                        version: 0,
                        data: None,
                        backend,
                    }
                }
                fn parse_event(
                    conn: &Connection,
                    msg: Message<ObjectId, std::os::fd::OwnedFd>,
                ) -> Result<(Self, Self::Event), DispatchError> {
                    let _me = Self::from_id(conn, msg.sender_id.clone()).unwrap();
                    Err(DispatchError::BadMessage {
                        sender_id: msg.sender_id,
                        interface: Self::interface().name,
                        opcode: msg.opcode,
                    })
                }
                fn write_request<'a>(
                    &self,
                    conn: &Connection,
                    req: Self::Request<'a>,
                ) -> Result<
                    (
                        Message<ObjectId, BorrowedFd<'a>>,
                        Option<(&'static Interface, u32)>,
                    ),
                    InvalidId,
                > {
                    match req {
                        Request::CreateVirtualKeyboard { seat } => {
                            let my_info = conn.object_info(self.id())?;
                            let child_spec = Some((
                                <zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1 as Proxy>::interface(
                                ),
                                my_info.version,
                            ));
                            let mut args = SmallVec::new();
                            args.push(Argument::Object(Proxy::id(&seat)));
                            args.push(Argument::NewId(ObjectId::null()));
                            Ok((
                                Message {
                                    sender_id: self.id.clone(),
                                    opcode: 0,
                                    args,
                                },
                                child_spec,
                            ))
                        }
                    }
                }
            }

            impl ZwpVirtualKeyboardManagerV1 {
                pub fn create_virtual_keyboard<U: Send + Sync + 'static, D>(
                    &self,
                    seat: &WlSeat,
                    qh: &QueueHandle<D>,
                    udata: U,
                ) -> zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1
                where
                    D: Dispatch<zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1, U> + 'static,
                {
                    self.send_constructor(
                        Request::CreateVirtualKeyboard { seat: seat.clone() },
                        qh.make_data::<zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1, U>(udata),
                    )
                    .unwrap_or_else(|_| Proxy::inert(self.backend.clone()))
                }
            }
        }
    }

    use vk::zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1;
    use vk::zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1;

    fn wayland_error(error: wayland_client::backend::WaylandError) -> PasteError {
        PasteError::Wayland(error.to_string())
    }

    fn dispatch_error(error: DispatchError) -> PasteError {
        PasteError::Wayland(error.to_string())
    }

    fn now_ms() -> u32 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_millis() as u32)
            .unwrap_or(0)
    }

    struct PreparedKeymap {
        bytes: Vec<u8>,
        ctrl_mask: u32,
        shift_mask: u32,
    }

    impl PreparedKeymap {
        fn new() -> Option<Self> {
            let context = Context::new(xkb::CONTEXT_NO_FLAGS);
            let empty = String::new();
            let layout = "us".to_owned();
            let keymap = Keymap::new_from_names(
                &context,
                &empty,
                &empty,
                &layout,
                &empty,
                None,
                xkb::KEYMAP_COMPILE_NO_FLAGS,
            )?;
            let ctrl = keymap.mod_get_index(xkb::MOD_NAME_CTRL);
            let shift = keymap.mod_get_index(xkb::MOD_NAME_SHIFT);
            if ctrl == xkb::MOD_INVALID || shift == xkb::MOD_INVALID || ctrl >= 32 || shift >= 32 {
                return None;
            }
            let mut bytes = keymap
                .get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1)
                .into_bytes();
            bytes.push(0);
            Some(Self {
                bytes,
                ctrl_mask: 1u32 << ctrl,
                shift_mask: 1u32 << shift,
            })
        }
    }

    struct WaylandState {
        tracker: ToplevelTracker,
        handles: HashMap<ObjectId, u64>,
        next_handle: u64,
        globals: Vec<String>,
        seat: Option<WlSeat>,
        manager: Option<ZwlrForeignToplevelManagerV1>,
        vk_manager: Option<ZwpVirtualKeyboardManagerV1>,
    }

    impl WaylandState {
        fn new() -> Self {
            Self {
                tracker: ToplevelTracker::new(),
                handles: HashMap::new(),
                next_handle: 1,
                globals: Vec::new(),
                seat: None,
                manager: None,
                vk_manager: None,
            }
        }
    }

    impl Dispatch<WlRegistry, ()> for WaylandState {
        fn event(
            state: &mut Self,
            registry: &WlRegistry,
            event: <WlRegistry as Proxy>::Event,
            _data: &(),
            _conn: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = event
            {
                state.globals.push(interface.clone());
                match interface.as_str() {
                    "wl_seat" => {
                        let seat: WlSeat = registry.bind(name, version.min(1), qh, ());
                        state.seat = Some(seat);
                    }
                    "zwlr_foreign_toplevel_manager_v1" => {
                        let manager: ZwlrForeignToplevelManagerV1 =
                            registry.bind(name, version.min(3), qh, ());
                        state.manager = Some(manager);
                    }
                    "zwp_virtual_keyboard_manager_v1" => {
                        let manager: ZwpVirtualKeyboardManagerV1 = registry.bind(name, 1, qh, ());
                        state.vk_manager = Some(manager);
                    }
                    _ => {}
                }
            }
        }
    }

    impl Dispatch<WlSeat, ()> for WaylandState {
        fn event(
            _state: &mut Self,
            _proxy: &WlSeat,
            _event: <WlSeat as Proxy>::Event,
            _data: &(),
            _conn: &Connection,
            _qh: &QueueHandle<Self>,
        ) {
        }
    }

    impl Dispatch<ZwlrForeignToplevelManagerV1, ()> for WaylandState {
        fn event(
            state: &mut Self,
            _proxy: &ZwlrForeignToplevelManagerV1,
            event: <ZwlrForeignToplevelManagerV1 as Proxy>::Event,
            _data: &(),
            _conn: &Connection,
            _qh: &QueueHandle<Self>,
        ) {
            match event {
                manager_iface::Event::Toplevel { toplevel } => {
                    let handle = state.next_handle;
                    state.next_handle = state.next_handle.wrapping_add(1);
                    state.handles.insert(toplevel.id(), handle);
                    state.tracker.apply(ToplevelEvent::Created { handle });
                }
                manager_iface::Event::Finished => {
                    state.manager = None;
                }
                _ => {}
            }
        }

        event_created_child!(WaylandState, ZwlrForeignToplevelManagerV1, [
            manager_iface::EVT_TOPLEVEL_OPCODE => (ZwlrForeignToplevelHandleV1, ()),
        ]);
    }

    impl Dispatch<ZwlrForeignToplevelHandleV1, ()> for WaylandState {
        fn event(
            state: &mut Self,
            proxy: &ZwlrForeignToplevelHandleV1,
            event: <ZwlrForeignToplevelHandleV1 as Proxy>::Event,
            _data: &(),
            _conn: &Connection,
            _qh: &QueueHandle<Self>,
        ) {
            let id = proxy.id();
            let Some(&handle) = state.handles.get(&id) else {
                return;
            };
            match event {
                handle_iface::Event::Title { title } => {
                    state.tracker.apply(ToplevelEvent::Title {
                        handle,
                        title: &title,
                    });
                }
                handle_iface::Event::AppId { app_id } => {
                    state.tracker.apply(ToplevelEvent::AppId {
                        handle,
                        app_id: &app_id,
                    });
                }
                handle_iface::Event::State { state: bytes } => {
                    state.tracker.apply(ToplevelEvent::Activated {
                        handle,
                        activated: state_has_activated(&bytes),
                    });
                }
                handle_iface::Event::Done => {
                    state.tracker.apply(ToplevelEvent::Done { handle });
                }
                handle_iface::Event::Closed => {
                    state.tracker.apply(ToplevelEvent::Closed { handle });
                    state.handles.remove(&id);
                    proxy.destroy();
                }
                _ => {}
            }
        }
    }

    impl Dispatch<ZwpVirtualKeyboardManagerV1, ()> for WaylandState {
        fn event(
            _state: &mut Self,
            _proxy: &ZwpVirtualKeyboardManagerV1,
            _event: <ZwpVirtualKeyboardManagerV1 as Proxy>::Event,
            _data: &(),
            _conn: &Connection,
            _qh: &QueueHandle<Self>,
        ) {
        }
    }

    impl Dispatch<ZwpVirtualKeyboardV1, ()> for WaylandState {
        fn event(
            _state: &mut Self,
            _proxy: &ZwpVirtualKeyboardV1,
            _event: <ZwpVirtualKeyboardV1 as Proxy>::Event,
            _data: &(),
            _conn: &Connection,
            _qh: &QueueHandle<Self>,
        ) {
        }
    }

    /// Live wlroots foreign-toplevel + virtual-keyboard client.
    ///
    /// `connect()` is read-only (it binds the manager and registers observers,
    /// but creates no virtual keyboard). Only `paste_if_unchanged` creates a
    /// virtual keyboard and sends keys, and only after confirming the active
    /// external toplevel is the captured target.
    pub struct WaylandPaste {
        conn: Connection,
        event_queue: EventQueue<WaylandState>,
        state: WaylandState,
        qh: QueueHandle<WaylandState>,
        keymap: PreparedKeymap,
    }

    impl WaylandPaste {
        pub fn connect() -> Result<Self, PasteError> {
            let conn = Connection::connect_to_env().map_err(|_| PasteError::WaylandUnavailable)?;
            let mut event_queue = conn.new_event_queue::<WaylandState>();
            let qh = event_queue.handle();
            let mut state = WaylandState::new();
            let _registry = conn.display().get_registry(&qh, ());
            event_queue.roundtrip(&mut state).map_err(dispatch_error)?;
            for missing in missing_protocols(state.globals.iter().map(String::as_str)) {
                return Err(PasteError::ProtocolUnavailable(missing));
            }
            if state.seat.is_none() {
                return Err(PasteError::ProtocolUnavailable("wl_seat"));
            }
            if state.manager.is_none() {
                return Err(PasteError::ProtocolUnavailable(
                    "zwlr_foreign_toplevel_manager_v1",
                ));
            }
            if state.vk_manager.is_none() {
                return Err(PasteError::ProtocolUnavailable(
                    "zwp_virtual_keyboard_manager_v1",
                ));
            }
            let keymap = PreparedKeymap::new().ok_or(PasteError::KeymapUnavailable)?;
            event_queue.roundtrip(&mut state).map_err(dispatch_error)?;
            Ok(Self {
                conn,
                event_queue,
                state,
                qh,
                keymap,
            })
        }

        fn sync(&mut self) -> Result<(), PasteError> {
            self.event_queue
                .roundtrip(&mut self.state)
                .map(|_| ())
                .map_err(dispatch_error)
        }

        /// Capture the active external target after processing pending
        /// compositor events.
        pub fn capture_target(&mut self) -> Result<PasteTarget, PasteError> {
            let active = self.active_target()?;
            capture_from_active(active)
        }

        /// Re-check the target and inject exactly one chord through a fresh
        /// virtual keyboard, releasing modifiers and destroying the keyboard
        /// on every path. No synthetic key is sent unless the target is still
        /// the same external toplevel with the same focus epoch.
        pub fn paste_if_unchanged(
            &mut self,
            target: &PasteTarget,
        ) -> Result<PasteOutcome, PasteError> {
            let active = self.active_target()?;
            verify_active(target, &active)?;
            self.inject_guarded(target)?;
            Ok(PasteOutcome {
                target: target.clone(),
                chord: target.chord(),
            })
        }

        fn inject_guarded(&mut self, target: &PasteTarget) -> Result<(), PasteError> {
            let seat = self
                .state
                .seat
                .clone()
                .ok_or(PasteError::ProtocolUnavailable("wl_seat"))?;
            let manager = self
                .state
                .vk_manager
                .clone()
                .ok_or(PasteError::ProtocolUnavailable(
                    "zwp_virtual_keyboard_manager_v1",
                ))?;
            let keymap_bytes = self.keymap.bytes.clone();
            let ctrl_mask = self.keymap.ctrl_mask;
            let shift_mask = self.keymap.shift_mask;
            let keyboard = manager.create_virtual_keyboard(&seat, &self.qh, ());
            let mut keymap_sent = false;

            let result = (|| -> Result<(), PasteError> {
                let mut file = tempfile::tempfile()
                    .map_err(|error| PasteError::InjectionFailed(error.to_string()))?;
                file.write_all(&keymap_bytes)
                    .map_err(|error| PasteError::InjectionFailed(error.to_string()))?;
                file.seek(SeekFrom::Start(0))
                    .map_err(|error| PasteError::InjectionFailed(error.to_string()))?;
                let size = u32::try_from(keymap_bytes.len())
                    .map_err(|_| PasteError::InjectionFailed("keymap too large".to_owned()))?;
                keyboard.keymap(1, file.as_fd(), size);
                keymap_sent = true;
                // Flush the keymap and process events before checking focus
                // again. The window between the last check and the key events
                // is as small as the protocol allows; there is no atomic
                // cross-client focus-and-inject API on Wayland.
                self.sync()?;
                let active = self.active_target()?;
                verify_active(target, &active)?;
                let mut timestamp = now_ms();
                for step in chord_steps(target.chord(), ctrl_mask, shift_mask) {
                    match step {
                        InjectionStep::Modifiers { depressed } => {
                            keyboard.modifiers(depressed, 0, 0, 0);
                        }
                        InjectionStep::Key { keycode, pressed } => {
                            if keycode != EVDEV_KEY_V {
                                return Err(PasteError::InjectionFailed(
                                    "unexpected key in chord plan".to_owned(),
                                ));
                            }
                            keyboard.key(timestamp, keycode, u32::from(pressed));
                            if pressed {
                                self.conn.flush().map_err(wayland_error)?;
                                std::thread::sleep(Duration::from_millis(KEY_PRESS_HOLD_MS));
                            } else {
                                timestamp = timestamp.wrapping_add(KEY_PRESS_HOLD_MS as u32);
                            }
                        }
                    }
                }
                self.conn.flush().map_err(wayland_error)?;
                self.sync()?;
                Ok(())
            })();

            // No stuck modifiers: release modifier state on every path where a
            // keymap was installed, then destroy the virtual keyboard.
            if keymap_sent {
                keyboard.modifiers(0, 0, 0, 0);
            }
            keyboard.destroy();
            let _ = self.conn.flush();
            result
        }
    }

    impl TargetProbe for WaylandPaste {
        fn active_target(&mut self) -> Result<ActiveTarget, PasteError> {
            self.sync()?;
            Ok(self.state.tracker.active_external())
        }
    }

    impl Drop for WaylandPaste {
        fn drop(&mut self) {
            if let Some(manager) = &self.state.manager {
                manager.stop();
            }
            let _ = self.conn.flush();
        }
    }

    #[derive(Default)]
    struct RegistryList {
        globals: Vec<(String, u32)>,
    }

    impl Dispatch<WlRegistry, ()> for RegistryList {
        fn event(
            state: &mut Self,
            _registry: &WlRegistry,
            event: <WlRegistry as Proxy>::Event,
            _data: &(),
            _conn: &Connection,
            _qh: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                interface, version, ..
            } = event
            {
                state.globals.push((interface, version));
            }
        }
    }

    /// Read-only protocol discovery for the ADR/live matrix: connects to the
    /// running compositor, lists advertised globals and binds nothing.
    pub fn discover_wayland_protocols() -> Result<Vec<(String, u32)>, PasteError> {
        let conn = Connection::connect_to_env().map_err(|_| PasteError::WaylandUnavailable)?;
        let mut event_queue = conn.new_event_queue::<RegistryList>();
        let qh = event_queue.handle();
        let _registry = conn.display().get_registry(&qh, ());
        let mut state = RegistryList::default();
        event_queue.roundtrip(&mut state).map_err(dispatch_error)?;
        state.globals.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(state.globals)
    }
}

#[cfg(target_os = "linux")]
pub use wayland_backend::{WaylandPaste, discover_wayland_protocols};
