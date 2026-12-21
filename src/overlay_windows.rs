//! Windows non-activating click-through overlay support (T43.3).
//!
//! GPUI's Windows backend renders through DirectComposition
//! (`WS_EX_NOREDIRECTIONBITMAP` plus a premultiplied swap chain) and maps
//! [`gpui::WindowKind::PopUp`] to a tool window that starts topmost. The
//! overlay uses `WindowBackgroundAppearance::Transparent` and the same inset
//! rounded card and shadow as the Linux layer surface, so the premultiplied
//! DirectComposition swap chain composites the surround per pixel. What GPUI
//! does not have is a Wayland-style empty input region: `set_input_region` is a
//! no-op on Windows, and `focus: false` alone only chooses `SW_SHOWNOACTIVATE`
//! for the first show while leaving an ordinary, activatable application window
//! behind. The host therefore creates the overlay hidden
//! (`WindowOptions.show = false`) and, as soon as the raw `cx.open_window` task
//! resolves, takes the exact HWND from
//! `raw_window_handle::HasWindowHandle` and applies and validates the native
//! overlay contract in the same host update before any further await. The
//! window is shown only after the styles and placement are in place, so
//! GPUI's first frame cannot flash an unstyled, activatable window:
//!
//! * `WS_EX_NOACTIVATE` and `SW_SHOWNOACTIVATE`: the window never becomes
//!   foreground when shown or clicked. Nothing here calls
//!   `SetForegroundWindow`, `SetActiveWindow`, `SetFocus` or `ShowWindow` with
//!   an activating command.
//! * `WS_EX_TOOLWINDOW` with `WS_EX_APPWINDOW` cleared: no taskbar button and
//!   no Alt+Tab entry.
//! * `WS_EX_TRANSPARENT | WS_EX_LAYERED`: the whole rectangle is click-through
//!   to whatever is underneath. `WS_EX_NOREDIRECTIONBITMAP` is kept from GPUI
//!   for its DirectComposition surface, so the transparent surround and rounded
//!   card composite per pixel instead of through an opaque redirection surface.
//! * `HWND_TOPMOST` / `WS_EX_TOPMOST` through `SetWindowPos` with
//!   `SWP_NOACTIVATE`: above normal windows, including borderless fullscreen
//!   ones, without taking focus.
//! * Bottom-centre of the foreground window's monitor work area (cursor and
//!   primary-monitor fallbacks), computed from that monitor's effective DPI in
//!   physical pixels, with clamping when the work area is too small.
//!
//! If any step fails, [`apply_overlay_window`] hides the native window before
//! returning the error; the host then removes the GPUI window as well, so no
//! focusable fallback stays mapped. Placement, monitor selection and the
//! style-bit checks are pure functions covered by headless unit tests: no test
//! in this module creates or touches an HWND.

use std::ffi::c_void;

use anyhow::{bail, ensure};
use gpui::Window;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    CreateEllipticRgn, DeleteObject, EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR,
    MONITORINFO, SetWindowRgn,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GetCursorPos, GetForegroundWindow, GetLayeredWindowAttributes, GetWindowLongPtrW,
    GetWindowRect, HWND_TOPMOST, IsWindow, IsWindowVisible, LWA_ALPHA, MONITORINFOF_PRIMARY,
    SW_HIDE, SW_SHOWNOACTIVATE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_SHOWWINDOW,
    SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowPos, ShowWindow, ShowWindowAsync,
    WS_EX_APPWINDOW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT,
};
use windows::core::BOOL;

#[cfg(test)]
use crate::overlay::OVERLAY_RESULT_HEIGHT;
use crate::overlay::{
    OVERLAY_BOTTOM_MARGIN, OVERLAY_HEIGHT, OVERLAY_MIC_CARD_WIDTH, OVERLAY_MIC_HEIGHT,
    OVERLAY_MIC_WIDTH, OVERLAY_WIDTH, OverlayAnchor,
};

#[link(name = "dwmapi")]
unsafe extern "system" {
    fn DwmSetWindowAttribute(
        hwnd: *mut c_void,
        attribute: u32,
        value: *const c_void,
        value_size: u32,
    ) -> i32;
}

/// Windows 11 outlines overlapped pop-up windows with a thin DWM border with
/// rounded top corners. GPUI clears that border when it creates a `PopUp`, but
/// our native setup then re-applies the extended style and
/// `SWP_FRAMECHANGED`, which makes the compositor restore it. On the tiny
/// transparent microphone window only the straight top segment remains
/// visible — the stray horizontal line above the circle. Clear it again after
/// the native placement/show pass. Best-effort so pre-Windows-11 systems
/// without the attribute simply ignore it.
fn suppress_dwm_popup_border(hwnd: HWND) {
    const DWMWA_BORDER_COLOR: u32 = 34;
    const DWMWA_COLOR_NONE: u32 = 0xFFFF_FFFE;
    let color = DWMWA_COLOR_NONE;
    // SAFETY: `hwnd` is the live overlay window on this UI thread and `color`
    // is a correctly sized u32 for DWMWA_BORDER_COLOR.
    let _ = unsafe {
        DwmSetWindowAttribute(
            hwnd.0,
            DWMWA_BORDER_COLOR,
            (&color as *const u32).cast::<c_void>(),
            std::mem::size_of::<u32>() as u32,
        )
    };
}

/// Bounds of the native circular clip retained while the overlay is only the
/// microphone button. The 64 logical-px circle is centred in the 96 logical-px
/// mic window; a 42 logical-px radius keeps every antialiased edge pixel and
/// gives the button a round hit area, while clipping the stray top row that
/// GPUI's transparent client paints above its 80x72 content area (and any
/// residual DWM outline) out of the visible window. Other overlay layouts
/// clear the region so their full card remains interactive.
fn microphone_region_bounds(placement: OverlayPlacement, dpi: u32) -> (i32, i32, i32, i32) {
    let scale = dpi as f32 / 96.0;
    let radius = ((OVERLAY_MIC_CARD_WIDTH / 2.0 + 10.0) * scale).round() as i32;
    let center_x = placement.width / 2;
    let center_y = placement.height / 2;
    (
        center_x - radius,
        center_y - radius,
        center_x + radius,
        center_y + radius,
    )
}

/// Clip a mic-only overlay to its circle (or restore the full rectangular
/// window for every other layout). A zero return from `SetWindowRgn` means
/// the region was not applied; the system owns a successfully applied region.
fn apply_overlay_region(
    hwnd: HWND,
    placement: OverlayPlacement,
    logical_width: f32,
    logical_height: f32,
    dpi: u32,
) {
    let mic_only = (logical_width - OVERLAY_MIC_WIDTH).abs() < 0.01
        && (logical_height - OVERLAY_MIC_HEIGHT).abs() < 0.01;
    if !mic_only {
        // SAFETY: `hwnd` is the live overlay window and None removes its region.
        let _ = unsafe { SetWindowRgn(hwnd, None, true) };
        return;
    }
    let (left, top, right, bottom) = microphone_region_bounds(placement, dpi);
    // SAFETY: coordinates are relative to our window; the returned HRGN is
    // either transferred to Windows by SetWindowRgn or deleted on failure.
    let region = unsafe { CreateEllipticRgn(left, top, right, bottom) };
    if region.is_invalid() {
        return;
    }
    if unsafe { SetWindowRgn(hwnd, Some(region), true) } == 0 {
        let _ = unsafe { DeleteObject(region.into()) };
    }
}

/// The overlay footprint and position in physical virtual-screen pixels, ready
/// for `SetWindowPos`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OverlayPlacement {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl OverlayPlacement {
    /// Right edge (exclusive), in physical screen pixels.
    pub const fn right(self) -> i32 {
        self.x.saturating_add(self.width)
    }

    /// Bottom edge (exclusive), in physical screen pixels.
    pub const fn bottom(self) -> i32 {
        self.y.saturating_add(self.height)
    }
}

/// What the native adapter applied, for logging by the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OverlayApplied {
    /// Physical pixel rectangle given to `SetWindowPos`.
    pub placement: OverlayPlacement,
    /// Effective DPI of the selected monitor (96 = 100 %).
    pub dpi: u32,
    /// Whether the selected monitor is the primary one.
    pub monitor_primary: bool,
}

impl OverlayApplied {
    /// The actual bottom-centre anchor Windows accepted, converted back to
    /// logical screen pixels. Dragging starts from this measured placement
    /// instead of GPUI's reported window origin, whose popup bounds can differ
    /// by the invisible resize border.
    pub fn logical_anchor(self) -> OverlayAnchor {
        let scale = f64::from(effective_dpi(self.dpi)) / 96.0;
        OverlayAnchor {
            x: ((f64::from(self.placement.x) + f64::from(self.placement.width) / 2.0) / scale)
                as f32,
            y: ((f64::from(self.placement.y) + f64::from(self.placement.height)) / scale) as f32,
        }
    }
}

/// A screen rectangle in physical pixels (the coordinate space of Win32
/// `RECT`s, including negative origins on monitors left of or above the
/// primary one).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PixelRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl PixelRect {
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    /// Width in pixels (zero or negative for a degenerate rectangle).
    pub const fn width(self) -> i32 {
        self.right.saturating_sub(self.left)
    }

    /// Height in pixels (zero or negative for a degenerate rectangle).
    pub const fn height(self) -> i32 {
        self.bottom.saturating_sub(self.top)
    }

    /// Squared distance from a point to the half-open rectangle: zero when the
    /// rectangle contains the point, otherwise the distance to its nearest
    /// pixel. `i128` keeps the result finite for the whole `i32` coordinate
    /// range of a virtual desktop.
    fn squared_distance_to(self, x: i32, y: i32) -> i128 {
        let distance = |value: i32, start: i32, end: i32| -> i128 {
            let value = i128::from(value);
            let start = i128::from(start);
            let end = i128::from(end);
            if value < start {
                start - value
            } else if value >= end {
                value - end + 1
            } else {
                0
            }
        };
        let dx = distance(x, self.left, self.right);
        let dy = distance(y, self.top, self.bottom);
        dx * dx + dy * dy
    }
}

impl From<RECT> for PixelRect {
    fn from(rect: RECT) -> Self {
        Self::new(rect.left, rect.top, rect.right, rect.bottom)
    }
}

/// One display monitor as the placement rule sees it: its full bounds (used to
/// decide which display owns the anchor point), its work area (excluding the
/// taskbar and other appbars), effective DPI and primary flag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MonitorGeometry {
    pub bounds: PixelRect,
    pub work_area: PixelRect,
    pub dpi: u32,
    pub primary: bool,
}

/// A rectangle in logical (96-DPI) pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LogicalRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl LogicalRect {
    pub const fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Right edge (exclusive).
    pub fn right(self) -> f64 {
        self.x + self.width
    }

    /// Bottom edge (exclusive).
    pub fn bottom(self) -> f64 {
        self.y + self.height
    }
}

/// A usable effective DPI. Zero is the only value Win32 reports when it has no
/// DPI information; treat that (and any caller passing zero) as 96.
fn effective_dpi(dpi: u32) -> u32 {
    if dpi == 0 { 96 } else { dpi }
}

/// Convert a physical-pixel screen rectangle to logical pixels at `dpi`.
///
/// Windows reports monitor work areas (`MONITORINFO::rcWork`) in physical
/// pixels even for a per-monitor-DPI-aware process. Dividing by the monitor's
/// own effective scale (`dpi / 96`) gives the logical coordinate space GPUI
/// layouts in, including negative origins on secondary monitors.
pub fn physical_to_logical(rect: PixelRect, dpi: u32) -> LogicalRect {
    let scale = f64::from(effective_dpi(dpi)) / 96.0;
    LogicalRect {
        x: f64::from(rect.left) / scale,
        y: f64::from(rect.top) / scale,
        width: f64::from(rect.width()) / scale,
        height: f64::from(rect.height()) / scale,
    }
}

/// Convert a logical-pixel rectangle back to physical pixels at `dpi`,
/// rounding each value to the nearest physical pixel.
fn logical_to_physical(rect: LogicalRect, dpi: u32) -> OverlayPlacement {
    let scale = f64::from(effective_dpi(dpi)) / 96.0;
    let to_pixels = |value: f64| (value * scale).round() as i32;
    OverlayPlacement {
        x: to_pixels(rect.x),
        y: to_pixels(rect.y),
        width: to_pixels(rect.width),
        height: to_pixels(rect.height),
    }
}

/// Place the fixed overlay footprint in a logical work area, bottom-centre,
/// with [`OVERLAY_BOTTOM_MARGIN`] between the card and the work-area bottom.
///
/// The footprint never changes size. If the work area is narrower than the
/// overlay, or too short for the footprint plus the bottom margin, the origin
/// is clamped to the work-area top-left instead of moving off it (so the
/// overlay stays anchored to where the work area begins and the surplus
/// extends right/down).
pub fn place_bottom_centre(work_area: LogicalRect) -> LogicalRect {
    place_bottom_centre_for(work_area, OVERLAY_WIDTH, OVERLAY_HEIGHT)
}

/// [`place_bottom_centre`] for an explicit logical footprint. The interactive
/// overlay result and collapsed microphone use different footprints while
/// keeping the same bottom margin and horizontal centring.
pub fn place_bottom_centre_for(work_area: LogicalRect, width: f32, height: f32) -> LogicalRect {
    let width = f64::from(width);
    let height = f64::from(height);
    let margin = f64::from(OVERLAY_BOTTOM_MARGIN);
    let centred_x = work_area.x + (work_area.width - width) / 2.0;
    let bottom_y = work_area.y + work_area.height - height - margin;
    LogicalRect {
        x: centred_x.max(work_area.x),
        y: bottom_y.max(work_area.y),
        width,
        height,
    }
}

/// The physical-pixel rectangle for the overlay on a monitor with this
/// physical work area and effective DPI: the work area is scaled to logical
/// pixels, the card is placed bottom-centre with its bottom margin and
/// clamped, then the result is scaled back to physical pixels for Win32.
pub fn overlay_placement(work_area: PixelRect, dpi: u32) -> OverlayPlacement {
    overlay_placement_for(work_area, dpi, OVERLAY_WIDTH, OVERLAY_HEIGHT)
}

/// [`overlay_placement`] for an explicit logical footprint.
pub fn overlay_placement_for(
    work_area: PixelRect,
    dpi: u32,
    width: f32,
    height: f32,
) -> OverlayPlacement {
    let dpi = effective_dpi(dpi);
    let logical = place_bottom_centre_for(physical_to_logical(work_area, dpi), width, height);
    logical_to_physical(logical, dpi)
}

/// Place an interactive overlay footprint around a remembered logical
/// bottom-centre `anchor` (the point the user dragged the microphone to).
/// The footprint is clamped inside the monitor's work area so no part of the
/// card can be dropped off-screen.
pub fn anchored_overlay_placement(
    work_area: PixelRect,
    dpi: u32,
    width: f32,
    height: f32,
    anchor: OverlayAnchor,
) -> OverlayPlacement {
    let dpi = effective_dpi(dpi);
    let scale = f64::from(dpi) / 96.0;
    let physical_width = (f64::from(width) * scale).round() as i32;
    let physical_height = (f64::from(height) * scale).round() as i32;
    let anchor_x = (f64::from(anchor.x) * scale).round() as i32;
    let anchor_y = (f64::from(anchor.y) * scale).round() as i32;
    let clamp = |value: i32, low: i32, high: i32| value.clamp(low, high.max(low));
    let min_x = work_area.left;
    let max_x = work_area.right.saturating_sub(physical_width);
    let min_y = work_area.top;
    let max_y = work_area.bottom.saturating_sub(physical_height);
    OverlayPlacement {
        x: clamp(anchor_x.saturating_sub(physical_width / 2), min_x, max_x),
        y: clamp(anchor_y.saturating_sub(physical_height), min_y, max_y),
        width: physical_width,
        height: physical_height,
    }
}

/// Pick the monitor under a dragged logical anchor. Each monitor's work area
/// is converted with its own effective DPI; a point in no work area falls
/// back to the nearest monitor by physical distance.
pub fn select_monitor_for_anchor(
    monitors: &[MonitorGeometry],
    anchor: OverlayAnchor,
) -> Option<usize> {
    if let Some(index) = monitors.iter().position(|monitor| {
        let scale = f64::from(effective_dpi(monitor.dpi)) / 96.0;
        let x = (f64::from(anchor.x) * scale).round() as i32;
        let y = (f64::from(anchor.y) * scale).round() as i32;
        x >= monitor.work_area.left
            && x < monitor.work_area.right
            && y >= monitor.work_area.top
            && y < monitor.work_area.bottom
    }) {
        return Some(index);
    }
    let mut best: Option<(usize, i128)> = None;
    for (index, monitor) in monitors.iter().enumerate() {
        let scale = f64::from(effective_dpi(monitor.dpi)) / 96.0;
        let x = (f64::from(anchor.x) * scale).round() as i32;
        let y = (f64::from(anchor.y) * scale).round() as i32;
        let distance = monitor.work_area.squared_distance_to(x, y);
        if best.is_none_or(|(_, best_distance)| distance < best_distance) {
            best = Some((index, distance));
        }
    }
    best.map(|(index, _)| index)
}

/// Multi-monitor selection rule.
///
/// Pick the monitor whose full bounds contain `(x, y)`. If the point is in the
/// gap between monitors or beyond them all (a virtual desktop is not a
/// rectangle), pick the monitor with the nearest pixel to the point. Equal
/// distances (for example on a shared edge or with mirrored displays) prefer
/// the primary monitor, then the earliest monitor in enumeration order.
pub fn select_monitor_for_point(monitors: &[MonitorGeometry], x: i32, y: i32) -> Option<usize> {
    let mut best: Option<(usize, i128)> = None;
    for (index, monitor) in monitors.iter().enumerate() {
        let distance = monitor.bounds.squared_distance_to(x, y);
        let better = match best {
            None => true,
            Some((best_index, best_distance)) => {
                distance < best_distance
                    || (distance == best_distance
                        && monitor.primary
                        && !monitors[best_index].primary)
            }
        };
        if better {
            best = Some((index, distance));
        }
    }
    best.map(|(index, _)| index)
}

/// Which monitor the overlay belongs on.
///
/// The working target is the foreground window (the app receiving the
/// dictation), so the overlay appears on the monitor where the user is typing
/// even if the mouse pointer rests on another display. Its window rectangle's
/// centre is the anchor point. With no foreground window or a degenerate
/// window rectangle, the cursor position is used; when even that is
/// unavailable the primary monitor (else the first enumerated) is used.
fn select_target_monitor(monitors: &[MonitorGeometry]) -> Option<MonitorGeometry> {
    if monitors.is_empty() {
        return None;
    }

    let mut anchor: Option<(i32, i32)> = None;
    let foreground = unsafe { GetForegroundWindow() };
    if !foreground.is_invalid() {
        let mut rect = RECT::default();
        if unsafe { GetWindowRect(foreground, &mut rect) }.is_ok()
            && rect.right > rect.left
            && rect.bottom > rect.top
        {
            let centre_x = (i64::from(rect.left) + i64::from(rect.right)) / 2;
            let centre_y = (i64::from(rect.top) + i64::from(rect.bottom)) / 2;
            anchor = Some((centre_x as i32, centre_y as i32));
        }
    }
    if anchor.is_none() {
        let mut cursor = POINT::default();
        if unsafe { GetCursorPos(&mut cursor) }.is_ok() {
            anchor = Some((cursor.x, cursor.y));
        }
    }

    let index = anchor
        .and_then(|(x, y)| select_monitor_for_point(monitors, x, y))
        .or_else(|| monitors.iter().position(|monitor| monitor.primary))
        .unwrap_or(0);
    Some(monitors[index])
}

/// Enumerate the interactive desktop's monitors with their physical bounds,
/// work areas, effective DPI and primary flag. Never called from tests.
fn enumerate_monitors() -> Vec<MonitorGeometry> {
    unsafe extern "system" fn collect(
        monitor: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        lparam: LPARAM,
    ) -> BOOL {
        // SAFETY: `lparam` is the pointer to `monitors` in `enumerate_monitors`,
        // which outlives the synchronous `EnumDisplayMonitors` call.
        let monitors = unsafe { &mut *(lparam.0 as *mut Vec<MonitorGeometry>) };
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: `monitor` is supplied by EnumDisplayMonitors and `info` is a
        // live, correctly sized MONITORINFO for the duration of the call.
        if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
            let mut dpi_x = 0u32;
            let mut dpi_y = 0u32;
            // SAFETY: `monitor` is a valid monitor handle; the output pointers
            // refer to live stack variables. A failure leaves DPI at zero,
            // which `effective_dpi` treats as 96.
            let dpi =
                if unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) }
                    .is_ok()
                    && dpi_x != 0
                {
                    dpi_x
                } else {
                    96
                };
            monitors.push(MonitorGeometry {
                bounds: PixelRect::new(
                    info.rcMonitor.left,
                    info.rcMonitor.top,
                    info.rcMonitor.right,
                    info.rcMonitor.bottom,
                ),
                work_area: PixelRect::new(
                    info.rcWork.left,
                    info.rcWork.top,
                    info.rcWork.right,
                    info.rcWork.bottom,
                ),
                dpi,
                primary: info.dwFlags & MONITORINFOF_PRIMARY != 0,
            });
        }
        BOOL(1)
    }

    let mut monitors: Vec<MonitorGeometry> = Vec::new();
    // SAFETY: no device context or clip rectangle is needed; the callback
    // appends to `monitors`, which outlives this synchronous enumeration.
    let _ = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(collect),
            LPARAM(std::ptr::from_mut(&mut monitors) as isize),
        )
    };
    monitors
}

/// The extended styles the native overlay contract requires. Interactive
/// overlay mode deliberately clears `WS_EX_TRANSPARENT` so pointer events
/// reach the result card / microphone; it stays non-activating, tool-window,
/// topmost, layered and on the DirectComposition path.
const fn required_overlay_styles(interactive: bool) -> u32 {
    WS_EX_LAYERED.0
        | if interactive { 0 } else { WS_EX_TRANSPARENT.0 }
        | WS_EX_NOACTIVATE.0
        | WS_EX_TOOLWINDOW.0
        | WS_EX_TOPMOST.0
}

/// Compute the overlay's extended style from the one GPUI created the window
/// with: keep its rendering bits (notably `WS_EX_NOREDIRECTIONBITMAP` for
/// DirectComposition), drop the taskbar/Alt+Tab opt-in, and add the layered
/// click-through, no-activate, tool-window and topmost bits.
pub fn overlay_ex_style(current: u32) -> u32 {
    overlay_ex_style_for(current, false)
}

/// [`overlay_ex_style`] for an interactive or click-through overlay.
pub fn overlay_ex_style_for(current: u32, interactive: bool) -> u32 {
    (current & !WS_EX_APPWINDOW.0 & !WS_EX_TRANSPARENT.0) | required_overlay_styles(interactive)
}

/// Check the styles read back from the native window after applying them.
/// Returns one human-readable problem per violated part of the contract; an
/// empty vector means the window is topmost, non-activating, out of the
/// taskbar/Alt+Tab, click-through and still on the per-pixel composition path.
pub fn overlay_ex_style_problems(style: u32) -> Vec<&'static str> {
    overlay_ex_style_problems_for(style, false)
}

/// [`overlay_ex_style_problems`] for an interactive or click-through overlay.
pub fn overlay_ex_style_problems_for(style: u32, interactive: bool) -> Vec<&'static str> {
    let mut problems = Vec::new();
    for (bit, name) in [
        (WS_EX_NOACTIVATE.0, "WS_EX_NOACTIVATE"),
        (WS_EX_TOOLWINDOW.0, "WS_EX_TOOLWINDOW"),
        (WS_EX_TOPMOST.0, "WS_EX_TOPMOST"),
        (WS_EX_LAYERED.0, "WS_EX_LAYERED"),
        (
            WS_EX_NOREDIRECTIONBITMAP.0,
            "WS_EX_NOREDIRECTIONBITMAP (DirectComposition surface)",
        ),
    ] {
        if style & bit == 0 {
            problems.push(name);
        }
    }
    if interactive {
        if style & WS_EX_TRANSPARENT.0 != 0 {
            problems.push("WS_EX_TRANSPARENT must be cleared for an interactive overlay");
        }
    } else if style & WS_EX_TRANSPARENT.0 == 0 {
        problems.push("WS_EX_TRANSPARENT");
    }
    if style & WS_EX_APPWINDOW.0 != 0 {
        problems.push("WS_EX_APPWINDOW must be cleared");
    }
    problems
}

/// The exact Win32 window handle behind a GPUI window.
fn win32_hwnd(window: &Window) -> anyhow::Result<HWND> {
    // `gpui::Window` also has an inherent `window_handle()` returning GPUI's
    // own `AnyWindowHandle`; the raw-window-handle trait method is the one
    // that yields the native Win32 HWND.
    let handle = HasWindowHandle::window_handle(window)
        .map_err(|error| anyhow::anyhow!("GPUI window has no native handle: {error}"))?;
    match handle.as_raw() {
        RawWindowHandle::Win32(native) => Ok(HWND(native.hwnd.get() as usize as *mut c_void)),
        _ => bail!("GPUI window did not expose a Win32 HWND"),
    }
}

/// The raw Win32 handle of the GPUI overlay window. The host reads this in a
/// short window update and then calls the HWND-only native adapters below
/// outside any GPUI `App` borrow, so the synchronous `WM_MOVE`/`WM_SIZE`/
/// `WM_SHOWWINDOW` notifications they raise can re-enter GPUI safely.
pub fn overlay_window_hwnd(window: &Window) -> anyhow::Result<isize> {
    win32_hwnd(window).map(|hwnd| hwnd.0 as isize)
}

/// Apply and validate the native overlay contract on a GPUI window just
/// created hidden by `cx.open_window`.
///
/// Must run on the UI thread in production, immediately after the open task
/// resolves and before any further await; this function performs the
/// non-activating show after the styles and placement are applied. On any
/// error the native window is hidden before returning, so the caller only has
/// to remove the GPUI window. Not for headless probes: GPUI's test windows
/// have no Win32 handle, and the host skips this adapter when
/// `App::is_test()` is true.
pub fn apply_overlay_window(window: &Window) -> anyhow::Result<OverlayApplied> {
    apply_overlay_window_layout(window, false, OVERLAY_WIDTH, OVERLAY_HEIGHT, None)
}

/// Apply the native overlay contract with an explicit pointer interactivity
/// and logical footprint. Interactive clickable overlays clear
/// `WS_EX_TRANSPARENT` and are positioned at the bottom-centre for their
/// current result/microphone size; non-overlay overlays stay click-through at
/// the standard footprint.
pub fn apply_overlay_window_layout(
    window: &Window,
    interactive: bool,
    logical_width: f32,
    logical_height: f32,
    anchor: Option<OverlayAnchor>,
) -> anyhow::Result<OverlayApplied> {
    let hwnd = win32_hwnd(window)?;
    apply_to_hwnd_layout(hwnd, interactive, logical_width, logical_height, anchor)
}

/// Apply the native overlay contract from a previously read raw HWND.
///
/// Production callers call this outside any GPUI `App` borrow: the synchronous
/// Win32 notifications raised by `SetWindowPos`/`ShowWindow` must be able to
/// update the GPUI window and schedule its next frame.
pub fn apply_overlay_hwnd_layout(
    hwnd: isize,
    interactive: bool,
    logical_width: f32,
    logical_height: f32,
    anchor: Option<OverlayAnchor>,
) -> anyhow::Result<OverlayApplied> {
    apply_to_hwnd_layout(
        HWND(hwnd as *mut c_void),
        interactive,
        logical_width,
        logical_height,
        anchor,
    )
}

/// Hide the native overlay window immediately. Called by the host before
/// removing the GPUI window so the topmost card disappears in the same tick;
/// errors (for example a GPUI test window with no HWND) are ignored.
pub fn hide_overlay_window(window: &Window) {
    if let Ok(hwnd) = win32_hwnd(window)
        && unsafe { IsWindow(Some(hwnd)) }.as_bool()
    {
        // Post the hide instead of calling ShowWindow synchronously: the host
        // may be inside a GPUI update, and the resulting visibility
        // notification must not re-enter the borrowed App.
        let _ = unsafe { ShowWindowAsync(hwnd, SW_HIDE) };
    }
}

/// Native half of [`apply_overlay_window_layout`]. Hides the window if any
/// step fails so a half-styled, possibly activatable window is never left
/// mapped.
fn apply_to_hwnd_layout(
    hwnd: HWND,
    interactive: bool,
    logical_width: f32,
    logical_height: f32,
    anchor: Option<OverlayAnchor>,
) -> anyhow::Result<OverlayApplied> {
    match apply_to_hwnd_inner(hwnd, interactive, logical_width, logical_height, anchor) {
        Ok(applied) => Ok(applied),
        Err(error) => {
            // SAFETY: `hwnd` is the window GPUI created on this UI thread.
            // Hiding is non-activating and idempotent; failure is irrelevant
            // because the error is what the caller needs to report.
            let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
            Err(error)
        }
    }
}

fn apply_to_hwnd_inner(
    hwnd: HWND,
    interactive: bool,
    logical_width: f32,
    logical_height: f32,
    anchor: Option<OverlayAnchor>,
) -> anyhow::Result<OverlayApplied> {
    // SAFETY: `hwnd` is the window GPUI created on this UI thread.
    if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        bail!("the GPUI overlay HWND is no longer valid");
    }

    let monitors = enumerate_monitors();
    let anchored_monitor =
        anchor.and_then(|anchor| select_monitor_for_anchor(&monitors, anchor).map(|i| monitors[i]));
    let Some(monitor) = anchored_monitor.or_else(|| select_target_monitor(&monitors)) else {
        bail!("no display monitor is available to position the overlay");
    };
    let dpi = effective_dpi(monitor.dpi);
    let placement = match anchor {
        Some(anchor) => anchored_overlay_placement(
            monitor.work_area,
            dpi,
            logical_width,
            logical_height,
            anchor,
        ),
        None => overlay_placement_for(monitor.work_area, dpi, logical_width, logical_height),
    };
    ensure!(
        placement.width > 0 && placement.height > 0,
        "the overlay footprint is empty at {dpi} DPI"
    );

    // SAFETY: `hwnd` is a live window owned by this process. Reading its
    // extended style has no side effects.
    let current_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
    let desired_style = overlay_ex_style_for(current_style, interactive);
    if desired_style != current_style {
        // SAFETY: changing GWL_EXSTYLE on our own window does not activate or
        // repaint it; SetWindowPos below flushes the cached frame styles.
        unsafe { SetWindowLongPtrW(hwnd, GWL_EXSTYLE, desired_style as isize) };
    }
    // A layered window stays off the desktop until its layered attributes are
    // supplied, even though WS_VISIBLE and IsWindowVisible are already true.
    // Keep the DirectComposition swap chain's per-pixel alpha and set the
    // layered alpha to fully opaque so DWM actually composes the window.
    // Without this call every mode of the overlay is created, "shown" and
    // reported visible while never appearing on screen.
    ensure!(
        desired_style & WS_EX_LAYERED.0 != 0,
        "the overlay window is missing WS_EX_LAYERED; layered opacity cannot be applied"
    );
    // SAFETY: `hwnd` is our live top-level window on this UI thread.
    unsafe { SetLayeredWindowAttributes(hwnd, COLORREF(0), OVERLAY_LAYERED_ALPHA, LWA_ALPHA) }
        .map_err(|error| {
            anyhow::anyhow!(
                "could not make the layered overlay window visible at {OVERLAY_LAYERED_ALPHA}/255 opacity: {error}"
            )
        })?;

    // Topmost placement, exact physical rectangle, style flush and show in one
    // non-activating call. `SW_SHOWNOACTIVATE` below is the explicit show
    // command; neither API activates or foregrounds the window.
    // SAFETY: `hwnd` is a live top-level window created on this UI thread.
    unsafe {
        SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            placement.x,
            placement.y,
            placement.width,
            placement.height,
            SWP_NOACTIVATE | SWP_FRAMECHANGED | SWP_SHOWWINDOW,
        )
    }
    .map_err(|error| {
        anyhow::anyhow!("could not place the overlay topmost on the target monitor: {error}")
    })?;
    // SAFETY: showing an existing window with SW_SHOWNOACTIVATE does not
    // activate it. Its return value reports the previous visibility, not
    // failure, so visibility is validated with IsWindowVisible below.
    let _ = unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
    // Native style re-application can resurrect Windows 11's popup border;
    // clear it after the placement/show pass so no line sits above the circle.
    suppress_dwm_popup_border(hwnd);
    // On the mic-only window a native circular region also clips the stray
    // unpainted top row outside the circle; expanded cards restore the full
    // rectangle so Copy, New dictation and the cancel X stay clickable.
    apply_overlay_region(hwnd, placement, logical_width, logical_height, dpi);

    // Validate what the window manager actually accepted before declaring the
    // overlay ready.
    // SAFETY: `hwnd` is still a live window owned by this process.
    let actual_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
    let problems = overlay_ex_style_problems_for(actual_style, interactive);
    ensure!(
        problems.is_empty(),
        "the overlay window rejected required native styles: {}",
        problems.join(", ")
    );
    let (layered_alpha, layered_flags) = layered_opacity(hwnd)?;
    ensure!(
        layered_opacity_is_visible(layered_alpha, layered_flags),
        "the overlay window did not accept its fully opaque layered attributes (alpha {layered_alpha}/255, flags {:#x})",
        layered_flags.0
    );
    // SAFETY: plain visibility query on our live window.
    ensure!(
        unsafe { IsWindowVisible(hwnd) }.as_bool(),
        "the overlay window is not visible after SW_SHOWNOACTIVATE"
    );

    Ok(OverlayApplied {
        placement,
        dpi,
        monitor_primary: monitor.primary,
    })
}

/// The layered-window opacity applied to the DirectComposition overlay. Fully
/// opaque here; the swap chain itself supplies the per-pixel transparency of
/// the rounded card surround.
pub const OVERLAY_LAYERED_ALPHA: u8 = 255;

/// Read back the layered attributes Windows accepted for `hwnd`.
fn layered_opacity(
    hwnd: HWND,
) -> anyhow::Result<(
    u8,
    windows::Win32::UI::WindowsAndMessaging::LAYERED_WINDOW_ATTRIBUTES_FLAGS,
)> {
    let mut alpha = 0u8;
    let mut flags =
        windows::Win32::UI::WindowsAndMessaging::LAYERED_WINDOW_ATTRIBUTES_FLAGS::default();
    // SAFETY: `hwnd` is a live window owned by this process and both output
    // pointers are valid stack locations for the duration of the call.
    unsafe { GetLayeredWindowAttributes(hwnd, None, Some(&mut alpha), Some(&mut flags)) }.map_err(
        |error| {
            anyhow::anyhow!("could not read back the overlay window's layered opacity: {error}")
        },
    )?;
    Ok((alpha, flags))
}

/// Whether the attributes Windows reports would actually compose the layered
/// overlay as a fully opaque, per-pixel-alpha DirectComposition surface.
fn layered_opacity_is_visible(
    alpha: u8,
    flags: windows::Win32::UI::WindowsAndMessaging::LAYERED_WINDOW_ATTRIBUTES_FLAGS,
) -> bool {
    alpha == OVERLAY_LAYERED_ALPHA && flags == LWA_ALPHA
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() < 1e-9,
            "expected {expected}, got {actual}"
        );
    }

    fn monitor(
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
        dpi: u32,
        primary: bool,
    ) -> MonitorGeometry {
        MonitorGeometry {
            bounds: PixelRect::new(left, top, right, bottom),
            work_area: PixelRect::new(left, top, right, bottom),
            dpi,
            primary,
        }
    }

    // ---- physical <-> logical DPI scaling -------------------------------

    #[test]
    fn physical_work_area_scales_to_logical_pixels_at_the_monitor_dpi() {
        let primary = physical_to_logical(PixelRect::new(0, 0, 1920, 1040), 96);
        assert_eq!(primary, LogicalRect::new(0.0, 0.0, 1920.0, 1040.0));

        // 150 % display: 2880x1560 physical is a 1920x1040 logical desktop.
        let scaled = physical_to_logical(PixelRect::new(0, 0, 2880, 1560), 144);
        assert_eq!(
            scaled,
            LogicalRect::new(0.0, 0.0, 1920.0, 1040.0),
            "physical work area is divided by dpi/96"
        );

        // 125 % display, fractional logical sizes stay exact in the math.
        let fractional = physical_to_logical(PixelRect::new(0, 0, 1920, 1300), 120);
        approx(fractional.width, 1536.0);
        approx(fractional.height, 1040.0);

        // Missing DPI information behaves as the 96-DPI default.
        assert_eq!(
            physical_to_logical(PixelRect::new(0, 0, 800, 600), 0),
            LogicalRect::new(0.0, 0.0, 800.0, 600.0)
        );
    }

    #[test]
    fn physical_to_logical_preserves_negative_monitor_origins() {
        // A 125 % monitor to the left of the primary has a negative physical
        // origin; the logical origin scales too.
        let logical = physical_to_logical(PixelRect::new(-2400, -300, 0, 1000), 120);
        approx(logical.x, -1920.0);
        approx(logical.y, -240.0);
        approx(logical.width, 1920.0);
        approx(logical.height, 1040.0);
    }

    // ---- bottom-centre placement ----------------------------------------

    #[test]
    fn placement_is_bottom_centred_in_the_logical_work_area_with_the_margin() {
        let logical = LogicalRect::new(0.0, 0.0, 1920.0, 1040.0);
        let placed = place_bottom_centre(logical);
        assert_eq!(placed.width, f64::from(OVERLAY_WIDTH));
        assert_eq!(placed.height, f64::from(OVERLAY_HEIGHT));
        approx(placed.x, (1920.0 - 520.0) / 2.0);
        approx(placed.y, 1040.0 - 124.0 - 40.0);
        approx((placed.x + placed.right()) / 2.0, 960.0);
        approx(logical.bottom() - placed.bottom(), 40.0);
    }

    #[test]
    fn placement_respects_a_work_area_inset_by_a_taskbar() {
        // Taskbar on the left and top: rcWork starts at (80, 48) and is smaller.
        let work = PixelRect::new(80, 48, 2000, 1128);
        let placed = overlay_placement(work, 96);
        // Width 1920 -> x = 80 + (1920-520)/2 = 780.
        assert_eq!(placed.x, 780);
        // Height 1080 -> y = 48 + 1080 - 124 - 40 = 964.
        assert_eq!(placed.y, 964);
        assert_eq!((placed.width, placed.height), (520, 124));
        // Bottom margin is measured from the work-area bottom, not the screen.
        assert_eq!(work.bottom - placed.bottom(), 40);
        assert_eq!(
            (placed.x + placed.right()) / 2,
            work.left + work.width() / 2
        );
    }

    #[test]
    fn placement_scales_the_footprint_and_margins_to_physical_pixels() {
        // 150 %: work area 2880x1560 physical (1920x1040 logical).
        let work = PixelRect::new(0, 0, 2880, 1560);
        let placed = overlay_placement(work, 144);
        assert_eq!(placed.width, 780, "520 logical px at 150 %");
        assert_eq!(placed.height, 186, "124 logical px at 150 %");
        assert_eq!(placed.x, 1050, "centred: (2880 - 780) / 2");
        assert_eq!(placed.y, 1314, "1560 - 186 - 60 (40 logical px margin)");
        assert_eq!(work.bottom - placed.bottom(), 60);
        assert_eq!(placed.x + placed.width / 2, work.right / 2);

        // 125 %: 650x155 physical footprint, 50 physical bottom margin.
        let placed = overlay_placement(PixelRect::new(0, 0, 2400, 1300), 120);
        assert_eq!((placed.width, placed.height), (650, 155));
        assert_eq!(placed.x, (2400 - 650) / 2);
        assert_eq!(placed.y, 1300 - 155 - 50);
        assert_eq!(1300 - placed.bottom(), 50);

        // 200 %: double every logical value.
        let placed = overlay_placement(PixelRect::new(0, 0, 3840, 2080), 192);
        assert_eq!((placed.width, placed.height), (1040, 248));
        assert_eq!(placed.x, 1400);
        assert_eq!(placed.y, 2080 - 248 - 80);
    }

    // ---- negative coordinates and secondary monitors --------------------

    #[test]
    fn secondary_monitor_with_negative_origin_is_centred_in_its_own_work_area() {
        // A 1920x1080 secondary display left of the primary, taskbar at its
        // bottom; virtual-screen x is negative throughout.
        let work = PixelRect::new(-1920, 0, 0, 1040);
        let placed = overlay_placement(work, 96);
        assert_eq!(placed.x, -1220, "-1920 + (1920 - 520) / 2");
        assert_eq!(placed.y, 876);
        assert_eq!(placed.width, 520);
        assert_eq!(placed.height, 124);
        assert!(
            placed.x < 0 && placed.right() <= 0,
            "stays on the left monitor"
        );
        assert_eq!(
            (placed.x + placed.right()) / 2,
            work.left + work.width() / 2
        );
        assert_eq!(work.bottom - placed.bottom(), 40);
    }

    #[test]
    fn negative_secondary_monitor_at_125_percent_scales_position_and_size() {
        // 1920x1080 logical at 125 % is 2400x1350 physical; with a 50 px
        // taskbar the physical work area is (-2400, 0, 0, 1300).
        let work = PixelRect::new(-2400, 0, 0, 1300);
        let placed = overlay_placement(work, 120);
        assert_eq!((placed.width, placed.height), (650, 155));
        assert_eq!(placed.x, -1525, "-2400 + (2400 - 650) / 2");
        assert_eq!(placed.y, 1300 - 155 - 50);
        assert_eq!(placed.x + placed.width / 2, -1200, "centred on the monitor");
        assert_eq!(1300 - placed.bottom(), 50, "40 logical px at 125 %");
        assert!(placed.right() < 0);
    }

    #[test]
    fn monitor_above_primary_with_negative_y_is_positioned_from_its_work_bottom() {
        let work = PixelRect::new(0, -1080, 1920, -40);
        let placed = overlay_placement(work, 96);
        assert_eq!(placed.x, 700);
        assert_eq!(placed.y, -40 - 124 - 40);
        assert!(placed.bottom() < 0);
        assert_eq!(work.bottom - placed.bottom(), 40);
    }

    // ---- clamping when the work area is smaller than the overlay -------

    #[test]
    fn placement_clamps_to_the_work_area_origin_when_narrower_than_the_overlay() {
        let work = LogicalRect::new(100.0, 50.0, 400.0, 1040.0);
        let placed = place_bottom_centre(work);
        assert_eq!(
            placed.x, 100.0,
            "instead of 100 + (400 - 520) / 2 = 40, the origin clamps to the work-area left"
        );
        assert_eq!(placed.width, f64::from(OVERLAY_WIDTH), "footprint is fixed");
        approx(placed.y, 50.0 + 1040.0 - 124.0 - 40.0);

        // Same rule on a negative-origin work area.
        let placed = place_bottom_centre(LogicalRect::new(-500.0, 0.0, 300.0, 1040.0));
        assert_eq!(placed.x, -500.0);
    }

    #[test]
    fn placement_clamps_below_the_margin_when_the_work_area_is_too_short() {
        let work = LogicalRect::new(10.0, 20.0, 1920.0, 140.0);
        let placed = place_bottom_centre(work);
        // Natural bottom placement would be 20 + 140 - 124 - 40 = -4.
        assert_eq!(placed.y, 20.0, "never above the work-area top");
        assert_eq!(placed.width, f64::from(OVERLAY_WIDTH));
        assert_eq!(placed.height, f64::from(OVERLAY_HEIGHT));

        // Tiny work area fails both checks independently.
        let tiny = place_bottom_centre(LogicalRect::new(-30.0, 12.0, 200.0, 90.0));
        assert_eq!((tiny.x, tiny.y), (-30.0, 12.0));
    }

    #[test]
    fn physical_placement_clamps_on_a_narrow_physical_work_area() {
        // 125 % display whose work area is only 400 physical px wide
        // (320 logical): the card keeps its 650 px physical width and is
        // pinned to the work-area left instead of starting left of it.
        let work = PixelRect::new(-800, 0, -400, 1300);
        let placed = overlay_placement(work, 120);
        assert_eq!(placed.width, 650);
        assert_eq!(placed.x, -800);
        assert_eq!(placed.y, 1300 - 155 - 50);
    }

    // ---- multi-monitor selection rule -----------------------------------

    #[test]
    fn selection_picks_the_monitor_containing_the_anchor_point() {
        let monitors = [
            monitor(0, 0, 1920, 1080, 96, true),
            monitor(1920, 0, 3840, 1080, 144, false),
            monitor(-2560, -200, 0, 1240, 96, false),
        ];
        assert_eq!(select_monitor_for_point(&monitors, 960, 540), Some(0));
        assert_eq!(select_monitor_for_point(&monitors, 2500, 700), Some(1));
        // Negative-coordinate secondary on the left.
        assert_eq!(select_monitor_for_point(&monitors, -100, 10), Some(2));
        // Boundary belongs to the monitor whose half-open bounds contain it.
        assert_eq!(select_monitor_for_point(&monitors, 1920, 100), Some(1));
        assert_eq!(select_monitor_for_point(&monitors, 0, 100), Some(0));
        assert_eq!(select_monitor_for_point(&monitors, -1, 100), Some(2));
    }

    #[test]
    fn selection_prefers_the_nearest_monitor_in_a_gap_and_primary_on_ties() {
        // Two monitors with a vertical gap between x=1920 and x=2021.
        let monitors = [
            monitor(2021, 0, 3941, 1080, 96, false),
            monitor(0, 0, 1920, 1080, 96, true),
        ];
        // In the gap: x=1950 is 31 px past the primary's last pixel (1919)
        // and 71 px before the right monitor's first pixel (2021).
        assert_eq!(select_monitor_for_point(&monitors, 1950, 500), Some(1));
        assert_eq!(select_monitor_for_point(&monitors, 2000, 500), Some(0));
        // x=1970 is 51 px from both sides: primary wins even though it is the
        // second entry in enumeration order.
        assert_eq!(select_monitor_for_point(&monitors, 1970, 500), Some(1));
        assert_eq!(select_monitor_for_point(&[], 0, 0), None);
    }

    #[test]
    fn mirrored_displays_prefer_the_primary_monitor() {
        let monitors = [
            monitor(0, 0, 1920, 1080, 96, false),
            monitor(0, 0, 1920, 1080, 96, true),
        ];
        assert_eq!(select_monitor_for_point(&monitors, 500, 500), Some(1));
    }

    #[test]
    fn placement_uses_the_selected_monitors_own_work_area_and_dpi() {
        // Primary at 96 DPI on the right, high-DPI secondary on the left;
        // selection picks by foreground anchor, then that monitor's work area
        // and effective DPI drive placement.
        let monitors = [
            monitor(-2880, 0, 0, 1620, 144, false),
            monitor(0, 0, 1920, 1040, 96, true),
        ];
        let selected = select_monitor_for_point(&monitors, -1000, 700).expect("secondary");
        let placed = overlay_placement(monitors[selected].work_area, monitors[selected].dpi);
        assert_eq!((placed.width, placed.height), (780, 186));
        assert_eq!(placed.x, -2880 + (2880 - 780) / 2);
        assert_eq!(placed.y, 1620 - 186 - 60);
        assert_eq!(1620 - placed.bottom(), 60);

        let selected = select_monitor_for_point(&monitors, 500, 500).expect("primary");
        let placed = overlay_placement(monitors[selected].work_area, monitors[selected].dpi);
        assert_eq!(placed.x, 700);
        assert_eq!(placed.y, 876);
    }

    // ---- native style contract (pure bit checks, no HWND) ---------------

    #[test]
    fn overlay_style_adds_the_non_activating_click_through_topmost_bits() {
        // What GPUI's Windows backend starts a normal/PopUp window with,
        // including the DirectComposition bit.
        let gpui_normal = WS_EX_APPWINDOW.0 | WS_EX_NOREDIRECTIONBITMAP.0;
        let styled = overlay_ex_style(gpui_normal);
        assert_eq!(styled & WS_EX_APPWINDOW.0, 0, "no taskbar button");
        for required in [
            WS_EX_NOACTIVATE.0,
            WS_EX_TOOLWINDOW.0,
            WS_EX_TOPMOST.0,
            WS_EX_TRANSPARENT.0,
            WS_EX_LAYERED.0,
            WS_EX_NOREDIRECTIONBITMAP.0,
        ] {
            assert_eq!(styled & required, required, "missing {required:#x}");
        }
        assert!(
            overlay_ex_style_problems(styled).is_empty(),
            "an applied overlay style passes validation"
        );

        // GPUI's PopUp initial style is already toolwindow + topmost and has
        // no APPWINDOW bit; applying the contract is idempotent.
        let gpui_popup = WS_EX_TOOLWINDOW.0 | WS_EX_TOPMOST.0 | WS_EX_NOREDIRECTIONBITMAP.0;
        let styled_popup = overlay_ex_style(gpui_popup);
        assert_eq!(overlay_ex_style(styled_popup), styled_popup);
        assert!(overlay_ex_style_problems(styled_popup).is_empty());
    }

    #[test]
    fn overlay_style_validation_reports_each_missing_guarantee() {
        let complete = overlay_ex_style(WS_EX_APPWINDOW.0 | WS_EX_NOREDIRECTIONBITMAP.0);
        // Each guarantee is independently required.
        for (bit, expected) in [
            (WS_EX_NOACTIVATE.0, "WS_EX_NOACTIVATE"),
            (WS_EX_TOOLWINDOW.0, "WS_EX_TOOLWINDOW"),
            (WS_EX_TOPMOST.0, "WS_EX_TOPMOST"),
            (WS_EX_TRANSPARENT.0, "WS_EX_TRANSPARENT"),
            (WS_EX_LAYERED.0, "WS_EX_LAYERED"),
            (
                WS_EX_NOREDIRECTIONBITMAP.0,
                "WS_EX_NOREDIRECTIONBITMAP (DirectComposition surface)",
            ),
        ] {
            let problems = overlay_ex_style_problems(complete & !bit);
            assert_eq!(problems, vec![expected], "clearing {expected}");
        }
        // APPWINDOW is reported even when every required bit is present.
        assert_eq!(
            overlay_ex_style_problems(complete | WS_EX_APPWINDOW.0),
            vec!["WS_EX_APPWINDOW must be cleared"]
        );
    }

    #[test]
    fn layered_windows_need_alpha_attributes_to_be_composed() {
        // WS_VISIBLE alone is not enough for a WS_EX_LAYERED window. The native
        // adapter must set and read back alpha=255 with LWA_ALPHA, otherwise
        // DWM never composes the overlay even though it reports visible.
        use windows::Win32::UI::WindowsAndMessaging::{
            LAYERED_WINDOW_ATTRIBUTES_FLAGS, LWA_COLORKEY,
        };

        assert!(layered_opacity_is_visible(OVERLAY_LAYERED_ALPHA, LWA_ALPHA));
        assert!(!layered_opacity_is_visible(0, LWA_ALPHA));
        assert!(!layered_opacity_is_visible(254, LWA_ALPHA));
        assert!(!layered_opacity_is_visible(
            OVERLAY_LAYERED_ALPHA,
            LAYERED_WINDOW_ATTRIBUTES_FLAGS(0)
        ));
        assert!(!layered_opacity_is_visible(
            OVERLAY_LAYERED_ALPHA,
            LWA_ALPHA | LWA_COLORKEY
        ));
    }

    #[test]
    fn interactive_overlay_clears_click_through_and_keeps_the_other_bits() {
        let gpui_popup = WS_EX_TOOLWINDOW.0 | WS_EX_TOPMOST.0 | WS_EX_NOREDIRECTIONBITMAP.0;
        let interactive = overlay_ex_style_for(gpui_popup, true);
        assert_eq!(
            interactive & WS_EX_TRANSPARENT.0,
            0,
            "interactive overlay mode must receive pointer input"
        );
        for required in [
            WS_EX_NOACTIVATE.0,
            WS_EX_TOOLWINDOW.0,
            WS_EX_TOPMOST.0,
            WS_EX_LAYERED.0,
            WS_EX_NOREDIRECTIONBITMAP.0,
        ] {
            assert_eq!(interactive & required, required, "missing {required:#x}");
        }
        assert!(
            overlay_ex_style_problems_for(interactive, true).is_empty(),
            "interactive style passes its own validation"
        );
        assert_eq!(
            overlay_ex_style_problems_for(overlay_ex_style(gpui_popup), true),
            vec!["WS_EX_TRANSPARENT must be cleared for an interactive overlay"]
        );
        assert_eq!(
            overlay_ex_style_problems_for(interactive, false),
            vec!["WS_EX_TRANSPARENT"],
            "interactive style is not accepted as click-through"
        );
    }

    #[test]
    fn interactive_result_and_microphone_keep_bottom_centred_placement() {
        let work = LogicalRect::new(0.0, 0.0, 1920.0, 1040.0);
        let result = place_bottom_centre_for(work, OVERLAY_WIDTH, OVERLAY_RESULT_HEIGHT);
        assert_eq!(result.width, 520.0);
        assert_eq!(result.height, 196.0);
        assert_eq!(result.x, 700.0);
        assert_eq!(
            result.y + result.height + f64::from(OVERLAY_BOTTOM_MARGIN),
            1040.0
        );

        let mic = place_bottom_centre_for(work, OVERLAY_MIC_WIDTH, OVERLAY_MIC_HEIGHT);
        assert_eq!(mic.width, 96.0);
        assert_eq!(mic.height, 96.0);
        assert_eq!(mic.x, 912.0);
        assert_eq!(
            mic.y + mic.height + f64::from(OVERLAY_BOTTOM_MARGIN),
            1040.0
        );
    }

    #[test]
    fn dragged_microphone_anchor_centres_the_footprint_and_clamps_inside_the_work_area() {
        let work = PixelRect::new(0, 0, 1920, 1040);
        let anchor = OverlayAnchor { x: 400.0, y: 500.0 };
        let mic =
            anchored_overlay_placement(work, 96, OVERLAY_MIC_WIDTH, OVERLAY_MIC_HEIGHT, anchor);
        assert_eq!(
            mic,
            OverlayPlacement {
                x: 352,
                y: 404,
                width: 96,
                height: 96
            }
        );

        // The expanded result grows around the same bottom-centre anchor, so
        // the card opens where the microphone was dropped.
        let result =
            anchored_overlay_placement(work, 96, OVERLAY_WIDTH, OVERLAY_RESULT_HEIGHT, anchor);
        assert_eq!(result.x, 140);
        assert_eq!(result.y, 304);
        assert_eq!(result.x + result.width / 2, 400);
        assert_eq!(result.y + result.height, 500);

        // At 150 % each logical coordinate maps to physical pixels.
        let scaled_work = PixelRect::new(0, 0, 2880, 1560);
        let scaled_anchor = OverlayAnchor { x: 960.0, y: 780.0 };
        let scaled = anchored_overlay_placement(
            scaled_work,
            144,
            OVERLAY_MIC_WIDTH,
            OVERLAY_MIC_HEIGHT,
            scaled_anchor,
        );
        assert_eq!(
            scaled,
            OverlayPlacement {
                x: 1368,
                y: 1026,
                width: 144,
                height: 144
            }
        );

        // Dropping beyond an edge keeps the complete footprint on screen.
        let top_left = anchored_overlay_placement(
            work,
            96,
            OVERLAY_MIC_WIDTH,
            OVERLAY_MIC_HEIGHT,
            OverlayAnchor {
                x: -500.0,
                y: -500.0,
            },
        );
        assert_eq!((top_left.x, top_left.y), (0, 0));
        let bottom_right = anchored_overlay_placement(
            work,
            96,
            OVERLAY_MIC_WIDTH,
            OVERLAY_MIC_HEIGHT,
            OverlayAnchor {
                x: 5000.0,
                y: 5000.0,
            },
        );
        assert_eq!((bottom_right.x, bottom_right.y), (1824, 944));
    }

    #[test]
    fn microphone_only_overlay_gets_a_round_region_inside_the_window_edges() {
        let normal = OverlayPlacement {
            x: 848,
            y: 1160,
            width: 96,
            height: 96,
        };
        assert_eq!(microphone_region_bounds(normal, 96), (6, 6, 90, 90));
        // At 150% the same logical circle/hit area scales to physical pixels.
        let scaled = OverlayPlacement {
            x: 0,
            y: 0,
            width: 144,
            height: 144,
        };
        assert_eq!(microphone_region_bounds(scaled, 144), (9, 9, 135, 135));

        // The region excludes the native top row where GPUI's transparent
        // client otherwise leaves the stray line, but contains every pixel of
        // the rendered 64-logical-px circle (96 DPI bounds x16..80, y8..72).
        let (left, top, right, bottom) = microphone_region_bounds(normal, 96);
        assert!(top > 0, "the stray top row is clipped out");
        assert!(left <= 16 && top <= 8 && right >= 80 && bottom >= 72);
        assert_eq!(right - left, bottom - top, "the clip itself is a circle");
    }

    #[test]
    fn dragged_anchor_selects_the_monitor_under_the_drop_point() {
        let primary = monitor(0, 0, 1920, 1040, 96, true);
        let left = monitor(-1920, 0, 0, 1040, 96, false);
        let monitors = [primary, left];
        assert_eq!(
            select_monitor_for_anchor(&monitors, OverlayAnchor { x: 400.0, y: 500.0 }),
            Some(0)
        );
        assert_eq!(
            select_monitor_for_anchor(
                &monitors,
                OverlayAnchor {
                    x: -900.0,
                    y: 500.0
                }
            ),
            Some(1)
        );
        assert_eq!(
            select_monitor_for_anchor(
                &monitors,
                OverlayAnchor {
                    x: -3000.0,
                    y: 500.0
                }
            ),
            Some(1),
            "a point beyond the desktop picks the nearest monitor"
        );
    }
}
