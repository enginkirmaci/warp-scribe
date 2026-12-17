//! Windows notification-area tray implementation (T43.2).
//!
//! This is the Windows backend behind the public names in [`crate::tray`]:
//! [`TrayLink`], [`TrayPhase`] and [`TrayState`]. It owns a hidden top-level
//! window on a dedicated `warp-scribe-tray` thread and pumps its messages with
//! `GetMessageW`/`DispatchMessageW`. The GPUI thread never touches Win32: it
//! updates the shared state and posts a custom wake-up message, and the tray
//! thread is the only code that creates/destroys the `HICON`, calls
//! `Shell_NotifyIconW`, or opens the native popup menu.
//!
//! The icon is the same T08 glyph as the Linux tray, rasterized from
//! `tray_icon::pixmap` with [`crate::tray::phase_tint`] at the current small
//! icon metric and converted to a straight-alpha BGRA 32-bpp `HICON` with
//! `CreateIconIndirect`. Each registration/modification installs one owned
//! `HICON`; replacing it destroys the old handle, and teardown removes the
//! icon with `NIM_DELETE` and destroys the last handle.
//!
//! Click handling uses the `NOTIFYICON_VERSION_4` callback layout when the
//! shell accepts it (left click/Enter is `NIN_SELECT`, right click is
//! `WM_CONTEXTMENU`), and accepts the classic mouse messages as a fallback.
//! A hidden top-level window is used instead of an `HWND_MESSAGE` window so
//! it receives the broadcast `TaskbarCreated` message when Explorer restarts.
//! Registration failure (for example, no Explorer at startup) is reported as
//! `HostEvent::TrayFailed`, but the message pump stays alive and re-adds the
//! icon when `TaskbarCreated` arrives, reporting `HostEvent::TrayReady`.
//!
//! No code in this module shows a balloon notification or logs tray state
//! details; diagnostics carry only fixed sentences and Win32 error codes.

use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use windows::Win32::Foundation::{
    GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, POINT, SetLastError, WIN32_ERROR, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
    DeleteObject, HGDIOBJ,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION,
    NIN_SELECT, NOTIFY_ICON_MESSAGE, NOTIFYICON_VERSION_4, NOTIFYICONDATAW, NOTIFYICONDATAW_0,
    Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, ChangeWindowMessageFilterEx, CreateIconIndirect, CreatePopupMenu, CreateWindowExW,
    DefWindowProcW, DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, GWLP_USERDATA,
    GetCursorPos, GetMessageW, GetSystemMetrics, GetWindowLongPtrW, HICON, ICONINFO, IsWindow,
    MF_GRAYED, MF_SEPARATOR, MF_STRING, MSG, MSGFLT_ALLOW, PostMessageW, PostQuitMessage,
    RegisterClassExW, RegisterWindowMessageW, SM_CXSMICON, SetForegroundWindow, SetWindowLongPtrW,
    TPM_BOTTOMALIGN, TPM_RETURNCMD, TPM_RIGHTALIGN, TPM_RIGHTBUTTON, TrackPopupMenuEx,
    TranslateMessage, UnregisterClassW, WM_APP, WM_CLOSE, WM_CONTEXTMENU, WM_DESTROY,
    WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::PCWSTR;

use crate::host::HostEvent;
use crate::tray::{SHUTDOWN_WAIT, TRAY_ICON_SIZE, TrayPhase, TrayState, phase_tint};
use crate::tray_icon;

/// The shell's identifier for our single notification-area icon.
const TRAY_ICON_ID: u32 = 1;
/// Callback message the shell posts for icon mouse/keyboard events.
const WM_TRAY_CALLBACK: u32 = WM_APP + 1;
/// Wake-up message posted by [`TrayLink::set_state`] after updating state.
const WM_TRAY_REFRESH: u32 = WM_APP + 2;
/// `NIN_KEYSELECT`, the keyboard activation notification (1025). The windows
/// crate exposes `NIN_SELECT` (1024) but not this adjacent value.
const NIN_KEYSELECT: u32 = NIN_SELECT + 1;
/// `szTip` is a fixed `[u16; 128]` array: at most 127 UTF-16 code units plus
/// the terminating NUL.
pub const TOOLTIP_MAX_UNITS: usize = 127;
/// The full capacity of `NOTIFYICONDATAW::szTip`, including the terminator.
pub const NOTIFY_TOOLTIP_UNITS: usize = 128;
/// Text the window class is registered under, made unique per tray spawn.
static NEXT_CLASS_ID: AtomicU64 = AtomicU64::new(0);

/// A command the native menu can dispatch. Command ids are stable small
/// integers handed to `AppendMenuW` and returned by `TrackPopupMenuEx` when
/// `TPM_RETURNCMD` is set.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TrayAction {
    Open,
    Start,
    Stop,
    OpenHistory,
    OpenSettings,
    RetryLast,
    MediaResume,
    Quit,
}

impl TrayAction {
    /// The Win32 menu command identifier for this action.
    pub fn command_id(self) -> u32 {
        match self {
            TrayAction::Open => 1,
            TrayAction::Start => 2,
            TrayAction::Stop => 3,
            TrayAction::OpenHistory => 4,
            TrayAction::OpenSettings => 5,
            TrayAction::RetryLast => 6,
            TrayAction::MediaResume => 7,
            TrayAction::Quit => 8,
        }
    }

    /// Resolve the integer returned by `TrackPopupMenuEx` (0 means dismissed).
    pub fn from_command_id(id: u32) -> Option<Self> {
        match id {
            1 => Some(TrayAction::Open),
            2 => Some(TrayAction::Start),
            3 => Some(TrayAction::Stop),
            4 => Some(TrayAction::OpenHistory),
            5 => Some(TrayAction::OpenSettings),
            6 => Some(TrayAction::RetryLast),
            7 => Some(TrayAction::MediaResume),
            8 => Some(TrayAction::Quit),
            _ => None,
        }
    }

    /// The GUI event this menu row posts, identical to the Linux tray.
    pub fn host_event(self) -> HostEvent {
        match self {
            TrayAction::Open => HostEvent::Open,
            TrayAction::Start => HostEvent::Start,
            TrayAction::Stop => HostEvent::Stop,
            TrayAction::OpenHistory => HostEvent::OpenHistory,
            TrayAction::OpenSettings => HostEvent::OpenSettings,
            TrayAction::RetryLast => HostEvent::RetryLast,
            TrayAction::MediaResume => HostEvent::MediaResume,
            TrayAction::Quit => HostEvent::Quit,
        }
    }

    /// Every clickable action, in menu order.
    pub const ALL: [TrayAction; 8] = [
        TrayAction::Open,
        TrayAction::Start,
        TrayAction::Stop,
        TrayAction::OpenHistory,
        TrayAction::OpenSettings,
        TrayAction::RetryLast,
        TrayAction::MediaResume,
        TrayAction::Quit,
    ];
}

/// One row of the native popup menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrayMenuEntry {
    /// A non-selectable separator line.
    Separator,
    /// A text row. `action` is `None` for the disabled status label.
    Item {
        action: Option<TrayAction>,
        label: String,
        enabled: bool,
    },
}

/// Build the tray menu model exactly as the Linux `ProbeTray::menu` does:
/// the same rows, order, separators and enablement. Labels never carry the
/// transcript; only the phase word appears in the disabled status row.
pub fn tray_menu_model(state: &TrayState) -> Vec<TrayMenuEntry> {
    let active = state.phase != TrayPhase::Idle && state.phase != TrayPhase::Error;
    let item = |action, label: &str, enabled| TrayMenuEntry::Item {
        action: Some(action),
        label: label.to_string(),
        enabled,
    };
    vec![
        item(TrayAction::Open, "Open Warp Scribe", true),
        TrayMenuEntry::Separator,
        item(TrayAction::Start, "Start dictation", !active),
        item(TrayAction::Stop, "Stop dictation", active),
        TrayMenuEntry::Separator,
        item(TrayAction::OpenHistory, "History", true),
        item(TrayAction::OpenSettings, "Settings", true),
        TrayMenuEntry::Separator,
        item(
            TrayAction::RetryLast,
            "Retry failed take",
            state.offers_retry(),
        ),
        item(
            TrayAction::MediaResume,
            "Resume media",
            state.offers_resume_media(),
        ),
        TrayMenuEntry::Separator,
        TrayMenuEntry::Item {
            action: None,
            label: format!("Phase: {}", state.phase.label()),
            enabled: false,
        },
        TrayMenuEntry::Separator,
        item(TrayAction::Quit, "Quit", true),
    ]
}

/// The native tooltip text: the fixed "Warp Scribe" title, then the existing
/// phase-labelled bounded description, fitted to the shell's 127-unit
/// `szTip` budget (UTF-16 code units, never splitting a surrogate pair).
pub fn tooltip_text(state: &TrayState) -> String {
    let raw = state.tooltip_description();
    let cleaned = raw
        .chars()
        .map(|ch| {
            if ch == '\0' || ch.is_control() {
                ' '
            } else {
                ch
            }
        })
        .collect::<String>();
    let description = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let full = format!("Warp Scribe\r\n{description}");
    truncate_utf16(&full, TOOLTIP_MAX_UNITS)
}

/// Cap `text` at `max_units` UTF-16 code units. When it does not fit, the
/// last unit is an ellipsis and no surrogate pair is cut in half.
fn truncate_utf16(text: &str, max_units: usize) -> String {
    if text.encode_utf16().count() <= max_units {
        return text.to_owned();
    }
    if max_units == 0 {
        return String::new();
    }
    let budget = max_units.saturating_sub(1);
    let mut out = String::new();
    let mut used = 0usize;
    for ch in text.chars() {
        let width = ch.len_utf16();
        if used + width > budget {
            break;
        }
        out.push(ch);
        used += width;
    }
    while out.ends_with(|ch: char| ch.is_whitespace()) {
        out.pop();
    }
    out.push('…');
    out
}

/// Copy a bounded tooltip into `NOTIFYICONDATAW::szTip`, always leaving a
/// terminating NUL.
fn write_tip(destination: &mut [u16; NOTIFY_TOOLTIP_UNITS], text: &str) {
    destination.fill(0);
    let mut written = 0usize;
    for unit in text.encode_utf16() {
        if written + 1 >= NOTIFY_TOOLTIP_UNITS {
            break;
        }
        destination[written] = unit;
        written += 1;
    }
    destination[written] = 0;
}

fn wide_null(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Convert network-order ARGB32 pixels (`[a, r, g, b]`, straight alpha, as
/// produced by `tray_icon::pixmap`) into the BGRA byte order Win32 expects for
/// a 32-bpp icon bitmap. `CreateIconIndirect` consumes straight alpha (the
/// shell premultiplies while drawing), so the colour bytes are not scaled.
fn argb_to_bgra(pixmap: &[u8]) -> Vec<u8> {
    let mut bgra = Vec::with_capacity(pixmap.len());
    for pixel in pixmap.as_chunks::<4>().0 {
        bgra.extend_from_slice(&[pixel[3], pixel[2], pixel[1], pixel[0]]);
    }
    bgra
}

fn last_error_code() -> u32 {
    // SAFETY: GetLastError has no preconditions and reads thread-local state.
    unsafe { GetLastError() }.0
}

/// Convert straight-alpha ARGB32 pixels for a `size`×`size` glyph into a real
/// `HICON` using a top-down 32-bpp DIB section as the colour bitmap and a
/// zeroed 1-bpp AND mask. Both temporary bitmaps are deleted before return.
fn create_icon_from_argb(pixmap: &[u8], size: usize) -> Result<HICON, String> {
    let expected = size
        .checked_mul(size)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| "the tray icon size is out of range".to_string())?;
    if !(1..=256).contains(&size) || pixmap.len() != expected {
        return Err("the tray icon pixels do not match a square ARGB32 bitmap".into());
    }
    let bgra = argb_to_bgra(pixmap);
    let dimension = i32::try_from(size)
        .map_err(|_| "the tray icon size does not fit a Win32 bitmap".to_string())?;

    let bitmap_info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: dimension,
            // Negative height selects a top-down DIB, matching the pixmap's row order.
            biHeight: -dimension,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bits: *mut c_void = ptr::null_mut();
    // SAFETY: `bitmap_info` is a valid BITMAPINFO for the lifetime of the call
    // and `bits` receives the DIB section's writable pixel memory.
    let color = unsafe { CreateDIBSection(None, &bitmap_info, DIB_RGB_COLORS, &mut bits, None, 0) }
        .map_err(|error| format!("could not allocate the tray icon colour bitmap: {error}"))?;

    let created = (|| -> Result<HICON, String> {
        if bits.is_null() {
            return Err("the tray icon colour bitmap has no pixel memory".into());
        }
        // SAFETY: `bits` points at `size * size * 4` writable bytes from the
        // DIB section and `bgra` holds exactly that many bytes.
        unsafe {
            ptr::copy_nonoverlapping(bgra.as_ptr(), bits.cast::<u8>(), bgra.len());
        }

        // A monochrome AND mask needs one bit per pixel, each row padded to a
        // 16-bit boundary. With a 32-bpp colour bitmap the alpha channel is
        // authoritative, so an all-zero (opaque) mask is sufficient.
        let mask_stride = size.div_ceil(16) * 2;
        let mask_bits = vec![0u8; mask_stride * size];
        // SAFETY: `mask_bits` is a readable, zeroed 1-bpp bitmap mask buffer
        // of at least the required padded row size.
        let mask =
            unsafe { CreateBitmap(dimension, dimension, 1, 1, Some(mask_bits.as_ptr().cast())) };
        if mask.is_invalid() {
            return Err(format!(
                "could not allocate the tray icon mask bitmap (Windows error {})",
                last_error_code()
            ));
        }

        let info = ICONINFO {
            fIcon: true.into(),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask,
            hbmColor: color,
        };
        // SAFETY: both bitmaps are valid, square and have matching dimensions.
        let icon = unsafe { CreateIconIndirect(&info) };
        // SAFETY: the mask handle was created above and the icon owns copies
        // of the bitmap contents, so it is deleted on both success and error.
        unsafe {
            let _ = DeleteObject(HGDIOBJ(mask.0));
        }
        icon.map_err(|error| format!("could not create the tray icon handle: {error}"))
    })();

    // SAFETY: `color` is the DIB section created above; every path deletes it.
    unsafe {
        let _ = DeleteObject(HGDIOBJ(color.0));
    }
    created
}

/// Normalize the `SM_CXSMICON` metric into a usable square pixel size.
fn normalized_icon_size(metric: i32) -> usize {
    if (8..=256).contains(&metric) {
        metric as usize
    } else {
        TRAY_ICON_SIZE
    }
}

fn system_small_icon_size() -> usize {
    // SAFETY: GetSystemMetrics has no pointer preconditions.
    let metric = unsafe { GetSystemMetrics(SM_CXSMICON) };
    normalized_icon_size(metric)
}

/// The owned `HICON` currently registered with the shell, plus the visual
/// inputs used to create it so unchanged phases do not allocate new handles.
struct OwnedIcon {
    handle: HICON,
    spec: IconSpec,
}

impl Drop for OwnedIcon {
    fn drop(&mut self) {
        // SAFETY: `handle` was returned by CreateIconIndirect and is owned by
        // this value; DestroyIcon is called exactly once for it.
        unsafe {
            let _ = DestroyIcon(self.handle);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct IconSpec {
    phase: TrayPhase,
    tint: [u8; 3],
    size: usize,
}

impl IconSpec {
    fn for_phase(phase: TrayPhase) -> Self {
        Self {
            phase,
            tint: phase_tint(phase),
            size: system_small_icon_size(),
        }
    }
}

fn phase_pixmap(spec: IconSpec) -> Vec<u8> {
    tray_icon::pixmap(spec.phase, spec.size, spec.tint)
}

/// State shared between the GUI-side [`TrayLink`] and the tray thread. The
/// mutex is only held long enough to clone or replace the bounded model;
/// no Win32 call is ever made while holding it.
struct Shared {
    state: Mutex<TrayState>,
    hwnd: AtomicIsize,
    shutdown: AtomicBool,
}

impl Shared {
    fn new() -> Self {
        Self {
            state: Mutex::new(TrayState::default()),
            hwnd: AtomicIsize::new(0),
            shutdown: AtomicBool::new(false),
        }
    }

    fn state(&self) -> TrayState {
        match self.state.lock() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    fn hwnd(&self) -> Option<HWND> {
        let raw = self.hwnd.load(Ordering::SeqCst);
        if raw == 0 {
            None
        } else {
            Some(HWND(raw as *mut c_void))
        }
    }
}

/// The GUI-side handle to the Windows tray thread.
pub struct TrayLink {
    shared: Arc<Shared>,
    done: Option<Receiver<()>>,
    join: Option<JoinHandle<()>>,
}

impl TrayLink {
    /// Start the tray thread. The registration result arrives as
    /// [`HostEvent::TrayReady`] or [`HostEvent::TrayFailed`] on `events`; this
    /// call itself performs no Win32 work and never blocks.
    pub fn spawn(events: Sender<HostEvent>) -> Self {
        let shared = Arc::new(Shared::new());
        let (done_tx, done_rx) = mpsc::channel();
        let thread_shared = Arc::clone(&shared);
        let thread_events = events.clone();

        let spawned = thread::Builder::new()
            .name("warp-scribe-tray".into())
            .spawn(move || {
                run_tray_thread(&thread_events, &thread_shared);
                let _ = done_tx.send(());
            });

        let join = match spawned {
            Ok(join) => Some(join),
            Err(error) => {
                let _ = events.send(HostEvent::TrayFailed(format!(
                    "could not start the tray thread: {error}"
                )));
                None
            }
        };
        Self {
            shared,
            done: Some(done_rx),
            join,
        }
    }

    /// Publish a state change to the tray thread without blocking. The model
    /// is replaced immediately and a custom wake-up message asks the tray
    /// thread to refresh the icon, tooltip and menu enablement. If the thread
    /// has not created its window yet, its initial registration reads this
    /// latest state; if it is already gone, the update is simply dropped.
    pub fn set_state(&self, state: TrayState) {
        match self.shared.state.lock() {
            Ok(mut current) => *current = state,
            Err(poisoned) => *poisoned.into_inner() = state,
        }
        if let Some(hwnd) = self.shared.hwnd() {
            // SAFETY: the handle was published by our tray thread before
            // registration; PostMessageW only enqueues a custom message and
            // fails harmlessly if the window is being destroyed.
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_TRAY_REFRESH, WPARAM(0), LPARAM(0));
            }
        }
    }

    fn signal_shutdown(&self) {
        self.shared.shutdown.store(true, Ordering::SeqCst);
        if let Some(hwnd) = self.shared.hwnd() {
            // SAFETY: the handle belongs to our tray thread; WM_CLOSE asks its
            // window procedure to destroy the window and end the message loop.
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
    }

    /// Ask the tray thread to remove the icon, destroy its window, exit the
    /// message loop and join, waiting at most [`SHUTDOWN_WAIT`].
    pub fn shutdown(&mut self) {
        self.signal_shutdown();
        let finished = self
            .done
            .as_ref()
            .is_some_and(|done| done.recv_timeout(SHUTDOWN_WAIT).is_ok());
        if finished {
            if let Some(join) = self.join.take() {
                let _ = join.join();
            }
        } else {
            tracing::warn!(
                "tray did not finish shutting down within {SHUTDOWN_WAIT:?}; leaving it for process exit"
            );
        }
    }
}

impl Drop for TrayLink {
    fn drop(&mut self) {
        self.signal_shutdown();
    }
}

fn run_tray_thread(events: &Sender<HostEvent>, shared: &Arc<Shared>) {
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_message_loop(events, shared)
    }));
    let failure = match outcome {
        Ok(Ok(())) => None,
        Ok(Err(reason)) => Some(reason),
        Err(_) => Some("the tray thread stopped unexpectedly".to_string()),
    };
    if let Some(reason) = failure {
        tracing::warn!("tray unavailable: {reason}");
        let _ = events.send(HostEvent::TrayFailed(reason));
    }
}

/// The tray thread body: create the hidden window, register the icon (or
/// report why not), and pump messages until WM_QUIT. Any setup failure is
/// returned to [`run_tray_thread`] as a `TrayFailed` reason.
fn run_message_loop(events: &Sender<HostEvent>, shared: &Arc<Shared>) -> Result<(), String> {
    let class_name = wide_null(&format!(
        "WarpScribeTrayWindow.{}.{}",
        std::process::id(),
        NEXT_CLASS_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let window_title = wide_null("Warp Scribe");
    let taskbar_name = wide_null("TaskbarCreated");

    // SAFETY: GetModuleHandleW(None) asks for this executable's module handle.
    let module = unsafe { GetModuleHandleW(None) }
        .map_err(|error| format!("could not get the application module handle: {error}"))?;
    let instance = HINSTANCE(module.0);

    let window_class = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(tray_window_proc),
        hInstance: instance,
        lpszClassName: PCWSTR(class_name.as_ptr()),
        ..Default::default()
    };
    // SAFETY: `window_class` is fully initialized and both strings live until
    // after the class is unregistered below.
    if unsafe { RegisterClassExW(&window_class) } == 0 {
        return Err(format!(
            "could not register the tray window class: {}",
            windows::core::Error::from_thread()
        ));
    }

    let outcome = run_loop_with_registered_class(
        events,
        shared,
        &class_name,
        &window_title,
        &taskbar_name,
        instance,
    );

    // SAFETY: the class was registered above with this name/module and no
    // window of this unique class remains (the loop's cleanup destroyed it).
    unsafe {
        let _ = UnregisterClassW(PCWSTR(class_name.as_ptr()), Some(instance));
    }
    outcome
}

fn run_loop_with_registered_class(
    events: &Sender<HostEvent>,
    shared: &Arc<Shared>,
    class_name: &[u16],
    window_title: &[u16],
    taskbar_name: &[u16],
    instance: HINSTANCE,
) -> Result<(), String> {
    // SAFETY: the class name, title and instance belong to the registered
    // class. A hidden top-level popup tool window (not HWND_MESSAGE) receives
    // the broadcast TaskbarCreated message and never appears on screen.
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            PCWSTR(class_name.as_ptr()),
            PCWSTR(window_title.as_ptr()),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance),
            None,
        )
    }
    .map_err(|error| format!("could not create the tray window: {error}"))?;

    // SAFETY: registers the shell's broadcast message name; the string lives
    // for the duration of the call.
    let taskbar_created = unsafe { RegisterWindowMessageW(PCWSTR(taskbar_name.as_ptr())) };
    if taskbar_created == 0 {
        let code = last_error_code();
        // SAFETY: `hwnd` is our hidden window; no context is attached yet.
        let _ = unsafe { DestroyWindow(hwnd) };
        return Err(format!(
            "could not register the TaskbarCreated message (Windows error {code})"
        ));
    }
    // Allow the shell's broadcast through UIPI too, so an elevated Warp Scribe
    // still learns about an Explorer restart. Failure is non-fatal: at normal
    // integrity the broadcast already reaches this window.
    // SAFETY: `hwnd` is our hidden window and the message id is registered.
    if let Err(error) =
        unsafe { ChangeWindowMessageFilterEx(hwnd, taskbar_created, MSGFLT_ALLOW, None) }
    {
        tracing::warn!("tray: could not allow TaskbarCreated through UIPI ({error})");
    }

    let context = Box::new(TrayContext {
        events: events.clone(),
        shared: Arc::clone(shared),
        hwnd,
        taskbar_created,
        registered: false,
        icon: None,
    });
    let context_ptr = Box::into_raw(context);
    // SAFETY: the window is ours and stores the heap pointer for its window
    // procedure. The Box stays alive until it is reclaimed after the loop.
    let _ = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, context_ptr as isize) };
    shared.hwnd.store(hwnd.0 as isize, Ordering::SeqCst);

    if shared.shutdown.load(Ordering::SeqCst) {
        shared.hwnd.store(0, Ordering::SeqCst);
        // SAFETY: `hwnd` is our window; WM_DESTROY runs the context teardown
        // through the still-live Box before we reclaim it.
        let _ = unsafe { DestroyWindow(hwnd) };
        // SAFETY: the window is destroyed, the loop never ran, and this is the
        // unique Box pointer created by `Box::into_raw` above.
        let mut context = unsafe { Box::from_raw(context_ptr) };
        context.teardown();
        return Ok(());
    }

    // SAFETY: `context_ptr` is valid until reclaimed after the loop; the
    // initial registration reports TrayReady/TrayFailed itself and leaves the
    // message pump running even when the shell has no notification area yet.
    unsafe {
        (*context_ptr).register_initial();
    }

    let mut message = MSG::default();
    let mut loop_failure: Option<String> = None;
    loop {
        // SAFETY: `message` is valid writable storage; no window filter is used
        // so window messages, posted thread messages and WM_QUIT are retrieved.
        let outcome = unsafe { GetMessageW(&mut message, None, 0, 0) };
        if outcome.0 == -1 {
            loop_failure = Some(format!(
                "the tray message loop failed (Windows error {})",
                last_error_code()
            ));
            break;
        }
        if outcome.0 == 0 {
            break;
        }
        // SAFETY: GetMessageW filled `message`; translation/dispatch are
        // standard and our window procedure is the only target that uses it.
        unsafe {
            let _ = TranslateMessage(&message);
            let _ = DispatchMessageW(&message);
        }
    }

    shared.hwnd.store(0, Ordering::SeqCst);
    // SAFETY: IsWindow only inspects the handle. If the loop ended without
    // WM_DESTROY (for example GetMessageW failed), destroy the window now so
    // WM_DESTROY performs teardown/tray removal before the context is freed.
    if unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        let _ = unsafe { DestroyWindow(hwnd) };
    }

    // SAFETY: the window is destroyed, the message loop has ended, and this is
    // the unique Box pointer from `Box::into_raw`; no other references remain.
    let mut context = unsafe { Box::from_raw(context_ptr) };
    // Idempotent safety net: normal exits already tore down in WM_DESTROY.
    context.teardown();
    drop(context);

    match loop_failure {
        Some(reason) => Err(reason),
        None => Ok(()),
    }
}

/// The state that lives behind the hidden tray window.
struct TrayContext {
    events: Sender<HostEvent>,
    shared: Arc<Shared>,
    hwnd: HWND,
    taskbar_created: u32,
    registered: bool,
    icon: Option<OwnedIcon>,
}

impl TrayContext {
    fn state(&self) -> TrayState {
        self.shared.state()
    }

    fn register_initial(&mut self) {
        match self.register() {
            Ok(()) => {
                tracing::info!("tray: notification-area icon registered");
                let _ = self.events.send(HostEvent::TrayReady);
            }
            Err(reason) => {
                tracing::warn!("tray unavailable: {reason}; waiting for the taskbar");
                let _ = self.events.send(HostEvent::TrayFailed(reason));
            }
        }
    }

    /// `Shell_NotifyIconW(NIM_ADD)` with a freshly rendered HICON + tooltip
    /// from the current shared state, then `NIM_SETVERSION` for the v4
    /// callback layout. On failure the candidate HICON is destroyed and the
    /// context stays unregistered so a later TaskbarCreated can retry.
    fn register(&mut self) -> Result<(), String> {
        let state = self.state();
        let tooltip = tooltip_text(&state);
        let spec = IconSpec::for_phase(state.phase);
        let pixels = phase_pixmap(spec);
        let handle = create_icon_from_argb(&pixels, spec.size)?;
        let candidate = OwnedIcon { handle, spec };

        let mut data = base_notify_data(self.hwnd);
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
        data.uCallbackMessage = WM_TRAY_CALLBACK;
        data.hIcon = candidate.handle;
        write_tip(&mut data.szTip, &tooltip);

        if !shell_notify_icon(NIM_ADD, &data) {
            let code = last_error_code();
            // `candidate` drops here, destroying the unused HICON.
            return Err(format!(
                "could not add the notification-area icon (Shell_NotifyIconW error {code})"
            ));
        }

        // From here on the shell owns a copy of the icon; keep our HICON
        // alive while it is the registered one and destroy any previous one.
        let previous = self.icon.replace(candidate);
        drop(previous);
        self.registered = true;

        let mut version = base_notify_data(self.hwnd);
        version.Anonymous = NOTIFYICONDATAW_0 {
            uVersion: NOTIFYICON_VERSION_4,
        };
        if !shell_notify_icon(NIM_SETVERSION, &version) {
            // The icon is registered; the callback handler also understands
            // the classic mouse-message layout, so this is not fatal.
            tracing::warn!(
                "tray: Shell_NotifyIconW(NIM_SETVERSION) failed (Windows error {}); accepting classic callbacks too",
                last_error_code()
            );
        }
        Ok(())
    }

    /// Remove the icon from the notification area (if registered) and destroy
    /// the owned HICON. Safe to call more than once.
    fn teardown(&mut self) {
        if self.registered {
            let data = base_notify_data(self.hwnd);
            let _ = shell_notify_icon(NIM_DELETE, &data);
            self.registered = false;
        }
        // Dropping OwnedIcon runs DestroyIcon exactly once.
        self.icon = None;
    }

    /// Apply the latest shared state to the live icon and tooltip. Called on
    /// the tray thread from `WM_TRAY_REFRESH`; a no-op while unregistered
    /// because the next successful registration reads the latest state.
    fn refresh(&mut self) {
        if !self.registered {
            return;
        }
        let state = self.state();
        let tooltip = tooltip_text(&state);
        let spec = IconSpec::for_phase(state.phase);
        let needs_new_icon = self.icon.as_ref().is_none_or(|icon| icon.spec != spec);
        let new_icon = if needs_new_icon {
            let pixels = phase_pixmap(spec);
            match create_icon_from_argb(&pixels, spec.size) {
                Ok(handle) => Some(OwnedIcon { handle, spec }),
                Err(reason) => {
                    tracing::warn!("tray: could not render the phase icon ({reason})");
                    None
                }
            }
        } else {
            None
        };

        let mut data = base_notify_data(self.hwnd);
        data.uFlags = NIF_TIP | NIF_SHOWTIP;
        if let Some(icon) = &new_icon {
            data.uFlags |= NIF_ICON;
            data.hIcon = icon.handle;
        }
        write_tip(&mut data.szTip, &tooltip);

        if shell_notify_icon(NIM_MODIFY, &data) {
            if let Some(icon) = new_icon {
                let previous = self.icon.replace(icon);
                drop(previous);
            }
        } else {
            tracing::warn!(
                "tray: Shell_NotifyIconW(NIM_MODIFY) failed (Windows error {})",
                last_error_code()
            );
            // `new_icon`, if any, drops here and destroys its HICON. The old
            // registered HICON (if the phase changed) stays owned and valid.
        }
    }

    /// Explorer (re)created the taskbar: the previous registration belongs to
    /// the old shell, so remove our bookkeeping, add the icon again from the
    /// latest state, and report Ready/Failed for the new registration.
    fn on_taskbar_created(&mut self) {
        self.teardown();
        match self.register() {
            Ok(()) => {
                tracing::info!(
                    "tray: Explorer's taskbar is back; notification-area icon registered"
                );
                let _ = self.events.send(HostEvent::TrayReady);
            }
            Err(reason) => {
                tracing::warn!("tray unavailable: {reason}");
                let _ = self.events.send(HostEvent::TrayFailed(reason));
            }
        }
    }
}

fn base_notify_data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ICON_ID,
        ..Default::default()
    }
}

/// Clear the thread's last error and call `Shell_NotifyIconW`. Returning a
/// plain bool keeps error handling at the call sites explicit.
fn shell_notify_icon(message: NOTIFY_ICON_MESSAGE, data: &NOTIFYICONDATAW) -> bool {
    // SAFETY: `data` is a fully initialized NOTIFYICONDATAW with cbSize set,
    // and Shell_NotifyIconW only reads it for the duration of the call.
    unsafe {
        SetLastError(WIN32_ERROR(0));
        Shell_NotifyIconW(message, data).as_bool()
    }
}

/// Show the native right-click popup menu at the cursor, then post the
/// resulting action to the GUI. This is a free function over the context
/// pointer so that no Rust `&mut TrayContext` is alive across
/// `TrackPopupMenuEx`: its modal loop can re-enter our window procedure with
/// a refresh, TaskbarCreated or WM_CLOSE.
unsafe fn show_context_menu(context: *mut TrayContext) {
    // SAFETY: `context` points at the live heap-allocated TrayContext for the
    // duration of the tray thread's message loop.
    let state = unsafe { (*context).state() };
    // SAFETY: reading the Copy HWND does not retain any borrow of the context.
    let hwnd = unsafe { (*context).hwnd };
    let entries = tray_menu_model(&state);

    // SAFETY: CreatePopupMenu has no preconditions.
    let menu = match unsafe { CreatePopupMenu() } {
        Ok(menu) => menu,
        Err(error) => {
            tracing::warn!("tray: could not create the context menu ({error})");
            return;
        }
    };

    let mut complete = true;
    for entry in &entries {
        let appended = match entry {
            TrayMenuEntry::Separator => {
                // SAFETY: `menu` is the popup menu created above.
                unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()) }
            }
            TrayMenuEntry::Item {
                action,
                label,
                enabled,
            } => {
                let flags = if *enabled {
                    MF_STRING
                } else {
                    MF_STRING | MF_GRAYED
                };
                let command = action.map_or(0, |action| action.command_id() as usize);
                let wide = wide_null(label);
                // SAFETY: `wide` is a NUL-terminated UTF-16 string that stays
                // alive for the call; AppendMenuW copies the text into the menu.
                unsafe { AppendMenuW(menu, flags, command, PCWSTR(wide.as_ptr())) }
            }
        };
        if let Err(error) = appended {
            tracing::warn!("tray: could not append a context-menu row ({error})");
            complete = false;
            break;
        }
    }
    if !complete {
        // SAFETY: `menu` is ours and has not been shown.
        let _ = unsafe { DestroyMenu(menu) };
        return;
    }

    let mut point = POINT::default();
    // SAFETY: GetCursorPos writes one POINT; failure falls back to (0, 0).
    if unsafe { GetCursorPos(&mut point) }.is_err() {
        point = POINT { x: 0, y: 0 };
    }
    let flags = (TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN | TPM_RIGHTALIGN).0;

    // No `&mut TrayContext` is held here. SetForegroundWindow + the WM_NULL
    // post are the standard tray-menu quirk that lets the popup dismiss when
    // the user clicks elsewhere and keeps it above other windows without
    // activating a visible window of ours (this window stays hidden).
    // SAFETY: `menu` and `hwnd` are valid; TrackPopupMenuEx returns the chosen
    // command id because TPM_RETURNCMD is set, or 0 when dismissed.
    let selected = unsafe {
        let _ = SetForegroundWindow(hwnd);
        let selected = TrackPopupMenuEx(menu, flags, point.x, point.y, hwnd, None);
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        selected
    };
    // SAFETY: `menu` is ours and is no longer displayed.
    let _ = unsafe { DestroyMenu(menu) };

    if let Some(action) = TrayAction::from_command_id(selected.0 as u32) {
        // SAFETY: the context is still alive even if the modal loop processed
        // a shutdown; clone the sender without retaining any borrow.
        let events = unsafe { (*context).events.clone() };
        let _ = events.send(action.host_event());
    }
}

/// The hidden tray window's procedure. Context access is deliberately short
/// lived and never spans `DestroyWindow` or `TrackPopupMenuEx`, both of which
/// synchronously or modally re-enter this function.
unsafe extern "system" fn tray_window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: GetWindowLongPtrW reads the window's user-data slot, which on
    // our windows holds the live TrayContext pointer or zero before it is set.
    let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as usize;
    if raw != 0 {
        let context = raw as *mut TrayContext;
        match msg {
            WM_TRAY_CALLBACK => {
                let notification = (lparam.0 as u32) & 0xFFFF;
                match notification {
                    NIN_SELECT | NIN_KEYSELECT | WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                        // SAFETY: the context is alive; only the Sender is
                        // cloned and sending never touches the tray window.
                        let events = unsafe { (*context).events.clone() };
                        let _ = events.send(HostEvent::Open);
                    }
                    WM_CONTEXTMENU | WM_RBUTTONUP => {
                        // SAFETY: context is live and the function holds no
                        // `&mut` across its modal TrackPopupMenuEx call.
                        unsafe { show_context_menu(context) };
                    }
                    _ => {}
                }
                return LRESULT(0);
            }
            WM_TRAY_REFRESH => {
                // SAFETY: context is live on the tray thread and no other
                // method borrow is active across this window-procedure call.
                unsafe { (*context).refresh() };
                return LRESULT(0);
            }
            WM_CLOSE => {
                // Do not borrow the context here: DestroyWindow synchronously
                // sends WM_DESTROY, whose handler borrows it to tear down.
                // SAFETY: `hwnd` is this message's window.
                let _ = unsafe { DestroyWindow(hwnd) };
                return LRESULT(0);
            }
            WM_DESTROY => {
                // SAFETY: the context is live until the loop ends and is
                // reclaimed only after this synchronous DestroyWindow returns.
                unsafe { (*context).teardown() };
                // SAFETY: PostQuitMessage has no preconditions.
                unsafe { PostQuitMessage(0) };
                return LRESULT(0);
            }
            _ => {
                // SAFETY: reading the Copy registered message id only.
                let taskbar_created = unsafe { (*context).taskbar_created };
                if taskbar_created != 0 && msg == taskbar_created {
                    // SAFETY: context is live and the handler holds no borrow
                    // across re-entrant calls (it only calls shell icon APIs).
                    unsafe { (*context).on_taskbar_created() };
                    return LRESULT(0);
                }
            }
        }
    }
    // SAFETY: standard default handling for every other message, including
    // WM_NCCREATE/WM_CREATE before GWLP_USERDATA is stored.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item<'a>(model: &'a [TrayMenuEntry], label: &str) -> &'a TrayMenuEntry {
        model
            .iter()
            .find(|entry| matches!(entry, TrayMenuEntry::Item { label: text, .. } if text == label))
            .unwrap_or_else(|| panic!("menu row missing: {label}"))
    }

    fn enabled(model: &[TrayMenuEntry], label: &str) -> bool {
        match item(model, label) {
            TrayMenuEntry::Item { enabled, .. } => *enabled,
            TrayMenuEntry::Separator => panic!("not an item: {label}"),
        }
    }

    fn labels(model: &[TrayMenuEntry]) -> Vec<&str> {
        model
            .iter()
            .map(|entry| match entry {
                TrayMenuEntry::Separator => "---",
                TrayMenuEntry::Item { label, .. } => label.as_str(),
            })
            .collect()
    }

    #[test]
    fn windows_menu_matches_the_linux_rows_and_actions() {
        let model = tray_menu_model(&TrayState::default());
        assert_eq!(
            labels(&model),
            vec![
                "Open Warp Scribe",
                "---",
                "Start dictation",
                "Stop dictation",
                "---",
                "History",
                "Settings",
                "---",
                "Retry failed take",
                "Resume media",
                "---",
                "Phase: Idle",
                "---",
                "Quit",
            ]
        );
        let expected_actions = [
            ("Open Warp Scribe", Some(TrayAction::Open), true),
            ("Start dictation", Some(TrayAction::Start), true),
            ("Stop dictation", Some(TrayAction::Stop), false),
            ("History", Some(TrayAction::OpenHistory), true),
            ("Settings", Some(TrayAction::OpenSettings), true),
            ("Retry failed take", Some(TrayAction::RetryLast), false),
            ("Resume media", Some(TrayAction::MediaResume), false),
            ("Phase: Idle", None, false),
            ("Quit", Some(TrayAction::Quit), true),
        ];
        for (label, action, is_enabled) in expected_actions {
            match item(&model, label) {
                TrayMenuEntry::Item {
                    action: actual,
                    enabled,
                    ..
                } => {
                    assert_eq!(*actual, action, "action for {label}");
                    assert_eq!(*enabled, is_enabled, "enablement for {label}");
                }
                TrayMenuEntry::Separator => panic!("not an item: {label}"),
            }
        }
    }

    #[test]
    fn command_ids_round_trip_to_host_events() {
        let mut seen = Vec::new();
        for action in TrayAction::ALL {
            let id = action.command_id();
            assert_ne!(id, 0, "zero means dismissed");
            assert!(!seen.contains(&id), "command ids are unique");
            seen.push(id);
            assert_eq!(TrayAction::from_command_id(id), Some(action));
            let event = action.host_event();
            let matches_expected = match action {
                TrayAction::Open => matches!(event, HostEvent::Open),
                TrayAction::Start => matches!(event, HostEvent::Start),
                TrayAction::Stop => matches!(event, HostEvent::Stop),
                TrayAction::OpenHistory => matches!(event, HostEvent::OpenHistory),
                TrayAction::OpenSettings => matches!(event, HostEvent::OpenSettings),
                TrayAction::RetryLast => matches!(event, HostEvent::RetryLast),
                TrayAction::MediaResume => matches!(event, HostEvent::MediaResume),
                TrayAction::Quit => matches!(event, HostEvent::Quit),
            };
            assert!(matches_expected, "{action:?} maps to its HostEvent");
        }
        assert_eq!(TrayAction::from_command_id(0), None);
        assert_eq!(TrayAction::from_command_id(999), None);
    }

    #[test]
    fn menu_enablement_follows_phase_retry_and_held_media() {
        let state_for = |phase: TrayPhase| TrayState {
            phase,
            detail: "a secret transcript sentence".into(),
            retry_available: false,
            held_players: Vec::new(),
        };

        // Idle: Start enabled, Stop disabled. Error: same actions (the user
        // can start a fresh take), but the phase label says Error.
        for (phase, start, stop) in [
            (TrayPhase::Idle, true, false),
            (TrayPhase::Error, true, false),
            (TrayPhase::Recording, false, true),
            (TrayPhase::Transcribing, false, true),
        ] {
            let state = state_for(phase);
            let model = tray_menu_model(&state);
            assert_eq!(
                enabled(&model, "Start dictation"),
                start,
                "Start enablement in {phase:?}"
            );
            assert_eq!(
                enabled(&model, "Stop dictation"),
                stop,
                "Stop enablement in {phase:?}"
            );
            assert!(enabled(&model, "Open Warp Scribe"));
            assert!(enabled(&model, "History"));
            assert!(enabled(&model, "Settings"));
            assert!(enabled(&model, "Quit"));
            assert!(!enabled(&model, "Retry failed take"));
            assert!(!enabled(&model, "Resume media"));
            let phase_label = format!("Phase: {}", phase.label());
            assert!(!enabled(&model, &phase_label), "phase row is disabled");
            assert_eq!(
                item(&model, &phase_label).clone(),
                TrayMenuEntry::Item {
                    action: None,
                    label: phase_label,
                    enabled: false,
                }
            );
        }

        // Recording with a failed take and a held player: Stop, Retry and
        // Resume enabled; Start disabled. No menu label carries the detail;
        // only the tooltip carries the bounded description.
        let state = TrayState {
            phase: TrayPhase::Recording,
            detail: "a secret transcript sentence".into(),
            retry_available: true,
            held_players: vec!["Spotify".into()],
        };
        let model = tray_menu_model(&state);
        assert!(!enabled(&model, "Start dictation"));
        assert!(enabled(&model, "Stop dictation"));
        assert!(enabled(&model, "Retry failed take"));
        assert!(enabled(&model, "Resume media"));
        for entry in &model {
            if let TrayMenuEntry::Item { label, .. } = entry {
                assert!(
                    !label.contains("secret transcript"),
                    "menu labels never carry transcript text: {label}"
                );
            }
        }
        let tip = tooltip_text(&state);
        assert!(tip.starts_with("Warp Scribe\r\nRecording — "));
        assert!(tip.contains("a secret transcript sentence"));

        // Idle again with nothing held: both optional rows disable again.
        let idle = tray_menu_model(&TrayState::default());
        assert!(enabled(&idle, "Start dictation"));
        assert!(!enabled(&idle, "Stop dictation"));
        assert!(!enabled(&idle, "Retry failed take"));
        assert!(!enabled(&idle, "Resume media"));
    }

    #[test]
    fn tooltip_title_and_description_are_bounded_to_the_notify_array() {
        let idle = tooltip_text(&TrayState::default());
        assert_eq!(idle, "Warp Scribe\r\nIdle — No transcript yet");
        assert!(idle.encode_utf16().count() <= TOOLTIP_MAX_UNITS);
        assert_eq!(NOTIFY_TOOLTIP_UNITS, 128);

        let state = TrayState {
            phase: TrayPhase::Recording,
            detail: format!("  hello\n\tworld\0\u{0007} {}", "x".repeat(400)),
            retry_available: false,
            held_players: Vec::new(),
        };
        let tip = tooltip_text(&state);
        assert!(tip.starts_with("Warp Scribe\r\nRecording — hello world "));
        assert!(!tip.contains('\0'), "no interior NUL in the tooltip");
        assert_eq!(tip.matches('\n').count(), 1, "only the title line break");
        assert!(
            tip.split_once("\r\n")
                .expect("title + description")
                .1
                .find('\r')
                .is_none()
        );
        assert!(!tip.contains('\t'));
        assert!(tip.ends_with('…'));
        assert!(tip.encode_utf16().count() <= TOOLTIP_MAX_UNITS);
        let detail = crate::tray::bounded_detail(&state.detail);
        assert!(detail.chars().count() <= crate::tray::DETAIL_MAX_CHARS);

        // Astral characters are two UTF-16 units each; truncation never
        // splits a surrogate pair and stays within the shipped szTip budget.
        let emoji = TrayState {
            phase: TrayPhase::Error,
            detail: "😀".repeat(200),
            retry_available: false,
            held_players: Vec::new(),
        };
        let tip = tooltip_text(&emoji);
        assert!(tip.starts_with("Warp Scribe\r\nError — "));
        assert!(tip.ends_with('…'));
        assert!(tip.encode_utf16().count() <= TOOLTIP_MAX_UNITS);
        assert!(tip.is_char_boundary(tip.len()));

        // The fixed-size shell buffer receives the units plus a terminator and
        // nothing stale after it.
        let mut buffer = [0xFFFFu16; NOTIFY_TOOLTIP_UNITS];
        write_tip(&mut buffer, &tip);
        let terminator = buffer
            .iter()
            .position(|unit| *unit == 0)
            .expect("terminated tooltip");
        assert!(terminator < NOTIFY_TOOLTIP_UNITS);
        assert_eq!(
            String::from_utf16(&buffer[..terminator]).expect("UTF-16"),
            tip
        );
        assert!(buffer[terminator..].iter().all(|unit| *unit == 0));
    }

    #[test]
    fn tooltip_truncation_respects_tiny_budgets_and_whitespace() {
        assert_eq!(truncate_utf16("abcdef", 6), "abcdef");
        assert_eq!(truncate_utf16("abcdef", 4), "abc…");
        assert_eq!(truncate_utf16("😀😀", 4), "😀😀");
        assert_eq!(truncate_utf16("😀😀", 3), "😀…");
        assert_eq!(truncate_utf16("😀😀", 2), "…");
        assert_eq!(truncate_utf16("abc", 0), "");
        assert_eq!(truncate_utf16("a b c d", 6), "a b c…");
        assert_eq!(truncate_utf16("ab cd", 4), "ab…");
    }

    #[test]
    fn argb_pixels_convert_to_straight_alpha_bgra() {
        assert_eq!(
            argb_to_bgra(&[10, 20, 30, 40, 255, 230, 90, 90]),
            vec![40, 30, 20, 10, 90, 90, 230, 255]
        );
        let pixmap = tray_icon::pixmap(TrayPhase::Recording, 32, [230, 90, 90]);
        let bgra = argb_to_bgra(&pixmap);
        assert_eq!(bgra.len(), 32 * 32 * 4);
        let pixels = bgra.as_chunks::<4>().0;
        let has_translucent = pixels.iter().any(|pixel| pixel[3] > 0 && pixel[3] < 255);
        assert!(has_translucent, "anti-aliased glyph edges carry alpha");
        assert!(
            pixels.iter().any(|pixel| pixel[3] == 255
                && pixel[0] == 90
                && pixel[1] == 90
                && pixel[2] == 230)
        );
    }

    #[test]
    fn icon_conversion_produces_real_hicon_handles_without_the_shell() {
        for phase in [
            TrayPhase::Idle,
            TrayPhase::Recording,
            TrayPhase::Transcribing,
            TrayPhase::Error,
        ] {
            let pixmap = tray_icon::pixmap(phase, 32, [230, 90, 90]);
            let handle = create_icon_from_argb(&pixmap, 32)
                .unwrap_or_else(|error| panic!("{phase:?} icon: {error}"));
            assert!(!handle.is_invalid());
            // The owned wrapper destroys the handle on drop.
            let owned = OwnedIcon {
                handle,
                spec: IconSpec {
                    phase,
                    tint: [230, 90, 90],
                    size: 32,
                },
            };
            drop(owned);
        }
        // A 16-pixel glyph (100% DPI small icon metric) also converts.
        let small = tray_icon::pixmap(TrayPhase::Idle, 16, [200, 200, 200]);
        let handle = create_icon_from_argb(&small, 16).expect("16px icon");
        drop(OwnedIcon {
            handle,
            spec: IconSpec {
                phase: TrayPhase::Idle,
                tint: [200, 200, 200],
                size: 16,
            },
        });

        assert!(create_icon_from_argb(&small, 32).is_err());
        assert!(create_icon_from_argb(&[], 0).is_err());
        assert!(create_icon_from_argb(&small, 512).is_err());
    }

    #[test]
    fn small_icon_metric_falls_back_to_the_tray_default() {
        assert_eq!(normalized_icon_size(16), 16);
        assert_eq!(normalized_icon_size(24), 24);
        assert_eq!(normalized_icon_size(32), 32);
        assert_eq!(normalized_icon_size(0), TRAY_ICON_SIZE);
        assert_eq!(normalized_icon_size(-1), TRAY_ICON_SIZE);
        assert_eq!(normalized_icon_size(7), TRAY_ICON_SIZE);
        assert_eq!(normalized_icon_size(512), TRAY_ICON_SIZE);
    }

    #[test]
    fn tray_phases_keep_the_shared_mapping_and_labels() {
        use warp_scribe_core::session::Phase as CorePhase;
        assert_eq!(TrayPhase::from_core(CorePhase::Idle), TrayPhase::Idle);
        assert_eq!(
            TrayPhase::from_core(CorePhase::Connecting),
            TrayPhase::Recording
        );
        assert_eq!(
            TrayPhase::from_core(CorePhase::Recording),
            TrayPhase::Recording
        );
        assert_eq!(
            TrayPhase::from_core(CorePhase::Finalising),
            TrayPhase::Transcribing
        );
        assert_eq!(TrayPhase::from_core(CorePhase::Error), TrayPhase::Error);
        for (phase, label) in [
            (TrayPhase::Idle, "Idle"),
            (TrayPhase::Recording, "Recording"),
            (TrayPhase::Transcribing, "Transcribing"),
            (TrayPhase::Error, "Error"),
        ] {
            assert_eq!(phase.label(), label);
            let tint = phase_tint(phase);
            assert!(tint.iter().any(|channel| *channel != 0));
        }
    }
}
