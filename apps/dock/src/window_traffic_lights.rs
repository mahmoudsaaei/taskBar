//! System-wide macOS "traffic light" overlays positioned over the native
//! top-right caption buttons of open application windows (File Explorer,
//! browsers, editors, terminals, etc.).
//!
//! Each eligible window gets a tiny, non-activating, non-topmost layered popup
//! pinned immediately above that window in Z-order (`GetWindow(GW_HWNDPREV)`).
//! No DLL injection, no global mouse hooks, no timers, and zero GPU swapchain
//! overhead: bitmaps are rendered directly as premultiplied 32-bit BGRA DIBs
//! via `UpdateLayeredWindow`.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
};

use muelle_core::preview::WindowControl;
use muelle_shell::{
    sample,
    tracker::{self, TrackedWindow},
};
use windows::{
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM},
        Graphics::{
            Dwm::{
                DWMWA_CAPTION_COLOR, DWMWA_CLOAKED, DWMWA_USE_IMMERSIVE_DARK_MODE,
                DwmGetWindowAttribute,
            },
            Gdi::{
                AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
                CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject,
                GetDC, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow, GetMonitorInfoW,
                ReleaseDC, SelectObject,
            },
        },
        System::{
            LibraryLoader::GetModuleHandleW,
            Threading::GetCurrentProcessId,
        },
        UI::{
            HiDpi::GetDpiForWindow,
            Input::KeyboardAndMouse::{
                GetCapture, ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
            },
            WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, GW_HWNDPREV, GWL_EXSTYLE,
                GWL_STYLE, GetClassNameW, GetClientRect, GetWindow, GetWindowLongW,
                GetWindowThreadProcessId, HWND_TOP, HWND_TOPMOST, IDC_ARROW, IsIconic, IsWindow,
                IsWindowVisible, IsZoomed, LoadCursorW, MA_NOACTIVATE, RegisterClassW,
                SMTO_ABORTIFHUNG, SMTO_BLOCK, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE,
                SWP_NOSIZE, SWP_SHOWWINDOW, SendMessageTimeoutW, SetWindowPos,
                TITLEBARINFOEX, ULW_ALPHA, UpdateLayeredWindow, WINDOW_EX_STYLE,
                WM_CAPTURECHANGED, WM_GETTITLEBARINFOEX, WM_LBUTTONDOWN, WM_LBUTTONUP,
                WM_MOUSEACTIVATE, WM_MOUSEMOVE, WNDCLASSW, WS_CAPTION,
                WS_CHILD, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
                WS_POPUP, WS_SYSMENU,
            },
        },
    },
    core::{PCWSTR, w},
};

const OVERLAY_CLASS: PCWSTR = w!("MuelleWindowTrafficLights");
/// Not exported by this `windows` metadata version.
const WM_MOUSELEAVE: u32 = 0x02A3;
const OVERLAY_EX_STYLE: WINDOW_EX_STYLE =
    WINDOW_EX_STYLE(WS_EX_LAYERED.0 | WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0);

/// Default native Windows caption button group width (3 x 46 logical px).
const DEFAULT_BUTTONS_WIDTH: f32 = 138.0;
/// Default native caption bar height for standard Win32 / UWP frames.
const DEFAULT_CAPTION_HEIGHT: f32 = 32.0;
/// Tall tab/caption strip height used by Win11 File Explorer and browsers.
const TALL_CAPTION_HEIGHT: f32 = 40.0;
/// Right margin inside the overlay so the red button sits cleanly inside the window edge.
const RIGHT_INSET: f32 = 14.0;
/// Windows 11 rounded top-right corner radius for non-maximized windows.
const WIN11_CORNER_RADIUS: f32 = 8.0;
/// Minimum target window dimensions (logical px) to receive traffic lights.
const MIN_TARGET_WIDTH: f32 = 240.0;
const MIN_TARGET_HEIGHT: f32 = 100.0;

/// Left-to-right display order matching Windows muscle memory and the design:
/// Green (Maximize/Restore), Yellow (Minimize), Red (Close).
const BUTTON_ORDER: [WindowControl; 3] = [
    WindowControl::Maximize,
    WindowControl::Minimize,
    WindowControl::Close,
];

/// DWM sentinel values for `DWMWA_CAPTION_COLOR`.
const DWMWA_COLOR_DEFAULT: u32 = 0xFFFF_FFFF;
const DWMWA_COLOR_NONE: u32 = 0xFFFF_FFFE;

/// `TITLEBARINFOEX.rgrect` indices for caption buttons.
const CCHILDREN_MINIMIZE: usize = 2;
const CCHILDREN_MAXIMIZE: usize = 3;
const CCHILDREN_CLOSE: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Style {
    enabled: bool,
    diameter: u8,
    spacing: u8,
}

impl Default for Style {
    fn default() -> Self {
        Self {
            enabled: false,
            diameter: 12,
            spacing: 8,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct OverlayGeometry {
    rect: RECT,
    scale: f32,
    maximized: bool,
}

impl OverlayGeometry {
    fn width(&self) -> i32 {
        (self.rect.right - self.rect.left).max(0)
    }

    fn height(&self) -> i32 {
        (self.rect.bottom - self.rect.top).max(0)
    }
}

#[derive(Clone, Copy, Debug)]
struct OverlayState {
    overlay: HWND,
    target: isize,
    rect: RECT,
    scale: f32,
    maximized: bool,
    visible: bool,
    active: bool,
    bg_color: [u8; 3],
    bg_sampled: bool,
    hovered: bool,
    pressed: Option<WindowControl>,
    tracking_leave: bool,
}

#[derive(Default)]
struct Manager {
    class_registered: bool,
    style: Style,
    overlays: HashMap<isize, OverlayState>,
    /// Reverse lookup: overlay HWND value -> target window HWND value.
    by_overlay: HashMap<isize, isize>,
    foreground: isize,
}

thread_local! {
    static MANAGER: RefCell<Manager> = RefCell::new(Manager::default());
}

/// Updates the enabled state and button geometry from config.
/// When disabled, destroys all live overlay windows immediately.
pub fn set_style(enabled: bool, diameter: u8, spacing: u8) {
    let next = Style {
        enabled,
        diameter: diameter.clamp(10, 20),
        spacing: spacing.clamp(4, 16),
    };
    let (changed, to_destroy, redraw_list) = MANAGER.with_borrow_mut(|mgr| {
        if mgr.style == next {
            return (false, Vec::new(), Vec::new());
        }
        mgr.style = next;
        if !next.enabled {
            let hwnds: Vec<HWND> = mgr.overlays.drain().map(|(_, s)| s.overlay).collect();
            mgr.by_overlay.clear();
            (true, hwnds, Vec::new())
        } else {
            let list: Vec<isize> = mgr.overlays.keys().copied().collect();
            (true, Vec::new(), list)
        }
    });
    if !changed {
        return;
    }
    for hwnd in to_destroy {
        destroy_hwnd(hwnd);
    }
    for target in redraw_list {
        render_for_target(target, next);
    }
}

/// Synchronizes overlays with the currently tracked user windows.
pub fn sync(windows: &[TrackedWindow]) {
    let (enabled, style, foreground) =
        MANAGER.with_borrow(|mgr| (mgr.style.enabled, mgr.style, mgr.foreground));
    if !enabled {
        stop();
        return;
    }

    let front = if foreground != 0 {
        foreground
    } else {
        tracker::foreground_window()
    };
    MANAGER.with_borrow_mut(|mgr| mgr.foreground = front);

    let tracked_set: HashSet<isize> = windows.iter().map(|w| w.hwnd).collect();
    let stale: Vec<HWND> = MANAGER.with_borrow_mut(|mgr| {
        let dead: Vec<isize> = mgr
            .overlays
            .keys()
            .copied()
            .filter(|hwnd| !tracked_set.contains(hwnd) || !is_live_window(*hwnd))
            .collect();
        let mut destroyed = Vec::with_capacity(dead.len());
        for target in dead {
            if let Some(state) = mgr.overlays.remove(&target) {
                mgr.by_overlay.remove(&(state.overlay.0 as isize));
                destroyed.push(state.overlay);
            }
        }
        destroyed
    });
    for hwnd in stale {
        destroy_hwnd(hwnd);
    }

    for window in windows {
        sync_target(window.hwnd, window.minimized, window.hwnd == front, style);
    }
}

/// Called when the foreground window changes so active/inactive tint and
/// Z-ordering update immediately.
pub fn on_foreground_changed(foreground: isize) {
    let (enabled, style, targets) = MANAGER.with_borrow_mut(|mgr| {
        mgr.foreground = foreground;
        if !mgr.style.enabled {
            return (false, mgr.style, Vec::new());
        }
        let targets: Vec<isize> = mgr.overlays.keys().copied().collect();
        (true, mgr.style, targets)
    });
    if !enabled {
        return;
    }
    for target in targets {
        update_target_state(target, target == foreground, style);
    }
}

/// Fast path for `EVENT_OBJECT_LOCATIONCHANGE` and `EVENT_SYSTEM_MOVESIZEEND`.
pub fn on_location_change(hwnd: isize) {
    let (tracked, style, foreground) = MANAGER.with_borrow(|mgr| {
        (
            mgr.style.enabled && mgr.overlays.contains_key(&hwnd),
            mgr.style,
            mgr.foreground,
        )
    });
    if !tracked {
        return;
    }
    sync_target(hwnd, false, hwnd == foreground, style);
}

/// Immediately hides the overlay for a window that is about to minimize.
pub fn on_minimize_start(hwnd: isize) {
    let overlay = MANAGER.with_borrow_mut(|mgr| {
        let state = mgr.overlays.get_mut(&hwnd)?;
        if !state.visible {
            return None;
        }
        state.visible = false;
        state.hovered = false;
        state.pressed = None;
        state.tracking_leave = false;
        Some(state.overlay)
    });
    if let Some(overlay) = overlay {
        hide_hwnd(overlay);
    }
}

/// Immediately destroys the overlay for a closed window.
pub fn on_window_destroyed(hwnd: isize) {
    let overlay = MANAGER.with_borrow_mut(|mgr| {
        let state = mgr.overlays.remove(&hwnd)?;
        mgr.by_overlay.remove(&(state.overlay.0 as isize));
        Some(state.overlay)
    });
    if let Some(overlay) = overlay {
        destroy_hwnd(overlay);
    }
}

/// Invalidates cached titlebar colors and refreshes all visible overlays
/// after a theme, accent color, display, or DPI change.
pub fn on_theme_changed() {
    let (enabled, style, targets) = MANAGER.with_borrow_mut(|mgr| {
        if !mgr.style.enabled {
            return (false, mgr.style, Vec::new());
        }
        for state in mgr.overlays.values_mut() {
            state.bg_sampled = false;
        }
        let targets: Vec<isize> = mgr.overlays.keys().copied().collect();
        (true, mgr.style, targets)
    });
    if !enabled {
        return;
    }
    let foreground = MANAGER.with_borrow(|mgr| mgr.foreground);
    for target in targets {
        sync_target(target, false, target == foreground, style);
    }
}

/// Destroys every overlay window cleanly (called on dock exit or disable).
pub fn stop() {
    let hwnds: Vec<HWND> = MANAGER.with_borrow_mut(|mgr| {
        mgr.by_overlay.clear();
        mgr.overlays.drain().map(|(_, s)| s.overlay).collect()
    });
    for hwnd in hwnds {
        destroy_hwnd(hwnd);
    }
}

fn sync_target(target: isize, minimized: bool, active: bool, style: Style) {
    let geometry = if minimized || !is_eligible_target(target) {
        None
    } else {
        compute_geometry(target)
    };

    let Some(geom) = geometry else {
        let overlay = MANAGER.with_borrow_mut(|mgr| {
            let state = mgr.overlays.get_mut(&target)?;
            if !state.visible {
                return None;
            }
            state.visible = false;
            state.hovered = false;
            state.pressed = None;
            state.tracking_leave = false;
            Some(state.overlay)
        });
        if let Some(overlay) = overlay {
            hide_hwnd(overlay);
        }
        return;
    };

    let existing = MANAGER.with_borrow(|mgr| mgr.overlays.get(&target).copied());
    let mut state = match existing {
        Some(s) => s,
        None => {
            let Some(overlay) = create_overlay_window() else {
                return;
            };
            let initial_bg = sample_or_fallback_bg(target, geom.rect);
            let created = OverlayState {
                overlay,
                target,
                rect: geom.rect,
                scale: geom.scale,
                maximized: geom.maximized,
                visible: false,
                active,
                bg_color: initial_bg,
                bg_sampled: true,
                hovered: false,
                pressed: None,
                tracking_leave: false,
            };
            MANAGER.with_borrow_mut(|mgr| {
                mgr.by_overlay.insert(overlay.0 as isize, target);
                mgr.overlays.insert(target, created);
            });
            created
        }
    };

    let prev_size = (
        state.rect.right - state.rect.left,
        state.rect.bottom - state.rect.top,
    );
    let new_size = (geom.width(), geom.height());
    let size_changed = prev_size != new_size
        || (state.scale - geom.scale).abs() > 0.01
        || state.maximized != geom.maximized;
    let pos_changed = state.rect.left != geom.rect.left || state.rect.top != geom.rect.top;
    let active_changed = state.active != active;
    let need_sample = !state.bg_sampled;

    if need_sample {
        // When hidden, we can sample directly across the native button area.
        if !state.visible {
            state.bg_color = sample_or_fallback_bg(target, geom.rect);
            state.bg_sampled = true;
        } else if let Some(dwm_bg) = dwm_caption_color(target) {
            state.bg_color = dwm_bg;
            state.bg_sampled = true;
        } else {
            state.bg_color = fallback_caption_bg(target);
            state.bg_sampled = true;
        }
    }

    let need_render = !state.visible || size_changed || active_changed || need_sample;

    state.rect = geom.rect;
    state.scale = geom.scale;
    state.maximized = geom.maximized;
    state.active = active;

    MANAGER.with_borrow_mut(|mgr| {
        if let Some(slot) = mgr.overlays.get_mut(&target) {
            slot.rect = state.rect;
            slot.scale = state.scale;
            slot.maximized = state.maximized;
            slot.active = state.active;
            slot.bg_color = state.bg_color;
            slot.bg_sampled = state.bg_sampled;
        }
    });

    if need_render {
        render_overlay(&state, style);
    }

    let above = insert_after_for_target(HWND(target as *mut _), state.overlay);
    let was_visible = state.visible;
    let flags = if !was_visible {
        SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOMOVE | SWP_NOSIZE
    } else if size_changed {
        SWP_NOACTIVATE
    } else if pos_changed {
        SWP_NOACTIVATE | SWP_NOSIZE
    } else {
        SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE
    };

    // SAFETY: `state.overlay` is owned by this UI thread.
    unsafe {
        let _ = SetWindowPos(
            state.overlay,
            Some(above),
            state.rect.left,
            state.rect.top,
            if size_changed {
                new_size.0
            } else {
                0
            },
            if size_changed {
                new_size.1
            } else {
                0
            },
            flags,
        );
    }

    if !was_visible {
        MANAGER.with_borrow_mut(|mgr| {
            if let Some(slot) = mgr.overlays.get_mut(&target) {
                slot.visible = true;
            }
        });
    }
}

fn update_target_state(target: isize, active: bool, style: Style) {
    let Some(mut state) = MANAGER.with_borrow(|mgr| mgr.overlays.get(&target).copied()) else {
        return;
    };
    if !state.visible {
        sync_target(target, false, active, style);
        return;
    }
    let active_changed = state.active != active;
    if active_changed {
        state.active = active;
        if let Some(dwm_bg) = dwm_caption_color(target) {
            state.bg_color = dwm_bg;
        }
        MANAGER.with_borrow_mut(|mgr| {
            if let Some(slot) = mgr.overlays.get_mut(&target) {
                slot.active = active;
                slot.bg_color = state.bg_color;
            }
        });
        render_overlay(&state, style);
    }
    let above = insert_after_for_target(HWND(target as *mut _), state.overlay);
    // SAFETY: `state.overlay` is owned by this UI thread.
    unsafe {
        let _ = SetWindowPos(
            state.overlay,
            Some(above),
            0,
            0,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
        );
    }
}

fn render_for_target(target: isize, style: Style) {
    let state = MANAGER.with_borrow(|mgr| mgr.overlays.get(&target).copied());
    if let Some(state) = state
        && state.visible
    {
        render_overlay(&state, style);
    }
}

fn is_live_window(hwnd: isize) -> bool {
    // SAFETY: Read-only window validity check.
    unsafe { IsWindow(Some(HWND(hwnd as *mut _))).as_bool() }
}

fn is_eligible_target(target: isize) -> bool {
    let hwnd = HWND(target as *mut _);
    // SAFETY: Read-only Win32 attribute queries on `hwnd`.
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool()
            || !IsWindowVisible(hwnd).as_bool()
            || IsIconic(hwnd).as_bool()
        {
            return false;
        }
        let mut cloaked = 0u32;
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&raw mut cloaked).cast(),
            size_of::<u32>() as u32,
        )
        .is_ok()
            && cloaked != 0
        {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || pid == GetCurrentProcessId() {
            return false;
        }
        // Skip Muelle Settings, which already draws its own macOS traffic lights.
        if tracker::process_image(pid).is_some_and(|image| is_muelle_settings(&image)) {
            return false;
        }
        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if style & WS_CHILD.0 != 0 {
            return false;
        }
        if ex_style & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) != 0 {
            return false;
        }
        if style & (WS_CAPTION.0 | WS_SYSMENU.0) == 0 {
            return false;
        }
        if is_fullscreen_window(hwnd) {
            return false;
        }
        true
    }
}

fn is_muelle_settings(image_path: &str) -> bool {
    let name = image_path.rsplit('\\').next().unwrap_or(image_path);
    name.eq_ignore_ascii_case("muelle-settings.exe")
        || name.eq_ignore_ascii_case("muelle settings.exe")
}

fn is_fullscreen_window(hwnd: HWND) -> bool {
    let Some(visible) = tracker::visible_rect(hwnd.0 as isize) else {
        return true;
    };
    // SAFETY: Read-only monitor info query.
    unsafe {
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return false;
        }
        let screen = info.rcMonitor;
        visible.left <= screen.left
            && visible.top <= screen.top
            && visible.right >= screen.right
            && visible.bottom >= screen.bottom
    }
}

fn window_scale(hwnd: HWND) -> f32 {
    // SAFETY: Read-only DPI query.
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 }
}

fn window_class(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    // SAFETY: Buffer is writable and bounded by its length.
    let len = unsafe { GetClassNameW(hwnd, &mut buf) } as usize;
    String::from_utf16_lossy(&buf[..len])
}

fn compute_geometry(target: isize) -> Option<OverlayGeometry> {
    let hwnd = HWND(target as *mut _);
    let visible = tracker::visible_rect(target)?;
    let scale = window_scale(hwnd).max(0.5);
    let frame_w = visible.right - visible.left;
    let frame_h = visible.bottom - visible.top;
    if (frame_w as f32) < MIN_TARGET_WIDTH * scale || (frame_h as f32) < MIN_TARGET_HEIGHT * scale {
        return None;
    }

    // SAFETY: Read-only maximize query.
    let maximized = unsafe { IsZoomed(hwnd).as_bool() };
    let class = window_class(hwnd);
    let rect = titlebar_buttons_rect(hwnd, &class, visible, scale)
        .unwrap_or_else(|| fallback_buttons_rect(hwnd, &class, visible, scale, maximized));

    if rect.right <= rect.left || rect.bottom <= rect.top {
        return None;
    }
    Some(OverlayGeometry {
        rect,
        scale,
        maximized,
    })
}

fn titlebar_buttons_rect(hwnd: HWND, class: &str, visible: RECT, scale: f32) -> Option<RECT> {
    // Win11 File Explorer, Chromium/Electron apps, and Windows Terminal draw
    // custom caption buttons where `WM_GETTITLEBARINFOEX` either lies or is
    // shorter than the rendered hover strip. Use our calibrated geometry for them.
    if is_custom_chrome_class(class) {
        return None;
    }
    let mut info = TITLEBARINFOEX {
        cbSize: size_of::<TITLEBARINFOEX>() as u32,
        ..Default::default()
    };
    let mut result = 0usize;
    // SAFETY: Short-timeout query with `SMTO_ABORTIFHUNG` so a hung window
    // never stalls the dock UI thread.
    let ok = unsafe {
        SendMessageTimeoutW(
            hwnd,
            WM_GETTITLEBARINFOEX,
            WPARAM(0),
            LPARAM((&raw mut info) as isize),
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            15,
            Some(&mut result),
        )
    };
    if ok.0 == 0 {
        return None;
    }
    let min_r = info.rgrect[CCHILDREN_MINIMIZE];
    let max_r = info.rgrect[CCHILDREN_MAXIMIZE];
    let close_r = info.rgrect[CCHILDREN_CLOSE];

    let mut union: Option<RECT> = None;
    for r in [min_r, max_r, close_r] {
        if r.right > r.left && r.bottom > r.top {
            union = Some(match union {
                None => r,
                Some(acc) => RECT {
                    left: acc.left.min(r.left),
                    top: acc.top.min(r.top),
                    right: acc.right.max(r.right),
                    bottom: acc.bottom.max(r.bottom),
                },
            });
        }
    }
    let u = union?;
    let w = (u.right - u.left) as f32;
    let h = (u.bottom - u.top) as f32;
    if w < 60.0 * scale || w > 220.0 * scale || h < 18.0 * scale || h > 56.0 * scale {
        return None;
    }
    // Verify the buttons actually sit in the top-right band of the visible frame.
    if u.top < visible.top - 4
        || u.top > visible.top + (24.0 * scale) as i32
        || u.right < visible.right - (30.0 * scale) as i32
        || u.right > visible.right + 4
    {
        return None;
    }
    // Clamp strictly inside the visible frame and ensure minimum width for 3 lights.
    let pad = 1;
    let rect = RECT {
        left: (u.left - pad).max(visible.left),
        top: (u.top - pad).max(visible.top),
        right: (u.right + pad).min(visible.right),
        bottom: (u.bottom + pad).min(visible.bottom),
    };
    Some(rect)
}

fn is_custom_chrome_class(class: &str) -> bool {
    matches!(
        class,
        "CabinetWClass"
            | "Chrome_WidgetWin_1"
            | "MozillaWindowClass"
            | "CASCADIA_HOSTING_WINDOW_CLASS"
            | "ApplicationFrameWindow"
    )
}

fn fallback_buttons_rect(
    hwnd: HWND,
    class: &str,
    visible: RECT,
    scale: f32,
    maximized: bool,
) -> RECT {
    let height_logical = match class {
        "CabinetWClass" => TALL_CAPTION_HEIGHT,
        "Chrome_WidgetWin_1" | "MozillaWindowClass" => 36.0,
        "CASCADIA_HOSTING_WINDOW_CLASS" => 36.0,
        "ApplicationFrameWindow" => DEFAULT_CAPTION_HEIGHT,
        _ => {
            // Classic Win32 fallback: check client-area top offset when valid.
            let mut pt = POINT { x: 0, y: 0 };
            let mut client = RECT::default();
            // SAFETY: Read-only geometry queries.
            let client_ok = unsafe {
                GetClientRect(hwnd, &mut client).is_ok()
                    && windows::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut pt).as_bool()
            };
            if client_ok {
                let offset = (pt.y - visible.top) as f32 / scale;
                if (24.0..=48.0).contains(&offset) {
                    offset
                } else {
                    DEFAULT_CAPTION_HEIGHT
                }
            } else {
                DEFAULT_CAPTION_HEIGHT
            }
        }
    };
    let width = (DEFAULT_BUTTONS_WIDTH * scale).round() as i32;
    let height = (height_logical * scale).round() as i32;
    let top_pad = if maximized { 0 } else { 1 };
    let right_pad = if maximized { 0 } else { 1 };
    let right = visible.right - right_pad;
    let top = visible.top + top_pad;
    RECT {
        left: (right - width).max(visible.left),
        top,
        right,
        bottom: (top + height).min(visible.bottom),
    }
}

/// Returns the HWND that `SetWindowPos` should insert `overlay` *after* so it
/// sits directly above `target` and strictly below anything covering `target`.
fn insert_after_for_target(target: HWND, overlay: HWND) -> HWND {
    // SAFETY: Read-only Z-order traversal.
    unsafe {
        let mut cursor = GetWindow(target, GW_HWNDPREV);
        for _ in 0..8 {
            let Ok(prev) = cursor else {
                break;
            };
            if prev.0.is_null() {
                break;
            }
            if prev != overlay {
                return prev;
            }
            cursor = GetWindow(prev, GW_HWNDPREV);
        }
        let ex_style = GetWindowLongW(target, GWL_EXSTYLE) as u32;
        if ex_style & WS_EX_TOPMOST.0 != 0 {
            HWND_TOPMOST
        } else {
            HWND_TOP
        }
    }
}

fn sample_or_fallback_bg(target: isize, rect: RECT) -> [u8; 3] {
    if let Some(dwm) = dwm_caption_color(target) {
        return dwm;
    }
    let width = (rect.right - rect.left - 8).max(16);
    let height = rect.bottom - rect.top;
    // Sample near the vertical center (or slightly above where glyphs sit) across
    // the full button group; `sample::row_color` picks the dominant background
    // color so the white/gray native glyphs are ignored.
    let y = rect.top + (height / 2).max(2);
    if let Some(color) = sample::row_color(rect.left + 4, y, width) {
        return color;
    }
    let y_top = rect.top + 3.min(height.saturating_sub(1));
    if let Some(color) = sample::row_color(rect.left + 4, y_top, width) {
        return color;
    }
    fallback_caption_bg(target)
}

fn dwm_caption_color(target: isize) -> Option<[u8; 3]> {
    let mut color = 0u32;
    // SAFETY: Valid output buffer for `DWMWA_CAPTION_COLOR` (COLORREF/u32).
    let ok = unsafe {
        DwmGetWindowAttribute(
            HWND(target as *mut _),
            DWMWA_CAPTION_COLOR,
            (&raw mut color).cast(),
            size_of::<u32>() as u32,
        )
    };
    if ok.is_err() || color == DWMWA_COLOR_DEFAULT || color == DWMWA_COLOR_NONE {
        return None;
    }
    let r = (color & 0xFF) as u8;
    let g = ((color >> 8) & 0xFF) as u8;
    let b = ((color >> 16) & 0xFF) as u8;
    Some([r, g, b])
}

fn fallback_caption_bg(target: isize) -> [u8; 3] {
    let mut dark = 0u32;
    // SAFETY: Valid output buffer for `DWMWA_USE_IMMERSIVE_DARK_MODE`.
    let ok = unsafe {
        DwmGetWindowAttribute(
            HWND(target as *mut _),
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&raw mut dark).cast(),
            size_of::<u32>() as u32,
        )
    };
    let is_dark = if ok.is_ok() {
        dark != 0
    } else {
        !muelle_shell::system::uses_light_theme()
    };
    if is_dark { [32, 32, 32] } else { [243, 243, 243] }
}

fn create_overlay_window() -> Option<HWND> {
    let registered = MANAGER.with_borrow(|mgr| mgr.class_registered);
    // SAFETY: Registers a lightweight popup class once and creates an owned
    // layered popup window on the UI thread.
    unsafe {
        let instance = GetModuleHandleW(None).ok()?;
        if !registered {
            let cursor = LoadCursorW(None, IDC_ARROW).ok()?;
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(overlay_wndproc),
                hInstance: instance.into(),
                hCursor: cursor,
                lpszClassName: OVERLAY_CLASS,
                ..Default::default()
            });
            MANAGER.with_borrow_mut(|mgr| mgr.class_registered = true);
        }
        CreateWindowExW(
            OVERLAY_EX_STYLE,
            OVERLAY_CLASS,
            w!("Muelle"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance.into()),
            None,
        )
        .ok()
    }
}

fn hide_hwnd(hwnd: HWND) {
    // SAFETY: `hwnd` is an overlay owned by this UI thread.
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_HIDEWINDOW,
        );
    }
}

fn destroy_hwnd(hwnd: HWND) {
    // SAFETY: `hwnd` is an overlay owned by this UI thread.
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
}

/// Computes the centers (x, y) and radius of the three buttons inside an
/// overlay bitmap of dimensions `(width, height)`.
fn button_layout(width: f32, height: f32, scale: f32, style: Style) -> ([(f32, f32); 3], f32) {
    let diameter = (style.diameter as f32 * scale).clamp(8.0, height - 4.0);
    let radius = diameter / 2.0;
    let gap = (style.spacing as f32 * scale).max(2.0);
    let step = diameter + gap;
    let right_margin = (RIGHT_INSET * scale).min((width - diameter * 3.0 - gap * 2.0).max(4.0));
    let red_cx = width - right_margin - radius;
    let cy = height / 2.0;
    let centers = [
        (red_cx - 2.0 * step, cy), // Green (Maximize/Restore)
        (red_cx - step, cy),       // Yellow (Minimize)
        (red_cx, cy),              // Red (Close)
    ];
    (centers, radius)
}

fn hit_test_button(
    width: f32,
    height: f32,
    scale: f32,
    style: Style,
    px: f32,
    py: f32,
) -> Option<WindowControl> {
    let (centers, radius) = button_layout(width, height, scale, style);
    let hit_r = (radius + 4.0 * scale).max(10.0 * scale);
    let hit_r2 = hit_r * hit_r;
    BUTTON_ORDER
        .into_iter()
        .zip(centers)
        .find(|(_, (cx, cy))| {
            let dx = px - cx;
            let dy = py - cy;
            dx * dx + dy * dy <= hit_r2
        })
        .map(|(control, _)| control)
}

fn render_overlay(state: &OverlayState, style: Style) {
    let width = (state.rect.right - state.rect.left).max(1);
    let height = (state.rect.bottom - state.rect.top).max(1);
    let w_f = width as f32;
    let h_f = height as f32;
    let (centers, radius) = button_layout(w_f, h_f, state.scale, style);
    let corner_r = if state.maximized {
        0.0
    } else {
        (WIN11_CORNER_RADIUS * state.scale).min(h_f / 2.0)
    };
    let show_glyphs = state.hovered || state.pressed.is_some();

    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height, // top-down DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    // SAFETY: Creates a temporary top-down 32-bit DIB section, fills it with
    // premultiplied BGRA pixels, uploads via `UpdateLayeredWindow`, and frees
    // every GDI handle before returning.
    unsafe {
        let screen = GetDC(None);
        if screen.is_invalid() {
            return;
        }
        let memory = CreateCompatibleDC(Some(screen));
        let mut bits = std::ptr::null_mut();
        if let Ok(bitmap) =
            CreateDIBSection(Some(screen), &info, DIB_RGB_COLORS, &mut bits, None, 0)
            && !bits.is_null()
        {
            let previous = SelectObject(memory, bitmap.into());
            let pixels = std::slice::from_raw_parts_mut(bits.cast::<u32>(), (width * height) as usize);
            paint_pixels(
                pixels,
                width as usize,
                height as usize,
                state.bg_color,
                corner_r,
                centers,
                radius,
                state.active,
                show_glyphs,
                state.pressed,
            );
            let dst = POINT {
                x: state.rect.left,
                y: state.rect.top,
            };
            let size = SIZE {
                cx: width,
                cy: height,
            };
            let src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = UpdateLayeredWindow(
                state.overlay,
                Some(screen),
                Some(&dst),
                Some(&size),
                Some(memory),
                Some(&src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            SelectObject(memory, previous);
            let _ = DeleteObject(bitmap.into());
        }
        let _ = DeleteDC(memory);
        ReleaseDC(None, screen);
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_pixels(
    pixels: &mut [u32],
    width: usize,
    height: usize,
    bg: [u8; 3],
    corner_r: f32,
    centers: [(f32, f32); 3],
    radius: f32,
    active: bool,
    show_glyphs: bool,
    pressed: Option<WindowControl>,
) {
    let w_f = width as f32;
    let [bg_r, bg_g, bg_b] = bg;

    for y in 0..height {
        let py = y as f32 + 0.5;
        let row_offset = y * width;
        for x in 0..width {
            let px = x as f32 + 0.5;

            // Clip top-right rounded corner smoothly on non-maximized Windows 11 windows.
            let mut bg_alpha = 1.0_f32;
            if corner_r > 0.0 && px > w_f - corner_r && py < corner_r {
                let dx = px - (w_f - corner_r);
                let dy = corner_r - py;
                let dist = (dx * dx + dy * dy).sqrt();
                bg_alpha = (corner_r + 0.5 - dist).clamp(0.0, 1.0);
                if bg_alpha <= 0.0 {
                    pixels[row_offset + x] = 0;
                    continue;
                }
            }

            let mut r = f32::from(bg_r);
            let mut g = f32::from(bg_g);
            let mut b = f32::from(bg_b);

            for (control, (cx, cy)) in BUTTON_ORDER.into_iter().zip(centers) {
                let dx = px - cx;
                let dy = py - cy;
                let dist = (dx * dx + dy * dy).sqrt();
                if dist > radius + 1.0 {
                    continue;
                }
                let disc_alpha = (radius + 0.5 - dist).clamp(0.0, 1.0);
                if disc_alpha <= 0.0 {
                    continue;
                }

                // Vertical gloss gradient matching `gfx.rs::traffic_light_brush`.
                let t = ((py - (cy - radius)) / (2.0 * radius)).clamp(0.0, 1.0);
                let (top, bottom, ink) = control_palette(control, active, pressed == Some(control));
                let mut cr = lerp(top[0], bottom[0], t);
                let mut cg = lerp(top[1], bottom[1], t);
                let mut cb = lerp(top[2], bottom[2], t);

                // Subtle darker rim along the outer 1px edge of each circle.
                let rim = ((dist - (radius - 0.9)).clamp(0.0, 1.0)) * 0.22;
                cr *= 1.0 - rim;
                cg *= 1.0 - rim;
                cb *= 1.0 - rim;

                // Crisp macOS hover symbol inside each circle.
                if show_glyphs {
                    let glyph_a = glyph_coverage(control, dx, dy, radius);
                    if glyph_a > 0.0 {
                        cr = lerp(cr, ink[0], glyph_a);
                        cg = lerp(cg, ink[1], glyph_a);
                        cb = lerp(cb, ink[2], glyph_a);
                    }
                }

                r = lerp(r, cr, disc_alpha);
                g = lerp(g, cg, disc_alpha);
                b = lerp(b, cb, disc_alpha);
            }

            let out_a = (bg_alpha * 255.0).round().clamp(0.0, 255.0) as u32;
            let out_r = (r * bg_alpha).round().clamp(0.0, 255.0) as u32;
            let out_g = (g * bg_alpha).round().clamp(0.0, 255.0) as u32;
            let out_b = (b * bg_alpha).round().clamp(0.0, 255.0) as u32;
            pixels[row_offset + x] = (out_a << 24) | (out_r << 16) | (out_g << 8) | out_b;
        }
    }
}

fn control_palette(
    control: WindowControl,
    active: bool,
    pressed: bool,
) -> ([f32; 3], [f32; 3], [f32; 3]) {
    let (mut top, mut bottom, ink) = match control {
        WindowControl::Close => (
            [255.0, 115.0, 107.0],
            [237.0, 79.0, 71.0],
            [77.0, 5.0, 5.0],
        ),
        WindowControl::Minimize => (
            [255.0, 204.0, 71.0],
            [237.0, 173.0, 31.0],
            [89.0, 56.0, 0.0],
        ),
        WindowControl::Maximize => (
            [77.0, 214.0, 89.0],
            [33.0, 179.0, 56.0],
            [0.0, 66.0, 10.0],
        ),
    };
    if !active {
        // Keep the colors recognizable on background windows, only slightly softened.
        let dim = 0.80;
        let gray_t = 0.22;
        for c in [&mut top, &mut bottom] {
            let luma = 0.299 * c[0] + 0.587 * c[1] + 0.114 * c[2];
            for ch in c.iter_mut() {
                *ch = lerp(*ch, luma, gray_t) * dim;
            }
        }
    }
    if pressed {
        for c in [&mut top, &mut bottom] {
            for ch in c.iter_mut() {
                *ch *= 0.82;
            }
        }
    }
    (top, bottom, ink)
}

fn glyph_coverage(control: WindowControl, dx: f32, dy: f32, radius: f32) -> f32 {
    let arm = radius * 0.44;
    let half_stroke = (radius * 0.14).max(0.65);
    let dist = match control {
        WindowControl::Close => {
            let d1 = dist_to_segment(dx, dy, -arm, -arm, arm, arm);
            let d2 = dist_to_segment(dx, dy, -arm, arm, arm, -arm);
            d1.min(d2)
        }
        WindowControl::Minimize => dist_to_segment(dx, dy, -arm, 0.0, arm, 0.0),
        WindowControl::Maximize => {
            let d1 = dist_to_segment(dx, dy, -arm, 0.0, arm, 0.0);
            let d2 = dist_to_segment(dx, dy, 0.0, -arm, 0.0, arm);
            d1.min(d2)
        }
    };
    ((half_stroke + 0.5 - dist).clamp(0.0, 1.0)) * 0.78
}

fn dist_to_segment(px: f32, py: f32, x1: f32, y1: f32, x2: f32, y2: f32) -> f32 {
    let vx = x2 - x1;
    let vy = y2 - y1;
    let len2 = vx * vx + vy * vy;
    let t = if len2 <= 1e-6 {
        0.0
    } else {
        (((px - x1) * vx + (py - y1) * vy) / len2).clamp(0.0, 1.0)
    };
    let cx = x1 + t * vx;
    let cy = y1 + t * vy;
    ((px - cx) * (px - cx) + (py - cy) * (py - cy)).sqrt()
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn cursor_xy(lparam: LPARAM) -> (f32, f32) {
    let x = (lparam.0 & 0xFFFF) as i16 as f32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
    (x, y)
}

unsafe extern "system" fn overlay_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_MOUSEMOVE => {
            let (px, py) = cursor_xy(lparam);
            let redraw = MANAGER.with_borrow_mut(|mgr| {
                let target = *mgr.by_overlay.get(&(hwnd.0 as isize))?;
                let style = mgr.style;
                let state = mgr.overlays.get_mut(&target)?;
                let mut need_redraw = false;
                if !state.hovered {
                    state.hovered = true;
                    need_redraw = true;
                }
                if !state.tracking_leave {
                    let mut track = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    // SAFETY: Registers mouse-leave tracking on our own live overlay HWND.
                    if unsafe { TrackMouseEvent(&mut track) }.is_ok() {
                        state.tracking_leave = true;
                    }
                }
                if state.pressed.is_some() {
                    let w = (state.rect.right - state.rect.left) as f32;
                    let h = (state.rect.bottom - state.rect.top) as f32;
                    let over = hit_test_button(w, h, state.scale, style, px, py);
                    if over != state.pressed {
                        need_redraw = true;
                    }
                }
                need_redraw.then_some((*state, style))
            });
            if let Some((state, style)) = redraw {
                render_overlay(&state, style);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            let redraw = MANAGER.with_borrow_mut(|mgr| {
                let target = *mgr.by_overlay.get(&(hwnd.0 as isize))?;
                let style = mgr.style;
                let state = mgr.overlays.get_mut(&target)?;
                state.tracking_leave = false;
                if state.hovered {
                    state.hovered = false;
                    return Some((*state, style));
                }
                None
            });
            if let Some((state, style)) = redraw {
                render_overlay(&state, style);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let (px, py) = cursor_xy(lparam);
            let redraw = MANAGER.with_borrow_mut(|mgr| {
                let target = *mgr.by_overlay.get(&(hwnd.0 as isize))?;
                let style = mgr.style;
                let state = mgr.overlays.get_mut(&target)?;
                let w = (state.rect.right - state.rect.left) as f32;
                let h = (state.rect.bottom - state.rect.top) as f32;
                let hit = hit_test_button(w, h, state.scale, style, px, py)?;
                state.pressed = Some(hit);
                // SAFETY: Captures mouse for our own live overlay HWND.
                unsafe {
                    SetCapture(hwnd);
                }
                Some((*state, style))
            });
            if let Some((state, style)) = redraw {
                render_overlay(&state, style);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (px, py) = cursor_xy(lparam);
            // SAFETY: Releases capture owned by our overlay window.
            unsafe {
                if GetCapture() == hwnd {
                    let _ = ReleaseCapture();
                }
            }
            let outcome = MANAGER.with_borrow_mut(|mgr| {
                let target = *mgr.by_overlay.get(&(hwnd.0 as isize))?;
                let style = mgr.style;
                let state = mgr.overlays.get_mut(&target)?;
                let pressed = state.pressed.take()?;
                let w = (state.rect.right - state.rect.left) as f32;
                let h = (state.rect.bottom - state.rect.top) as f32;
                let released = hit_test_button(w, h, state.scale, style, px, py);
                let action = (released == Some(pressed)).then_some((target, pressed));
                Some((*state, style, action))
            });
            if let Some((state, style, action)) = outcome {
                render_overlay(&state, style);
                if let Some((target, control)) = action {
                    match control {
                        WindowControl::Close => {
                            let _ = tracker::request_close_window(target);
                        }
                        WindowControl::Minimize => {
                            let _ = tracker::request_minimize_window(target);
                        }
                        WindowControl::Maximize => {
                            let _ = tracker::request_toggle_maximize_window(target);
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            let redraw = MANAGER.with_borrow_mut(|mgr| {
                let target = *mgr.by_overlay.get(&(hwnd.0 as isize))?;
                let style = mgr.style;
                let state = mgr.overlays.get_mut(&target)?;
                if state.pressed.take().is_some() {
                    return Some((*state, style));
                }
                None
            });
            if let Some((state, style)) = redraw {
                render_overlay(&state, style);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn button_order_places_green_yellow_red_left_to_right() {
        let style = Style {
            enabled: true,
            diameter: 12,
            spacing: 8,
        };
        let (centers, _) = button_layout(138.0, 32.0, 1.0, style);
        assert!(centers[0].0 < centers[1].0);
        assert!(centers[1].0 < centers[2].0);
        assert_eq!(BUTTON_ORDER[0], WindowControl::Maximize);
        assert_eq!(BUTTON_ORDER[1], WindowControl::Minimize);
        assert_eq!(BUTTON_ORDER[2], WindowControl::Close);
    }

    #[test]
    fn hit_test_matches_each_traffic_light_center() {
        let style = Style {
            enabled: true,
            diameter: 12,
            spacing: 8,
        };
        let (centers, _) = button_layout(138.0, 32.0, 1.0, style);
        for (expected, (cx, cy)) in BUTTON_ORDER.into_iter().zip(centers) {
            assert_eq!(
                hit_test_button(138.0, 32.0, 1.0, style, cx, cy),
                Some(expected)
            );
        }
        assert_eq!(hit_test_button(138.0, 32.0, 1.0, style, 5.0, 16.0), None);
    }

    #[test]
    fn paint_pixels_clips_top_right_corner_when_not_maximized() {
        let (w, h) = (138, 32);
        let mut pixels = vec![0u32; w * h];
        let (centers, radius) = button_layout(
            w as f32,
            h as f32,
            1.0,
            Style {
                enabled: true,
                diameter: 12,
                spacing: 8,
            },
        );
        paint_pixels(
            &mut pixels,
            w,
            h,
            [32, 32, 32],
            8.0,
            centers,
            radius,
            true,
            false,
            None,
        );
        // Very top-right pixel should be fully transparent (outside corner radius).
        assert_eq!(pixels[w - 1] >> 24, 0);
        // Bottom-left pixel should be solid background.
        assert_eq!(pixels[(h - 1) * w] >> 24, 255);
    }
}
