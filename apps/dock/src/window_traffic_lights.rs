//! System-wide macOS "traffic light" overlays positioned over the native
//! top-right caption buttons of open application windows (File Explorer,
//! browsers, editors, terminals, etc.).
//!
//! Each eligible window gets a tiny, non-activating, non-topmost layered popup
//! pinned immediately above that window in Z-order (`GetWindow(GW_HWNDPREV)`).
//! No DLL injection, no global mouse hooks, and zero GPU swapchain overhead:
//! bitmaps are rendered directly as premultiplied 32-bit BGRA DIBs via
//! `UpdateLayeredWindow`.
//!
//! Window events alone cannot keep the overlays right (Windows reorders and
//! shows windows without telling us), so a light watchdog timer re-checks
//! them twice a second: it finds windows the dock's own list leaves out
//! (dialogs, untitled windows), restacks overlays that fell behind their
//! window, brings them back to the window's virtual desktop and takes the
//! delayed caption-colour sample after an active/inactive fade.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

use muelle_core::preview::WindowControl;
use muelle_shell::{
    icons::IconImage,
    sample,
    tracker::{self, TrackedWindow},
};
use windows::{
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM},
        Graphics::{
            Dwm::{
                DWMWA_CAPTION_BUTTON_BOUNDS, DWMWA_CAPTION_COLOR, DWMWA_CLOAKED, DWMWA_USE_IMMERSIVE_DARK_MODE,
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
            Com::{CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx},
            LibraryLoader::GetModuleHandleW,
            Threading::GetCurrentProcessId,
        },
        UI::{
            HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI},
            Shell::{IVirtualDesktopManager, VirtualDesktopManager},
            Input::KeyboardAndMouse::{
                GetAsyncKeyState, GetCapture, ReleaseCapture, SetCapture, TME_LEAVE,
                TRACKMOUSEEVENT, TrackMouseEvent, VK_LBUTTON, VK_RBUTTON,
            },
            WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, EnumWindows, GA_ROOT, GW_HWNDPREV, GWL_EXSTYLE,
                GWL_STYLE, GetAncestor, GetClassNameW, GetClientRect, GetCursorPos, GetWindow,
                GetWindowLongW, GetWindowRect, GetWindowThreadProcessId, HWND_NOTOPMOST, HWND_TOP,
                HWND_TOPMOST,
                IDC_ARROW, IsIconic, IsWindow, IsWindowVisible, IsZoomed, KillTimer, LoadCursorW,
                MA_NOACTIVATE, RegisterClassW, SMTO_ABORTIFHUNG, SMTO_BLOCK, SWP_HIDEWINDOW,
                SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
                SendMessageTimeoutW, SetTimer,
                SetWindowPos, TITLEBARINFOEX, ULW_ALPHA, UpdateLayeredWindow, WINDOW_EX_STYLE,
                WindowFromPoint, WM_CAPTURECHANGED, WM_GETTITLEBARINFOEX, WM_LBUTTONDOWN,
                CallNextHookEx, HHOOK, MSLLHOOKSTRUCT, SetWindowsHookExW, UnhookWindowsHookEx,
                WH_MOUSE_LL, WM_RBUTTONDOWN,
                WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_NCHITTEST, WNDCLASSW, WS_CAPTION, WS_CHILD,
                WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_MAXIMIZE,
                WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU, WS_THICKFRAME,
            },
        },
    },
    core::{BOOL, PCWSTR, w},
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
/// A measured caption height is reused for this long before it is measured again.
const PROBE_REUSE: Duration = Duration::from_secs(30);
/// A window that did not answer the caption probe is not asked again for this long.
const PROBE_FAIL_BACKOFF: Duration = Duration::from_secs(10);
/// A re-measure that differs a lot from the last one is only believed once the
/// last one is this old.
const PROBE_DISTRUST: Duration = Duration::from_secs(60);
/// Minimum and maximum measured caption bar height (logical px).
const MIN_CAPTION_HEIGHT: f32 = 24.0;
const MAX_CAPTION_HEIGHT: f32 = 56.0;
/// Right margin inside the overlay so the red button sits cleanly inside the window edge.
const RIGHT_INSET: f32 = 14.0;
/// Windows 11 rounded top-right corner radius for non-maximized windows.
const WIN11_CORNER_RADIUS: f32 = 8.0;
/// Thin horizontal anti-aliasing fade on the left edge of the overlay (logical px).
/// Kept narrow so a subtle Mica/gradient difference never reads as a vertical bar.
const LEFT_FADE_WIDTH: f32 = 2.0;
/// Minimum target window dimensions (logical px) to receive traffic lights.
const MIN_TARGET_WIDTH: f32 = 240.0;
const MIN_TARGET_HEIGHT: f32 = 100.0;
/// Number of consecutive `sync` passes a live window may be missing from the
/// tracker list before its overlay is destroyed. Prevents destroy/recreate
/// churn (visible flicker + lost sampled color) when the tracker briefly omits
/// a window.
const MAX_MISSED_SYNCS: u8 = 3;
/// Number of consecutive transient ineligibility ticks (e.g. a WinUI 3 app
/// briefly reporting `DWMWA_CLOAKED` during a transition) before hiding an
/// already-visible overlay.
const MAX_TRANSIENT_INELIGIBLE_SYNCS: u8 = 2;
/// Minimum interval between `EVENT_OBJECT_REORDER`-driven restack passes.
const REORDER_RESTACK_INTERVAL: Duration = Duration::from_millis(16);
/// A new live-sampled background must differ from the current one by at least
/// this much (sum of channel deltas) before it replaces it. Small enough to
/// eliminate visible seams while still ignoring 1-bit dither noise.
const BG_HYSTERESIS: i32 = 10;
/// A colour change at least this large needs a second agreeing sample.
const BIG_BG_JUMP: i32 = 24;
/// From the moment the yellow button is pressed, the overlay stays up at
/// least this long so the native buttons never show before the window leaves.
const MINIMIZE_GRACE: Duration = Duration::from_millis(150);
/// Upper bound for the Z-order walk in `plan_zorder`.
const MAX_ZORDER_WALK: usize = 4096;
/// How often the watchdog re-checks every overlay (and looks for new windows).
const WATCHDOG_MS: u32 = 500;
/// The faster cadence used for a moment after a window is shown, minimized,
/// restored, or while an overlay waits for its first live colour sample.
const FAST_WATCHDOG_MS: u32 = 40;
/// How often the mouse buttons (and in-flight minimize hides) are polled.
const CLICK_POLL_MS: u32 = 20;
/// After a button goes down or up, the overlays are restacked on every poll
/// for this long. Clicking a window raises it, which put it above its own
/// overlay (the overlay sits just above it) until the next watchdog pass: the
/// lights vanished at the first click and came back by themselves.
const CLICK_BURST: Duration = Duration::from_millis(600);
/// How long the faster cadence lasts after it was asked for.
const FAST_WINDOW: Duration = Duration::from_millis(2500);
/// A window that gets a new active/inactive state is sampled again this long
/// afterwards, once DWM has finished fading its title bar between the two
/// colours. Sampling at the instant of the change read the old colour.
const RESAMPLE_DELAY: Duration = Duration::from_millis(280);
/// After a window starts minimizing or restoring, pause live screen sampling
/// briefly so a shrinking click-through `stand_in` or DWM fade of a light
/// window cannot bleed into a dark window uncovered underneath.
const COLOR_SAMPLE_COOLDOWN: Duration = Duration::from_millis(550);
/// Maximum vertical row delta from the title-bar base colour before a row is
/// treated as a pill button/icon/tab outlier (keeps subtle Mica gradients).
const MAX_ROW_DEVIATION: i32 = 28;
/// Maximum time to keep a minimizing window's overlay visible while waiting
/// for `IsIconic` / hide / cloak to confirm the window has left the screen.
const MINIMIZE_HIDE_TIMEOUT: Duration = Duration::from_millis(250);
/// While a genie flight pins the live overlay above its stand-in, the overlay
/// must stay up until `hide_for_flight` / `Flight::drop` release it. Capture
/// (up to 750 ms), handover and the flight itself take far longer than
/// `MINIMIZE_HIDE_TIMEOUT`; hiding at 250 ms exposed the native caption
/// buttons in the stand-in thumbnail. This is only a safety net (the flight's
/// own timeout is 2 s).
const FLIGHT_PIN_TIMEOUT: Duration = Duration::from_secs(3);
/// How often we re-verify virtual desktop membership when no cloak/uncloak
/// event has arrived (keeps COM STA message pumping off the hot path).
const DESKTOP_CHECK_INTERVAL: Duration = Duration::from_secs(3);
/// Minimum interval between live caption-color retries for a visible overlay
/// that is still using a fallback color.
const UNSAMPLE_RETRY_INTERVAL: Duration = Duration::from_millis(150);
/// A window the watchdog found but could not give an overlay is not looked at
/// again for this long.
const REJECT_TTL: Duration = Duration::from_secs(1);

/// How often, and how many times, a failed caption height probe is retried.
const PROBE_RETRY_INTERVAL: Duration = Duration::from_millis(300);
const PROBE_RETRIES: u8 = 6;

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

/// How the overlay sat relative to its window's visible frame when it was last
/// measured in full. The buttons are anchored to the top-right corner, so
/// these distances stay the same while the window is resized.
#[derive(Clone, Copy)]
struct CachedRect {
    right_gap: i32,
    top_gap: i32,
    width: i32,
    height: i32,
    at: Instant,
}

/// A full measurement is reused this long; after that the window is asked again.
const GEOM_REUSE: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug)]
struct OverlayGeometry {
    rect: RECT,
    /// The window's visible frame when this was measured.
    frame: RECT,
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
    /// Consecutive `sync` passes in which the tracker did not list this window.
    missed_syncs: u8,
    /// Consecutive `sync` passes in which a live window reported a transient
    /// ineligibility reason (e.g. brief `DWMWA_CLOAKED` flicker).
    ineligible_syncs: u8,
    /// When the target started minimizing; the overlay stays up until the
    /// window is actually iconic/hidden/cloaked (or `MINIMIZE_HIDE_TIMEOUT`).
    minimizing_at: Option<Instant>,
    /// Set while a genie minimize `stand_in` is visible so the live overlay
    /// stays pinned right above it until the strips take off.
    flight_pinned: Option<HWND>,
    /// The last live caption colour seen for `[inactive, active]`, so a
    /// window changing state gets its colour back at once instead of
    /// depending on a sample taken in the middle of DWM's fade.
    bg_cache: [Option<[u8; 3]>; 2],
    /// When to take the verifying caption sample after a state change.
    resample_at: Option<Instant>,
    /// When the overlay's virtual desktop was last verified against `target`.
    last_desktop_check: Option<Instant>,
    /// When we last tried to grab a live caption sample while unsampled.
    last_sample_try: Option<Instant>,
    /// The window's visible frame at the last measurement: when it has not
    /// moved, the watchdog skips measuring again.
    frame: RECT,
}

/// Result of measuring where the overlay should sit.
enum GeometryOutcome {
    /// Fresh geometry is available.
    Ready(OverlayGeometry),
    /// A query failed transiently (window busy / DWM hiccup). The existing
    /// overlay must be left exactly as it is: hiding it here is what made the
    /// traffic lights randomly blink out.
    Transient,
    /// The window genuinely cannot carry traffic lights (too small, etc.).
    Unsupported(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Eligibility {
    Yes,
    /// Brief DWM/visibility glitch that may clear on the next pass.
    Transient(&'static str),
    /// Definite exclusion (minimized, child, toolwindow, Muelle Settings, fullscreen).
    No(&'static str),
}

fn should_hide_for_eligibility(visible: bool, transient: bool, consecutive: u8) -> bool {
    !visible || !transient || consecutive >= MAX_TRANSIENT_INELIGIBLE_SYNCS
}

#[derive(Default)]
struct Manager {
    class_registered: bool,
    style: Style,
    overlays: HashMap<isize, OverlayState>,
    /// Per-row sampled title-bar colours for each window so Mica/Acrylic/vertical
    /// gradients and top borders blend invisibly into the caption bar.
    row_colors: HashMap<isize, Vec<[u8; 3]>>,
    /// Reverse lookup: overlay HWND value -> target window HWND value.
    by_overlay: HashMap<isize, isize>,
    foreground: isize,
    /// Thread timer of the watchdog; zero when it is not running.
    timer: usize,
    /// Current period of that timer, in milliseconds.
    watchdog_ms: u32,
    /// Thread timer that polls the mouse buttons; zero when not running.
    click_timer: usize,
    /// Low-level mouse hook (`HHOOK` as an integer); zero when not installed.
    /// It raises a clicked window's overlay *before* the window itself is
    /// raised, so the native buttons never show for a frame.
    mouse_hook: isize,
    buttons_down: bool,
    burst_until: Option<Instant>,
    /// Until when live caption screen sampling is paused (during minimize/restore
    /// transitions so fading windows cannot bleed into uncovered windows).
    color_sample_hold_until: Option<Instant>,
    /// Genie flights alive right now. While any exists the screen shows
    /// flying strips / a stand-in of the minimizing window, so live caption
    /// sampling of *any* window would read that window's colours.
    active_flights: u32,
    /// Until when the watchdog runs at `FAST_WATCHDOG_MS`.
    fast_until: Option<Instant>,
    /// Windows the watchdog found but could not give an overlay, and when.
    rejected: HashMap<isize, Instant>,
    /// Shell service that says which virtual desktop a window lives on.
    desktops: Option<IVirtualDesktopManager>,
    desktops_failed: bool,
    /// Set on cloak/uncloak events so virtual desktop membership is re-checked
    /// on the next pass without calling COM on every tick.
    desktop_dirty: bool,
    /// Re-entrancy guard: COM (`IVirtualDesktopManager`) and
    /// `SendMessageTimeoutW` can pump Win32 timers/events on this UI thread
    /// while a sync pass is mid-flight.
    busy: bool,
    /// Set when an event arrived while `busy` was true so the outer pass
    /// schedules a single follow-up reconciliation.
    pending_reconcile: bool,
    /// Last time `on_zorder_change` triggered a restack pass.
    last_reorder_restack: Option<Instant>,
}

/// RAII guard for `Manager::busy`, guaranteeing release even on early return
/// or panic.
struct SyncGuard;

impl Drop for SyncGuard {
    fn drop(&mut self) {
        let need_followup = MANAGER.with_borrow_mut(|mgr| {
            mgr.busy = false;
            std::mem::take(&mut mgr.pending_reconcile) && mgr.style.enabled
        });
        if need_followup {
            request_fast_watchdog();
        }
    }
}

fn enter_sync(mark_pending: bool) -> Option<SyncGuard> {
    MANAGER.with_borrow_mut(|mgr| {
        if mgr.busy {
            if mark_pending {
                mgr.pending_reconcile = true;
            }
            return None;
        }
        mgr.busy = true;
        Some(SyncGuard)
    })
}

/// Notifies the traffic-light manager that windows were cloaked or uncloaked
/// (e.g. virtual desktop switch) so virtual desktop membership is re-checked.
pub fn on_desktop_visibility_changed() {
    MANAGER.with_borrow_mut(|mgr| {
        if mgr.style.enabled {
            mgr.desktop_dirty = true;
        }
    });
}

thread_local! {
    static MANAGER: RefCell<Manager> = RefCell::new(Manager::default());
    static TRAILING_RESTACK: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Updates the enabled state and button geometry from config.
/// When disabled, destroys all live overlay windows immediately.
pub fn set_style(enabled: bool, diameter: u8, spacing: u8) {
    debug_log(&format!(
        "set_style enabled={enabled} diameter={diameter} spacing={spacing}"
    ));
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
            mgr.rejected.clear();
            (true, hwnds, Vec::new())
        } else {
            let list: Vec<isize> = mgr.overlays.keys().copied().collect();
            (true, Vec::new(), list)
        }
    });
    if !changed {
        return;
    }
    if next.enabled {
        start_watchdog();
    } else {
        stop_watchdog();
    }
    for hwnd in to_destroy {
        destroy_hwnd(hwnd);
    }
    for target in redraw_list {
        render_for_target(target, next);
    }
}

/// Synchronizes overlays with the currently tracked user windows (and with
/// any other window that can carry traffic lights).
pub fn sync(windows: &[TrackedWindow]) {
    let tracked: Vec<(isize, bool)> = windows.iter().map(|w| (w.hwnd, w.minimized)).collect();
    reconcile(&tracked);
}

/// Starts the watchdog thread timer (once).
fn start_watchdog() {
    if MANAGER.with_borrow(|mgr| mgr.timer != 0) {
        return;
    }
    // SAFETY: A thread timer (no window) on the UI thread: its callback runs
    // from the dock's message loop, never concurrently with other dock code.
    let id = unsafe { SetTimer(None, 0, WATCHDOG_MS, Some(watchdog_proc)) };
    if id != 0 {
        MANAGER.with_borrow_mut(|mgr| {
            mgr.timer = id;
            mgr.watchdog_ms = WATCHDOG_MS;
        });
    }
    // SAFETY: A second thread timer on the UI thread, for the click restack.
    let click = unsafe { SetTimer(None, 0, CLICK_POLL_MS, Some(click_proc)) };
    if click != 0 {
        MANAGER.with_borrow_mut(|mgr| mgr.click_timer = click);
    }
    install_mouse_hook();
}

/// Installs the low-level mouse hook (once). It runs on the UI thread before
/// the click reaches the window under the cursor.
fn install_mouse_hook() {
    static LEGEND: std::sync::Once = std::sync::Once::new();
    LEGEND.call_once(|| {
        if LAG_DIAGNOSTICS {
            debug_log(
                "LAG diagnostics on. EXPOSED = overlay below its window (native buttons visible, \
                 with how long); STALE-FRAME = overlay on an old window rectangle; SLOW x = a UI \
                 thread step took long; BG = background colour change and its source; \
                 HOOK = mouse hook on a click; CLICK = maximize/restore click to re-measure",
            );
        }
    });
    if MANAGER.with_borrow(|mgr| mgr.mouse_hook != 0) {
        return;
    }
    // SAFETY: Installs a thread-affine low-level hook; its callback only
    // reads window state and restacks our own overlays.
    unsafe {
        let Ok(instance) = GetModuleHandleW(None) else {
            return;
        };
        if let Ok(hook) = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook_proc), Some(instance.into()), 0) {
            MANAGER.with_borrow_mut(|mgr| mgr.mouse_hook = hook.0 as isize);
        }
    }
}

fn remove_mouse_hook() {
    let hook = MANAGER.with_borrow_mut(|mgr| std::mem::take(&mut mgr.mouse_hook));
    if hook != 0 {
        // SAFETY: Removes the hook installed by `install_mouse_hook`.
        unsafe {
            let _ = UnhookWindowsHookEx(HHOOK(hook as *mut _));
        }
    }
}

unsafe extern "system" fn mouse_hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && (wparam.0 as u32 == WM_LBUTTONDOWN || wparam.0 as u32 == WM_RBUTTONDOWN) {
        // SAFETY: For `WH_MOUSE_LL`, `lparam` points to an `MSLLHOOKSTRUCT`.
        let pt = unsafe { (*(lparam.0 as *const MSLLHOOKSTRUCT)).pt };
        pre_raise_overlay_at(pt);
    }
    // SAFETY: Standard forwarding to the next hook.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// A click is about to activate (and raise) the window under `pt`. Put that
/// window's overlay at the front of the topmost band now, so it is already
/// above the window when the window comes up. Never blocks and never panics:
/// if the manager is busy, the normal restack paths do the job a few ms later.
fn pre_raise_overlay_at(pt: POINT) {
    let _slow = SlowGuard::new("SLOW mouse-hook", 0, 8);
    let overlay = MANAGER.with(|cell| {
        let Ok(mgr) = cell.try_borrow() else {
            lag_log("HOOK", 0, "skipped: the manager was busy, so this click was not pre-raised");
            return None;
        };
        if !mgr.style.enabled {
            return None;
        }
        // SAFETY: Read-only hit-test queries.
        let root = unsafe {
            let hit = WindowFromPoint(pt);
            if hit.0.is_null() {
                return None;
            }
            GetAncestor(hit, GA_ROOT)
        };
        let target = root.0 as isize;
        // Also for the window that is already in front: when a helper window
        // of the same app sits above it, its overlay lives just under that
        // helper, and the click raises the app window above both (flash of the
        // native buttons until the next restack).
        let state = mgr.overlays.get(&target)?;
        if state.visible && state.flight_pinned.is_none() {
            lag_log(
                "HOOK",
                target,
                &format!(
                    "click on this window, pre-raising its overlay (window was {})",
                    if target == mgr.foreground { "in front" } else { "behind" }
                ),
            );
            Some((state.overlay, target))
        } else {
            None
        }
    });
    let Some((overlay, target)) = overlay else {
        return;
    };
    HOOK_AT.set(Some((target, Instant::now())));
    let below = find_non_overlay_topmost_above(overlay);
    let flags = SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE;
    // SAFETY: `overlay` is owned by this UI thread.
    let (first, second) = unsafe {
        let first = SetWindowPos(overlay, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
        let second = below.map(|above| SetWindowPos(overlay, Some(above), 0, 0, 0, 0, flags));
        (first, second)
    };
    if LAG_DIAGNOSTICS {
        // What the raise did: if the overlay is still not above the window
        // here, the hook cannot help for this click and the line says why.
        let above_now = overlay_above_target(HWND(target as *mut _), overlay);
        let failed = first.is_err() || second.as_ref().is_some_and(Result::is_err);
        if failed || above_now != Some(true) {
            lag_log(
                "HOOK",
                target,
                &format!(
                    "pre-raise did NOT put the overlay above its window: above={above_now:?}, topmost={}, first={first:?}, second={second:?}, below_topmost={below:?}",
                    is_topmost(overlay)
                ),
            );
        }
    }
}

unsafe extern "system" fn click_proc(_: HWND, _: u32, _: usize, _: u32) {
    // SAFETY: Read-only key-state queries.
    let down = unsafe {
        (GetAsyncKeyState(i32::from(VK_LBUTTON.0)) as u16 & 0x8000) != 0
            || (GetAsyncKeyState(i32::from(VK_RBUTTON.0)) as u16 & 0x8000) != 0
    };
    let now = Instant::now();
    let watched: Vec<(isize, HWND, Option<HWND>, Instant)> = if LAG_DIAGNOSTICS {
        MANAGER.with_borrow(|mgr| {
            mgr.overlays
                .iter()
                .filter_map(|(&target, state)| {
                    let started = state.minimizing_at.or_else(|| {
                        state.flight_pinned.map(|_| MINIMIZE_CLICK.get().map_or(now, |(_, at)| at))
                    })?;
                    Some((target, state.overlay, state.flight_pinned, started))
                })
                .collect()
        })
    } else {
        Vec::new()
    };
    diagnose_minimize(&watched);
    let (run, minimizing) = MANAGER.with_borrow_mut(|mgr| {
        if down != mgr.buttons_down {
            mgr.buttons_down = down;
            mgr.burst_until = Some(now + CLICK_BURST);
        }
        let minimizing: Vec<(isize, Instant, bool)> = mgr
            .overlays
            .iter()
            .filter_map(|(&target, state)| {
                state
                    .visible
                    .then_some(state.minimizing_at)
                    .flatten()
                    .map(|at| (target, at, state.flight_pinned.is_some()))
            })
            .collect();
        (
            mgr.burst_until.is_some_and(|until| now < until),
            minimizing,
        )
    });
    let mut hid_any = false;
    for (target, started, flight_pinned) in minimizing {
        let hwnd = HWND(target as *mut _);
        // While a genie `stand_in` is covering the minimizing window, keep
        // the live overlay pinned above it until `hide_for_flight` runs (or
        // the safety timeout elapses).
        let gone = if flight_pinned {
            false
        } else {
            // SAFETY: Read-only visibility queries.
            unsafe {
                !IsWindow(Some(hwnd)).as_bool()
                    || IsIconic(hwnd).as_bool()
                    || !IsWindowVisible(hwnd).as_bool()
                    || is_cloaked(hwnd)
            }
        };
        if should_hide_minimizing(
            gone,
            now.saturating_duration_since(started),
            flight_pinned,
        ) {
            let hide = MANAGER.with_borrow_mut(|mgr| {
                let state = mgr.overlays.get_mut(&target)?;
                if !state.visible || state.minimizing_at != Some(started) {
                    return None;
                }
                state.visible = false;
                state.minimizing_at = None;
                state.flight_pinned = None;
                state.hovered = false;
                state.pressed = None;
                state.tracking_leave = false;
                Some(state.overlay)
            });
            if let Some(hwnd_to_hide) = hide {
                debug_log(&format!(
                    "hidden after minimize transition {target:#x} (gone={gone}, flight_pinned={flight_pinned})"
                ));
                hide_hwnd(hwnd_to_hide);
                hid_any = true;
            }
        } else if !gone
            && !flight_pinned
            && now.saturating_duration_since(started) >= MINIMIZE_HIDE_TIMEOUT
        {
            // The window is still there (the minimize was refused or is not
            // happening): stop treating it as minimizing, keep the lights.
            MANAGER.with_borrow_mut(|mgr| {
                if let Some(state) = mgr.overlays.get_mut(&target)
                    && state.minimizing_at == Some(started)
                {
                    state.minimizing_at = None;
                }
            });
        }
    }
    if run {
        // Track maximize/restore frame jumps at 20 ms cadence right after any
        // click (e.g. green button or double-clicking a title bar).
        let front_moved = MANAGER.with_borrow(|mgr| {
            if !mgr.style.enabled || mgr.busy {
                return None;
            }
            let fg = mgr.foreground;
            let state = mgr.overlays.get(&fg)?;
            if state.flight_pinned.is_some() {
                return None;
            }
            let rect = tracker::visible_rect(fg)?;
            (!same_rect(rect, state.frame)).then_some((fg, mgr.style))
        });
        if let Some((fg, style)) = front_moved
            && let Some(_guard) = enter_sync(true)
        {
            sync_target(fg, false, true, style, true, false);
        }
        restack_all();
    } else if hid_any {
        restack_all();
    }
}

/// Snapshot of a window's traffic-light overlay so the genie capture worker
/// can composite the exact lights directly onto the flying screenshot (never
/// showing the target window's native Windows buttons during minimize/restore).
#[derive(Clone, Debug)]
pub struct CapturePatch {
    rect: RECT,
    scale: f32,
    maximized: bool,
    active: bool,
    bg_color: [u8; 3],
    row_colors: Option<Vec<[u8; 3]>>,
    style: Style,
}

/// Captures the current traffic-light overlay parameters for `target`.
#[must_use]
pub fn capture_patch(target: isize) -> Option<CapturePatch> {
    MANAGER.with_borrow(|mgr| {
        if !mgr.style.enabled {
            return None;
        }
        let state = mgr.overlays.get(&target)?;
        if state.rect.right <= state.rect.left || state.rect.bottom <= state.rect.top {
            return None;
        }
        Some(CapturePatch {
            rect: state.rect,
            scale: state.scale,
            maximized: state.maximized,
            active: state.active,
            bg_color: state.bg_color,
            row_colors: mgr.row_colors.get(&target).cloned(),
            style: mgr.style,
        })
    })
}

/// Composites `patch` directly onto a BGRA capture image whose top-left screen
/// coordinate is `origin`. Thread-safe: touches no Win32 state or TLS.
pub fn paint_patch_onto_image(patch: &CapturePatch, image: &mut IconImage, origin: (i32, i32)) {
    let pw = (patch.rect.right - patch.rect.left).max(0);
    let ph = (patch.rect.bottom - patch.rect.top).max(0);
    if pw == 0 || ph == 0 || image.width == 0 || image.height == 0 {
        return;
    }
    let w_f = pw as f32;
    let h_f = ph as f32;
    let (centers, radius) = button_layout(w_f, h_f, patch.scale, patch.style);
    let corner_r = if patch.maximized {
        0.0
    } else {
        (WIN11_CORNER_RADIUS * patch.scale).min(h_f / 2.0)
    };
    let fade_w = (LEFT_FADE_WIDTH * patch.scale).clamp(0.0, w_f * 0.12);
    let mut pixels = vec![0u32; (pw * ph) as usize];
    paint_pixels(
        &mut pixels,
        pw as usize,
        ph as usize,
        patch.bg_color,
        patch.row_colors.as_deref(),
        corner_r,
        fade_w,
        centers,
        radius,
        patch.active,
        false,
        None,
    );
    let iw = image.width as i32;
    let ih = image.height as i32;
    for sy in 0..ph {
        let dy = patch.rect.top - origin.1 + sy;
        if dy < 0 || dy >= ih {
            continue;
        }
        let src_row = (sy * pw) as usize;
        let dst_row = (dy as usize) * (image.width as usize) * 4;
        for sx in 0..pw {
            let dx = patch.rect.left - origin.0 + sx;
            if dx < 0 || dx >= iw {
                continue;
            }
            let argb = pixels[src_row + sx as usize];
            let sa = (argb >> 24) & 0xFF;
            if sa == 0 {
                continue;
            }
            let sr = (argb >> 16) & 0xFF;
            let sg = (argb >> 8) & 0xFF;
            let sb = argb & 0xFF;
            let di = dst_row + (dx as usize) * 4;
            if sa == 255 {
                image.bgra[di] = sb as u8;
                image.bgra[di + 1] = sg as u8;
                image.bgra[di + 2] = sr as u8;
                image.bgra[di + 3] = 255;
            } else {
                let inv = 255 - sa;
                image.bgra[di] = (sb + (u32::from(image.bgra[di]) * inv + 127) / 255).min(255) as u8;
                image.bgra[di + 1] =
                    (sg + (u32::from(image.bgra[di + 1]) * inv + 127) / 255).min(255) as u8;
                image.bgra[di + 2] =
                    (sr + (u32::from(image.bgra[di + 2]) * inv + 127) / 255).min(255) as u8;
                image.bgra[di + 3] = 255;
            }
        }
    }
}

/// " (+N ms since the minimize click)" when `target`'s yellow button was
/// pressed in the last 3 s, for the timeline in the log.
fn since_minimize_click(target: isize) -> String {
    match MINIMIZE_CLICK.get() {
        Some((clicked, at)) if clicked == target && at.elapsed() < Duration::from_secs(3) => {
            format!(" (+{} ms since the minimize click)", at.elapsed().as_millis())
        }
        _ => String::new(),
    }
}

/// While a minimize is under way, reports the moments the native caption
/// buttons could be seen: the overlay hidden or below what it must cover. One
/// line per kind, 100 ms apart at most.
fn diagnose_minimize(overlays: &[(isize, HWND, Option<HWND>, Instant)]) {
    if !LAG_DIAGNOSTICS {
        return;
    }
    for &(target, overlay, pinned, started) in overlays {
        let hwnd = HWND(target as *mut _);
        // SAFETY: Read-only window state queries.
        let (overlay_shown, iconic, shown, cloaked) = unsafe {
            (
                IsWindowVisible(overlay).as_bool(),
                IsIconic(hwnd).as_bool(),
                IsWindowVisible(hwnd).as_bool(),
                is_cloaked(hwnd),
            )
        };
        let on_screen = shown && !iconic && !cloaked;
        let ms = started.elapsed().as_millis();
        let cover = pinned.map_or(hwnd, |flight| flight);
        let above = overlay_above_target(cover, overlay);
        let covering_something = pinned.is_some() || on_screen;
        if covering_something && (!overlay_shown || above == Some(false)) {
            lag_log(
                "EXPOSED-MINIMIZE",
                target,
                &format!(
                    "+{ms} ms into the minimize: overlay_visible={overlay_shown} above_{}={above:?} window_on_screen={on_screen} (iconic={iconic}, visible={shown}, cloaked={cloaked}) pinned={}",
                    if pinned.is_some() { "stand_in" } else { "window" },
                    pinned.is_some()
                ),
            );
        }
    }
}

/// Pins `target`'s live traffic-light overlay right above a genie `stand_in`
/// / flight overlay while the DWM thumbnail is shown before takeoff.
pub fn raise_for_flight(target: isize, flight_overlay: HWND) {
    debug_log(&format!(
        "raise_for_flight {target:#x} above {flight_overlay:?}{}",
        since_minimize_click(target)
    ));
    let entry = MANAGER.with_borrow_mut(|mgr| {
        if !mgr.style.enabled {
            return None;
        }
        let state = mgr.overlays.get_mut(&target)?;
        state.flight_pinned = Some(flight_overlay);
        state.minimizing_at.get_or_insert_with(Instant::now);
        Some(*state)
    });
    let Some(state) = entry else {
        return;
    };
    let below = find_non_overlay_topmost_above(flight_overlay);
    let flags = SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW;
    // SAFETY: `state.overlay` is owned by this UI thread.
    unsafe {
        let _ = SetWindowPos(state.overlay, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
        if let Some(above) = below {
            let _ = SetWindowPos(state.overlay, Some(above), 0, 0, 0, 0, flags);
        }
        if IsWindowVisible(state.overlay).as_bool() {
            MANAGER.with_borrow_mut(|mgr| {
                if let Some(slot) = mgr.overlays.get_mut(&target) {
                    slot.visible = true;
                }
            });
        }
    }
}

/// Releases and hides `target`'s live overlay as the genie strips take off
/// (the strips already have the traffic lights composited onto them).
pub fn hide_for_flight(target: isize) {
    let overlay = MANAGER.with_borrow_mut(|mgr| {
        let state = mgr.overlays.get_mut(&target)?;
        let had_pin = state.flight_pinned.take().is_some();
        if !state.visible && !had_pin {
            return None;
        }
        state.visible = false;
        state.minimizing_at = None;
        state.hovered = false;
        state.pressed = None;
        state.tracking_leave = false;
        Some(state.overlay)
    });
    if let Some(overlay) = overlay {
        debug_log(&format!(
            "hide_for_flight {target:#x}{}",
            since_minimize_click(target)
        ));
        hide_hwnd(overlay);
        restack_all();
    }
}

fn should_hide_minimizing(window_gone: bool, elapsed: Duration, flight_pinned: bool) -> bool {
    if flight_pinned {
        elapsed >= FLIGHT_PIN_TIMEOUT
    } else {
        // Never before the grace period (a flight may still pin the overlay),
        // and only once the window has really left the screen.
        window_gone && elapsed >= MINIMIZE_GRACE
    }
}

fn hold_color_sampling(duration: Duration) -> Instant {
    let until = Instant::now() + duration;
    MANAGER.with_borrow_mut(|mgr| {
        mgr.color_sample_hold_until = Some(match mgr.color_sample_hold_until {
            Some(existing) => existing.max(until),
            None => until,
        });
    });
    until
}

fn sampling_allowed_at(hold_until: Option<Instant>, now: Instant) -> bool {
    hold_until.is_none_or(|until| now >= until)
}

fn sampling_allowed() -> bool {
    let (hold_until, flights) =
        MANAGER.with_borrow(|mgr| (mgr.color_sample_hold_until, mgr.active_flights));
    flights == 0 && sampling_allowed_at(hold_until, Instant::now())
}

/// A genie flight (minimize or restore) starts: stop sampling screen colours
/// until it is completely gone. The fixed `COLOR_SAMPLE_COOLDOWN` was shorter
/// than a whole flight (capture + handover + flight + settle), so a window
/// uncovered underneath was sampled while the flying copy of the minimized
/// window was still on screen and took ITS colour.
pub fn begin_flight_hold() {
    MANAGER.with_borrow_mut(|mgr| {
        mgr.active_flights = mgr.active_flights.saturating_add(1);
    });
}

/// The flight is gone. Re-verify every visible overlay's colour shortly after,
/// once the screen shows only real windows again.
pub fn end_flight_hold() {
    let until = Instant::now() + Duration::from_millis(120);
    MANAGER.with_borrow_mut(|mgr| {
        mgr.active_flights = mgr.active_flights.saturating_sub(1);
        mgr.color_sample_hold_until = Some(match mgr.color_sample_hold_until {
            Some(existing) => existing.max(until),
            None => until,
        });
        if mgr.active_flights == 0 {
            for slot in mgr.overlays.values_mut() {
                if slot.visible && slot.resample_at.is_none() {
                    slot.resample_at = Some(until);
                }
            }
        }
    });
    request_fast_watchdog();
}

/// Puts every visible overlay back directly above its window.
/// Background windows run first so their overlays demote before the active
/// foreground window's overlay claims the top slot.
fn restack_all() {
    let Some(_guard) = enter_sync(false) else {
        return;
    };
    let (foreground, mut list): (isize, Vec<(isize, HWND)>) = MANAGER.with_borrow(|mgr| {
        let items = mgr
            .overlays
            .iter()
            .filter(|(_, state)| state.visible)
            .map(|(&target, state)| (target, state.overlay))
            .collect();
        (mgr.foreground, items)
    });
    list.sort_by_key(|&(target, _)| usize::from(target == foreground));
    for (target, overlay) in list {
        restack_overlay(HWND(target as *mut _), overlay);
    }
}

/// Called on `EVENT_OBJECT_REORDER` (top-level window Z-order changed) so
/// overlays stay pinned above their target even without a click or foreground
/// event (for example when minimizing a window reveals another one underneath).
pub fn on_zorder_change() {
    let should_run = MANAGER.with_borrow_mut(|mgr| {
        if !mgr.style.enabled {
            return None;
        }
        let now = Instant::now();
        if mgr.busy
            || mgr
                .last_reorder_restack
                .is_some_and(|last| now.duration_since(last) < REORDER_RESTACK_INTERVAL)
        {
            return Some(false);
        }
        mgr.last_reorder_restack = Some(now);
        Some(true)
    });
    match should_run {
        Some(true) => restack_all(),
        // Dropping the last event of a burst left the overlay under its
        // window until the next watchdog pass (up to 500 ms).
        Some(false) => schedule_trailing_restack(),
        None => {}
    }
}

/// One pending one-shot restack at a time.
fn schedule_trailing_restack() {
    if TRAILING_RESTACK.get() != 0 {
        return;
    }
    // SAFETY: A thread timer on the UI thread, killed by its own callback.
    let id = unsafe { SetTimer(None, 0, 20, Some(trailing_restack_proc)) };
    TRAILING_RESTACK.set(id);
}

unsafe extern "system" fn trailing_restack_proc(_: HWND, _: u32, id: usize, _: u32) {
    // SAFETY: Kills the timer that is calling us.
    unsafe {
        let _ = KillTimer(None, id);
    }
    TRAILING_RESTACK.set(0);
    restack_all();
}

fn restack_overlay(target: HWND, overlay: HWND) -> Option<ZOrderPlan> {
    if let Some(flight_overlay) = MANAGER.with_borrow(|mgr| {
        mgr.overlays
            .get(&(target.0 as isize))
            .and_then(|s| s.flight_pinned)
    }) && unsafe { IsWindow(Some(flight_overlay)).as_bool() }
    {
        let below = find_non_overlay_topmost_above(flight_overlay);
        let flags = SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE;
        // SAFETY: `overlay` is owned by this UI thread.
        unsafe {
            let _ = SetWindowPos(overlay, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
            if let Some(above) = below {
                let _ = SetWindowPos(overlay, Some(above), 0, 0, 0, 0, flags);
            }
        }
        return None;
    }
    diagnose_overlay(target, overlay, false);
    let plan = plan_zorder(target, overlay);
    if let Some(plan) = plan {
        apply_zorder_plan(target, overlay, plan);
    }
    diagnose_overlay(target, overlay, true);
    // SAFETY: Read-only visibility query on our own overlay HWND.
    if !unsafe { IsWindowVisible(overlay).as_bool() } {
        request_fast_watchdog();
    }
    plan
}

fn apply_zorder_plan(target: HWND, overlay: HWND, plan: ZOrderPlan) {
    let flags = SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE;
    match plan {
        ZOrderPlan::BelowSibling { prev, demote } => {
            // SAFETY: `overlay` is owned by this UI thread.
            unsafe {
                if demote {
                    let _ = SetWindowPos(overlay, Some(HWND_NOTOPMOST), 0, 0, 0, 0, flags);
                }
                if let Err(error) = SetWindowPos(overlay, Some(prev), 0, 0, 0, 0, flags) {
                    debug_log(&format!(
                        "restack BelowSibling failed for {:#x} below {prev:?} (demote={demote}): {error}",
                        target.0 as isize
                    ));
                }
            }
        }
        ZOrderPlan::TopOfNormalBand { below_topmost } => {
            // First try keeping the overlay non-topmost at HWND_TOP.
            // SAFETY: `overlay` is owned by this UI thread.
            let top_result = unsafe { SetWindowPos(overlay, Some(HWND_TOP), 0, 0, 0, 0, flags) };
            if let Err(error) = top_result {
                debug_log(&format!(
                    "restack HWND_TOP failed for {:#x}: {error}",
                    target.0 as isize
                ));
            }
            // Windows 11 ignores `SetWindowPos(overlay, HWND_TOP, ..., SWP_NOACTIVATE)`
            // when placing an unowned overlay above the active foreground window
            // (so the foreground window lost its traffic lights while covered windows
            // below it kept theirs). If the overlay is still not directly above
            // `target`, pin it at the bottom of the topmost band: strictly above
            // `target` and strictly below the dock, menu bar, menus and Alt+Tab.
            if plan_zorder(target, overlay).is_some() {
                // SAFETY: `overlay` is owned by this UI thread.
                unsafe {
                    if let Err(error) = SetWindowPos(overlay, Some(HWND_TOPMOST), 0, 0, 0, 0, flags)
                    {
                        debug_log(&format!(
                            "promote HWND_TOPMOST failed for {:#x}: {error}",
                            target.0 as isize
                        ));
                    }
                    if let Some(above) = below_topmost
                        && let Err(error) = SetWindowPos(overlay, Some(above), 0, 0, 0, 0, flags)
                    {
                        debug_log(&format!(
                            "pin below topmost {above:?} failed for {:#x}: {error}",
                            target.0 as isize
                        ));
                    }
                }
                if plan_zorder(target, overlay).is_some() {
                    debug_log(&format!(
                        "promote FAILED {:#x} (below={below_topmost:?})",
                        target.0 as isize
                    ));
                }
            }
        }
        ZOrderPlan::Topmost { prev } => {
            let after = prev.unwrap_or(HWND_TOPMOST);
            // SAFETY: `overlay` is owned by this UI thread.
            if let Err(error) = unsafe { SetWindowPos(overlay, Some(after), 0, 0, 0, 0, flags) } {
                debug_log(&format!(
                    "restack Topmost failed for {:#x} below {after:?}: {error}",
                    target.0 as isize
                ));
            }
        }
    }
}

/// Changes the watchdog's period in place (a thread timer with the same id is
/// replaced, not duplicated).
fn set_watchdog_interval(ms: u32) {
    let (timer, current) = MANAGER.with_borrow(|mgr| (mgr.timer, mgr.watchdog_ms));
    if timer == 0 || current == ms {
        return;
    }
    // SAFETY: Replaces the thread timer started by `start_watchdog`.
    let id = unsafe { SetTimer(None, timer, ms, Some(watchdog_proc)) };
    if id != 0 {
        MANAGER.with_borrow_mut(|mgr| {
            mgr.timer = id;
            mgr.watchdog_ms = ms;
        });
    }
}

/// Runs the watchdog fast for a short while: something just changed that the
/// overlays must catch up with quickly (a restored window, a first sample).
fn request_fast_watchdog() {
    let until = Instant::now() + FAST_WINDOW;
    MANAGER.with_borrow_mut(|mgr| mgr.fast_until = Some(until));
    set_watchdog_interval(FAST_WATCHDOG_MS);
}

/// Back to the normal cadence once the fast window is over.
fn relax_watchdog_if_due() {
    let due = MANAGER.with_borrow(|mgr| mgr.fast_until.is_some_and(|until| Instant::now() >= until));
    if due {
        MANAGER.with_borrow_mut(|mgr| mgr.fast_until = None);
        set_watchdog_interval(WATCHDOG_MS);
    }
}

fn stop_watchdog() {
    remove_mouse_hook();
    let click = MANAGER.with_borrow_mut(|mgr| {
        mgr.buttons_down = false;
        mgr.burst_until = None;
        std::mem::take(&mut mgr.click_timer)
    });
    if click != 0 {
        // SAFETY: Kills the thread timer started by `start_watchdog`.
        unsafe {
            let _ = KillTimer(None, click);
        }
    }
    let id = MANAGER.with_borrow_mut(|mgr| {
        mgr.watchdog_ms = 0;
        mgr.fast_until = None;
        std::mem::take(&mut mgr.timer)
    });
    if id != 0 {
        // SAFETY: Kills the thread timer started by `start_watchdog`.
        unsafe {
            let _ = KillTimer(None, id);
        }
    }
}

unsafe extern "system" fn watchdog_proc(_: HWND, _: u32, _: usize, _: u32) {
    reconcile(&[]);
}

/// One reconciliation pass. `tracked` is the dock's own window list (empty
/// when the watchdog calls this): overlays follow that list *plus* every
/// other top-level window that has the standard caption buttons, so dialogs,
/// untitled windows and apps the dock cannot identify get them too.
fn reconcile(tracked: &[(isize, bool)]) {
    let Some(_guard) = enter_sync(true) else {
        return;
    };
    let (enabled, style, check_desktops) = MANAGER.with_borrow_mut(|mgr| {
        let check = std::mem::take(&mut mgr.desktop_dirty);
        (mgr.style.enabled, mgr.style, check)
    });
    if !enabled {
        stop();
        return;
    }

    let front = tracker::foreground_window();
    MANAGER.with_borrow_mut(|mgr| mgr.foreground = front);

    let discovered = discover_windows();
    let mut present: HashSet<isize> = tracked.iter().map(|(hwnd, _)| *hwnd).collect();
    present.extend(discovered.iter().copied());

    let (stale, to_hide): (Vec<HWND>, Vec<HWND>) = MANAGER.with_borrow_mut(|mgr| {
        let mut dead: Vec<isize> = Vec::new();
        let mut to_hide: Vec<HWND> = Vec::new();
        for (&target, state) in mgr.overlays.iter_mut() {
            if !is_live_window(target) {
                dead.push(target);
            } else if present.contains(&target) || is_minimized(target) {
                // A minimized window keeps its (hidden) overlay: destroying it
                // lost the sampled colours, and the lights came back late and
                // sometimes in a fallback colour when the window was restored.
                state.missed_syncs = 0;
            } else {
                match eligibility(target, true) {
                    Eligibility::Yes | Eligibility::Transient(_) => {
                        // Live window the enumeration briefly skipped (Chromium
                        // frames, WinUI transitions): keep its overlay alive.
                        state.missed_syncs = 0;
                    }
                    Eligibility::No(reason) => {
                        // Not listed this pass: give it a short grace period
                        // instead of destroying (and re-creating) the overlay.
                        state.missed_syncs = state.missed_syncs.saturating_add(1);
                        if state.missed_syncs >= MAX_MISSED_SYNCS {
                            dead.push(target);
                        } else if state.visible {
                            debug_log(&format!(
                                "hidden by reconcile ({reason}) {target:#x}"
                            ));
                            state.visible = false;
                            state.hovered = false;
                            state.pressed = None;
                            state.tracking_leave = false;
                            to_hide.push(state.overlay);
                        }
                    }
                }
            }
        }
        mgr.rejected.retain(|&hwnd, _| present.contains(&hwnd));
        let mut destroyed = Vec::with_capacity(dead.len());
        for target in dead {
            if let Some(state) = mgr.overlays.remove(&target) {
                mgr.by_overlay.remove(&(state.overlay.0 as isize));
                mgr.row_colors.remove(&target);
                destroyed.push(state.overlay);
            }
        }
        (destroyed, to_hide)
    });
    // Win32 calls happen outside the RefCell borrow: hiding/destroying a window
    // that owns mouse capture synchronously re-enters `overlay_wndproc`.
    for hwnd in to_hide {
        hide_hwnd(hwnd);
    }
    for hwnd in stale {
        destroy_hwnd(hwnd);
    }

    relax_watchdog_if_due();
    let from_dock = !tracked.is_empty();
    let mut seen: HashSet<isize> = HashSet::new();
    for &(hwnd, minimized) in tracked {
        seen.insert(hwnd);
        visit_window(hwnd, minimized, front, style, true, from_dock, check_desktops);
    }
    for hwnd in discovered {
        if seen.insert(hwnd) {
            visit_window(hwnd, false, front, style, false, from_dock, check_desktops);
        }
    }
    // Overlays whose window the scan did not list still need their cheap
    // per-tick checks (position, stacking, colour).
    let extra: Vec<isize> = MANAGER.with_borrow(|mgr| {
        mgr.overlays
            .keys()
            .copied()
            .filter(|hwnd| !seen.contains(hwnd))
            .collect()
    });
    for hwnd in extra {
        if is_live_window(hwnd) && !is_minimized(hwnd) {
            visit_window(hwnd, false, front, style, false, from_dock, check_desktops);
        }
    }
}

/// Brings one window's overlay up to date.
///
/// `listed` windows (the dock's own list) are always evaluated in full, as
/// before. Windows only the watchdog found are skipped for a moment after a
/// refusal, so a window that can never carry traffic lights costs nothing.
/// An existing, unchanged overlay only gets the cheap checks.
fn visit_window(
    hwnd: isize,
    minimized: bool,
    front: isize,
    style: Style,
    listed: bool,
    from_dock: bool,
    check_desktops: bool,
) {
    let (has_overlay, recently_rejected) = MANAGER.with_borrow(|mgr| {
        (
            mgr.overlays.contains_key(&hwnd),
            mgr.rejected
                .get(&hwnd)
                .is_some_and(|at| at.elapsed() < REJECT_TTL),
        )
    });
    if !has_overlay && !listed && recently_rejected {
        return;
    }
    let active = hwnd == front;
    // The dock's list changes when something happened: measure in full then.
    // The watchdog only re-measures a window that actually moved or resized.
    if has_overlay && !from_dock && quick_check(hwnd, minimized, active, style, check_desktops) {
        return;
    }
    sync_target(hwnd, minimized, active, style, has_overlay, check_desktops);
    if !has_overlay && !listed {
        let created = MANAGER.with_borrow(|mgr| mgr.overlays.contains_key(&hwnd));
        if !created {
            MANAGER.with_borrow_mut(|mgr| {
                mgr.rejected.insert(hwnd, Instant::now());
            });
        }
    }
}

/// The cheap per-tick checks for an overlay that is showing and whose window
/// has not moved. Returns `false` when a full `sync_target` is needed instead.
fn quick_check(
    target: isize,
    minimized: bool,
    active: bool,
    style: Style,
    check_desktops: bool,
) -> bool {
    if minimized {
        return false;
    }
    let Some(mut state) = MANAGER.with_borrow(|mgr| mgr.overlays.get(&target).copied()) else {
        return false;
    };
    if !state.visible || state.active != active {
        // Not showing or active state changed: the full path is needed.
        return false;
    }
    let Some(frame) = tracker::visible_rect(target) else {
        return false;
    };
    if !same_rect(frame, state.frame) || !matches!(eligibility(target, true), Eligibility::Yes) {
        return false;
    }
    if probe_retry_due(target, state.maximized, state.scale) {
        // Never measured by hit-test: the full path asks the window again.
        return false;
    }
    // SAFETY: Read-only visibility query on an overlay owned by this thread.
    if !unsafe { IsWindowVisible(state.overlay).as_bool() } {
        // Something hid it behind our back: the full path shows it again.
        return false;
    }
    follow_virtual_desktop_if_due(target, state.overlay, check_desktops);
    restack_overlay(HWND(target as *mut _), state.overlay);
    if !state.bg_sampled {
        let now = Instant::now();
        let retry_due = sampling_allowed()
            && state
                .last_sample_try
                .is_none_or(|last| now.duration_since(last) >= UNSAMPLE_RETRY_INTERVAL);
        if retry_due {
            state.last_sample_try = Some(now);
            let (sampled, live, profile) = sample_caption_bg_with_profile(target, state.rect, false);
            let (next, next_live) = resolve_bg(state.bg_color, state.bg_sampled, sampled, live);
            let accept_profile = live && next == sampled;
            let changed = next != state.bg_color || (accept_profile && profile.is_some());
            state.bg_color = next;
            state.bg_sampled = next_live;
            if next_live {
                state.bg_cache[bg_slot(state.active)] = Some(next);
            }
            MANAGER.with_borrow_mut(|mgr| {
                if let Some(slot) = mgr.overlays.get_mut(&target) {
                    slot.bg_color = state.bg_color;
                    slot.bg_sampled = state.bg_sampled;
                    slot.bg_cache = state.bg_cache;
                    slot.last_sample_try = state.last_sample_try;
                }
                if accept_profile && let Some(rows) = profile {
                    mgr.row_colors.insert(target, rows);
                }
            });
            if changed {
                render_overlay(&state, style);
            }
        }
    }
    run_due_resample(target, style);
    true
}

fn same_rect(a: RECT, b: RECT) -> bool {
    a.left == b.left && a.top == b.top && a.right == b.right && a.bottom == b.bottom
}

/// Index into `OverlayState::bg_cache`.
fn bg_slot(active: bool) -> usize {
    usize::from(active)
}

/// Takes the verifying caption sample that a state change scheduled, once
/// DWM's active/inactive fade is over.
fn run_due_resample(target: isize, style: Style) {
    let Some(mut state) = MANAGER.with_borrow(|mgr| mgr.overlays.get(&target).copied()) else {
        return;
    };
    let Some(due) = state.resample_at else {
        return;
    };
    if Instant::now() < due || !state.visible || !sampling_allowed() {
        return;
    }
    // A window behind the front one already has its inactive colour stored.
    // Copying the screen to confirm it costs 30-80 ms of the UI thread, and
    // the log showed it repeating every ~200 ms for such a window, which
    // delayed every overlay (stale frames, native buttons showing).
    if !state.active && state.bg_sampled && state.bg_cache[bg_slot(false)].is_some() {
        MANAGER.with_borrow_mut(|mgr| {
            if let Some(slot) = mgr.overlays.get_mut(&target) {
                slot.resample_at = None;
            }
        });
        return;
    }
    let _slow = SlowGuard::new("SLOW resample", target, 20);
    // The colour belongs to the state the overlay is in. If focus has moved on
    // and the state update has not run yet, this sample would read the other
    // state's colour and store it under the wrong one.
    let is_front = tracker::foreground_window() == target;
    if state.active != is_front {
        return;
    }
    let (sampled, live, profile) = sample_caption_bg_with_profile(target, state.rect, false);
    // A big jump away from a colour that is already live is believed only when
    // a second sample agrees: one caught a hover, a tab drag or a fade, and
    // painted a wrong colour for a moment.
    let big_jump = live
        && state.bg_sampled
        && color_distance(state.bg_color, sampled) >= BIG_BG_JUMP;
    let confirmed = PENDING_BG.with_borrow_mut(|pending| {
        if !big_jump {
            pending.remove(&target);
            return true;
        }
        match pending.get(&target) {
            Some(&seen) if color_distance(seen, sampled) < BG_HYSTERESIS => {
                pending.remove(&target);
                true
            }
            _ => {
                pending.insert(target, sampled);
                false
            }
        }
    });
    if !confirmed {
        lag_log(
            "BG",
            target,
            &format!(
                "resample: big jump {:?} -> {sampled:?} held until a second sample agrees (active={})",
                state.bg_color, state.active
            ),
        );
        MANAGER.with_borrow_mut(|mgr| {
            if let Some(slot) = mgr.overlays.get_mut(&target) {
                slot.resample_at = Some(Instant::now() + Duration::from_millis(120));
            }
        });
        return;
    }
    let (next, next_live) = resolve_bg(state.bg_color, state.bg_sampled, sampled, live);
    let accept_profile = live && next == sampled;
    // Only a real difference counts as a change. Counting "a profile was
    // sampled" as one re-armed this resample forever: a screen copy and a
    // repaint every ~350 ms, which is what made the colour wander with the
    // mouse and clicks.
    let colour_changed = next != state.bg_color;
    let profile_changed = accept_profile
        && profile.as_ref().is_some_and(|rows| {
            MANAGER.with_borrow(|mgr| mgr.row_colors.get(&target) != Some(rows))
        });
    let changed = colour_changed || profile_changed;
    if colour_changed {
        lag_log(
            "BG",
            target,
            &format!(
                "resample applied {:?} -> {next:?} (active={}, live={live})",
                state.bg_color, state.active
            ),
        );
    }
    // A sample that could not be taken (pointer near the strip, strip
    // covered) is simply tried again a little later.
    let next_resample = if !live {
        // Each try is a screen copy (30-80 ms): not every 250 ms. Moving or
        // re-activating the window schedules a sample again anyway.
        Some(Instant::now() + Duration::from_millis(1500))
    } else if colour_changed {
        Some(Instant::now() + RESAMPLE_DELAY + Duration::from_millis(70))
    } else {
        None
    };
    state.bg_color = next;
    state.bg_sampled = next_live;
    if next_live {
        state.bg_cache[bg_slot(state.active)] = Some(next);
    }
    MANAGER.with_borrow_mut(|mgr| {
        if let Some(slot) = mgr.overlays.get_mut(&target) {
            slot.bg_color = state.bg_color;
            slot.bg_sampled = state.bg_sampled;
            slot.bg_cache = state.bg_cache;
            // A colour that just changed is confirmed once more; it stops
            // as soon as two samples in a row agree.
            slot.resample_at = next_resample;
        }
        if accept_profile && let Some(rows) = profile {
            mgr.row_colors.insert(target, rows);
        }
    });
    if changed {
        render_overlay(&state, style);
    }
}

/// Top-level windows that can carry traffic lights, whether or not the dock
/// lists them. Only the cheap checks happen here; `eligibility` does
/// the rest when an overlay is first made.
fn discover_windows() -> Vec<isize> {
    unsafe extern "system" fn collect(hwnd: HWND, list: LPARAM) -> BOOL {
        // SAFETY: `list` points to the Vec owned by `discover_windows`, alive
        // for the whole synchronous enumeration.
        let found = unsafe { &mut *(list.0 as *mut Vec<isize>) };
        if has_caption_button_group(hwnd) {
            found.push(hwnd.0 as isize);
        }
        true.into()
    }
    let mut found: Vec<isize> = Vec::new();
    // SAFETY: The Vec pointer stays valid until `EnumWindows` returns.
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM(&raw mut found as isize));
    }
    found
}

/// A visible top-level window with a system menu and a minimize or maximize
/// box: the standard three-button group. Dialogs with only a close button are
/// left alone, since the overlay always draws all three buttons.
fn has_caption_button_group(hwnd: HWND) -> bool {
    // SAFETY: Read-only window queries.
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return false;
        }
        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if style & WS_CHILD.0 != 0 || ex_style & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) != 0 {
            return false;
        }
        style & WS_SYSMENU.0 != 0 && style & (WS_MINIMIZEBOX.0 | WS_MAXIMIZEBOX.0) != 0
    }
}

/// Runs `follow_virtual_desktop` only when forced (new/restored overlay,
/// cloak/uncloak event) or after `DESKTOP_CHECK_INTERVAL`, avoiding hot-path
/// COM STA message pumping inside `sync_target` and `quick_check`.
fn follow_virtual_desktop_if_due(target: isize, overlay: HWND, force: bool) {
    let now = Instant::now();
    let due = force
        || MANAGER.with_borrow(|mgr| {
            mgr.overlays
                .get(&target)
                .and_then(|s| s.last_desktop_check)
                .is_none_or(|last| now.duration_since(last) >= DESKTOP_CHECK_INTERVAL)
        });
    if !due {
        return;
    }
    MANAGER.with_borrow_mut(|mgr| {
        if let Some(slot) = mgr.overlays.get_mut(&target) {
            slot.last_desktop_check = Some(now);
        }
    });
    follow_virtual_desktop(HWND(target as *mut _), overlay);
}

/// Moves the overlay to the virtual desktop its window is on. An overlay is
/// created on whichever desktop was current, so without this it stayed
/// behind when its window was moved to, or shown on, another desktop: the
/// lights vanished for no visible reason.
fn follow_virtual_desktop(target: HWND, overlay: HWND) {
    let (manager, failed) = MANAGER.with_borrow(|mgr| (mgr.desktops.clone(), mgr.desktops_failed));
    let manager = match manager {
        Some(manager) => manager,
        None if failed => return,
        None => {
            // SAFETY: COM is initialised for this (the UI) thread; a thread
            // that already did so with another model just reports it.
            let created = unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                CoCreateInstance::<_, IVirtualDesktopManager>(
                    &VirtualDesktopManager,
                    None::<&windows::core::IUnknown>,
                    CLSCTX_ALL,
                )
            };
            match created {
                Ok(manager) => {
                    MANAGER.with_borrow_mut(|mgr| mgr.desktops = Some(manager.clone()));
                    manager
                }
                Err(_) => {
                    MANAGER.with_borrow_mut(|mgr| mgr.desktops_failed = true);
                    return;
                }
            }
        }
    };
    // SAFETY: Both handles are windows; the service only reads or moves them.
    unsafe {
        let Ok(wanted) = manager.GetWindowDesktopId(target) else {
            return;
        };
        if manager
            .GetWindowDesktopId(overlay)
            .is_ok_and(|current| current == wanted)
        {
            return;
        }
        let _ = manager.MoveWindowToDesktop(overlay, &wanted);
    }
}

/// Called immediately when a top-level window is shown, created, or uncloaked
/// so its traffic lights cover the native buttons without waiting for the next
/// watchdog tick.
pub fn on_window_shown(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    let Some(_guard) = enter_sync(true) else {
        return;
    };
    let (enabled, style, foreground, has_overlay) = MANAGER.with_borrow(|mgr| {
        (
            mgr.style.enabled,
            mgr.style,
            mgr.foreground,
            mgr.overlays.contains_key(&hwnd),
        )
    });
    if !enabled {
        return;
    }
    if !has_overlay && !has_caption_button_group(HWND(hwnd as *mut _)) {
        return;
    }
    if has_overlay {
        MANAGER.with_borrow_mut(|mgr| {
            if let Some(slot) = mgr.overlays.get_mut(&hwnd) {
                slot.minimizing_at = None;
                slot.flight_pinned = None;
            }
        });
    }
    let active = hwnd == foreground || hwnd == tracker::foreground_window();
    sync_target(hwnd, false, active, style, has_overlay, true);
    request_fast_watchdog();
}

/// Called when the foreground window changes so active/inactive tint and
/// Z-ordering update immediately.
pub fn on_foreground_changed(foreground: isize) {
    let Some(_guard) = enter_sync(true) else {
        MANAGER.with_borrow_mut(|mgr| mgr.foreground = foreground);
        return;
    };
    let (enabled, style, mut targets, has_front) = MANAGER.with_borrow_mut(|mgr| {
        mgr.foreground = foreground;
        if !mgr.style.enabled {
            return (false, mgr.style, Vec::new(), false);
        }
        let has_front = mgr.overlays.contains_key(&foreground);
        let targets: Vec<isize> = mgr.overlays.keys().copied().collect();
        (true, mgr.style, targets, has_front)
    });
    if !enabled {
        return;
    }
    // Update background windows first and bring the active window's overlay
    // into place last so Z-order settles cleanly with no flicker.
    targets.sort_by_key(|&hwnd| usize::from(hwnd == foreground));
    for target in targets {
        update_target_state(target, target == foreground, style);
    }
    // If a brand-new window became foreground before the watchdog discovered it,
    // create and show its overlay immediately so native buttons don't flash.
    if !has_front && foreground != 0 && has_caption_button_group(HWND(foreground as *mut _)) {
        sync_target(foreground, false, true, style, false, true);
        request_fast_watchdog();
    }
}

/// Fast path for `EVENT_OBJECT_LOCATIONCHANGE` and `EVENT_SYSTEM_MOVESIZEEND`.
pub fn on_location_change(hwnd: isize) {
    let Some(_guard) = enter_sync(true) else {
        return;
    };
    let entry = MANAGER.with_borrow(|mgr| {
        if !mgr.style.enabled {
            return None;
        }
        let state = *mgr.overlays.get(&hwnd)?;
        Some((state, mgr.style, mgr.foreground))
    });
    let Some((state, style, foreground)) = entry else {
        return;
    };
    let active = hwnd == foreground;
    if state.flight_pinned.is_some() {
        restack_overlay(HWND(hwnd as *mut _), state.overlay);
        return;
    }
    // Many `EVENT_OBJECT_LOCATIONCHANGE` notifications fire without the frame
    // moving (tabs, animations, focus). Only re-measure when the frame moved.
    if state.visible
        && state.active == active
        && unsafe { IsWindowVisible(state.overlay).as_bool() }
        && tracker::visible_rect(hwnd).is_some_and(|frame| same_rect(frame, state.frame))
    {
        restack_overlay(HWND(hwnd as *mut _), state.overlay);
        return;
    }
    sync_target(hwnd, false, active, style, true, false);
}

fn is_minimized(hwnd: isize) -> bool {
    // SAFETY: Read-only window state query.
    unsafe { IsIconic(HWND(hwnd as *mut _)).as_bool() }
}

/// A window was restored from minimized: bring its overlay back now and keep
/// checking quickly while the restore animation settles.
pub fn on_minimize_end(hwnd: isize) {
    let hold_until = hold_color_sampling(COLOR_SAMPLE_COOLDOWN);
    let Some(_guard) = enter_sync(true) else {
        request_fast_watchdog();
        return;
    };
    let (tracked, style, foreground, has_overlay) = MANAGER.with_borrow_mut(|mgr| {
        if let Some(slot) = mgr.overlays.get_mut(&hwnd) {
            slot.minimizing_at = None;
            slot.flight_pinned = None;
            slot.ineligible_syncs = 0;
            slot.resample_at = Some(hold_until);
        }
        (
            mgr.style.enabled,
            mgr.style,
            mgr.foreground,
            mgr.overlays.contains_key(&hwnd),
        )
    });
    if !tracked {
        return;
    }
    request_fast_watchdog();
    sync_target(hwnd, false, hwnd == foreground, style, has_overlay, true);
}

/// Keeps the overlay covering the native buttons until the minimizing window
/// actually becomes iconic/hidden/cloaked (or `MINIMIZE_HIDE_TIMEOUT` elapses),
/// and pauses live colour sampling so a fading light window cannot bleed into
/// a dark window uncovered underneath.
pub fn on_minimize_start(hwnd: isize) {
    let hold_until = hold_color_sampling(COLOR_SAMPLE_COOLDOWN);
    let target_hwnd = HWND(hwnd as *mut _);
    // SAFETY: Read-only window state queries.
    let already_gone = unsafe {
        !IsWindow(Some(target_hwnd)).as_bool()
            || IsIconic(target_hwnd).as_bool()
            || !IsWindowVisible(target_hwnd).as_bool()
            || is_cloaked(target_hwnd)
    };
    debug_log(&format!(
        "minimize start {hwnd:#x} (gone={already_gone}){}",
        since_minimize_click(hwnd)
    ));
    let overlay_to_hide = MANAGER.with_borrow_mut(|mgr| {
        for (&other, slot) in mgr.overlays.iter_mut() {
            if other != hwnd && slot.visible {
                slot.resample_at = Some(hold_until);
            }
        }
        let state = mgr.overlays.get_mut(&hwnd)?;
        if !state.visible {
            return None;
        }
        // Even when the window is already iconic the overlay is NOT hidden
        // here: the dock starts the genie flight right after this call, and a
        // flight needs the live overlay still up so it can pin it above the
        // stand-in. `click_proc` hides it on its next tick (20 ms) unless a
        // flight pinned it meanwhile.
        let _ = already_gone;
        state.minimizing_at = Some(Instant::now());
        None
    });
    if let Some(overlay) = overlay_to_hide {
        hide_hwnd(overlay);
        restack_all();
    } else if let Some(overlay) = MANAGER.with_borrow(|mgr| {
        mgr.overlays
            .get(&hwnd)
            .filter(|s| s.visible)
            .map(|s| s.overlay)
    }) {
        // Keep the overlay glued directly above the target right up until it
        // leaves the screen so native caption buttons don't flash.
        let _ = restack_overlay(target_hwnd, overlay);
    }
    request_fast_watchdog();
}

/// Immediately destroys the overlay for a closed window.
pub fn on_window_destroyed(hwnd: isize) {
    PROBE_CACHE.with_borrow_mut(|cache| cache.retain(|key, _| key.0 != hwnd));
    PROBE_AT.with_borrow_mut(|at| at.retain(|key, _| key.0 != hwnd));
    PROBE_FAILED.with_borrow_mut(|failed| failed.retain(|key, _| key.0 != hwnd));
    GEOM_CACHE.with_borrow_mut(|cache| cache.retain(|key, _| key.0 != hwnd));
    PENDING_BG.with_borrow_mut(|pending| {
        pending.remove(&hwnd);
    });
    PROBE_TRIES.with_borrow_mut(|tries| tries.retain(|key, _| key.0 != hwnd));
    LAST_SAMPLE.with_borrow_mut(|last| {
        last.remove(&hwnd);
    });
    let overlay = MANAGER.with_borrow_mut(|mgr| {
        mgr.row_colors.remove(&hwnd);
        let state = mgr.overlays.remove(&hwnd)?;
        mgr.by_overlay.remove(&(state.overlay.0 as isize));
        Some(state.overlay)
    });
    if let Some(overlay) = overlay {
        destroy_hwnd(overlay);
    }
}

/// Re-samples the live titlebar color after a window's title or tab changes.
pub fn on_window_redraw(hwnd: isize) {
    if !sampling_allowed() {
        return;
    }
    let Some(_guard) = enter_sync(false) else {
        return;
    };
    let entry = MANAGER.with_borrow(|mgr| {
        if !mgr.style.enabled {
            return None;
        }
        let state = *mgr.overlays.get(&hwnd)?;
        state.visible.then_some((state, mgr.style))
    });
    let Some((mut state, style)) = entry else {
        return;
    };
    let (sampled_bg, sampled_now, profile) = sample_caption_bg_with_profile(hwnd, state.rect, false);
    let (next_bg, sampled_live) =
        resolve_bg(state.bg_color, state.bg_sampled, sampled_bg, sampled_now);
    let accept_profile = sampled_now && next_bg == sampled_bg;
    if next_bg != state.bg_color || state.bg_sampled != sampled_live || (accept_profile && profile.is_some()) {
        let color_changed = next_bg != state.bg_color || (accept_profile && profile.is_some());
        state.bg_color = next_bg;
        state.bg_sampled = sampled_live;
        if sampled_live {
            state.bg_cache[bg_slot(state.active)] = Some(next_bg);
        }
        MANAGER.with_borrow_mut(|mgr| {
            if let Some(slot) = mgr.overlays.get_mut(&hwnd) {
                slot.bg_color = next_bg;
                slot.bg_sampled = sampled_live;
                slot.bg_cache = state.bg_cache;
            }
            if accept_profile && let Some(rows) = profile {
                mgr.row_colors.insert(hwnd, rows);
            }
        });
        if color_changed {
            render_overlay(&state, style);
        }
    }
}

/// Invalidates cached titlebar colors and refreshes all visible overlays
/// after a theme, accent color, display, or DPI change.
pub fn on_theme_changed() {
    let (enabled, style, targets) = MANAGER.with_borrow_mut(|mgr| {
        if !mgr.style.enabled {
            return (false, mgr.style, Vec::new());
        }
        mgr.row_colors.clear();
        for state in mgr.overlays.values_mut() {
            state.bg_sampled = false;
            state.bg_cache = [None, None];
            state.resample_at = None;
            state.last_sample_try = None;
        }
        let targets: Vec<isize> = mgr.overlays.keys().copied().collect();
        (true, mgr.style, targets)
    });
    if !enabled {
        return;
    }
    let foreground = MANAGER.with_borrow(|mgr| mgr.foreground);
    let Some(_guard) = enter_sync(true) else {
        return;
    };
    for target in targets {
        sync_target(target, false, target == foreground, style, true, false);
    }
}

/// Destroys every overlay window cleanly (called on dock exit or disable).
pub fn stop() {
    stop_watchdog();
    let hwnds: Vec<HWND> = MANAGER.with_borrow_mut(|mgr| {
        mgr.by_overlay.clear();
        mgr.row_colors.clear();
        mgr.rejected.clear();
        mgr.desktop_dirty = false;
        mgr.pending_reconcile = false;
        mgr.color_sample_hold_until = None;
        mgr.active_flights = 0;
        mgr.overlays.drain().map(|(_, s)| s.overlay).collect()
    });
    for hwnd in hwnds {
        destroy_hwnd(hwnd);
    }
}

fn sync_target(
    target: isize,
    minimized: bool,
    active: bool,
    style: Style,
    fast_path: bool,
    force_desktop_check: bool,
) {
    let _slow = SlowGuard::new("SLOW sync_target", target, 16);
    // A minimize flight owns this overlay until `hide_for_flight` / `Flight::drop`:
    // the dock's own window list already reports the window as minimized and
    // the window is cloaked/not visible, and either would make this pass hide
    // the overlay (and drop its pin) while the stand-in thumbnail, with the
    // native caption buttons, is still on screen. This is what made large
    // (maximized) windows flash the native buttons on minimize.
    // The same holds for the first moments after the yellow button was
    // pressed or a minimize started: the flight has not pinned the overlay
    // yet, but hiding it now would expose the native buttons.
    if MANAGER.with_borrow(|mgr| {
        mgr.overlays.get(&target).is_some_and(|s| {
            s.flight_pinned.is_some()
                || s.minimizing_at
                    .is_some_and(|at| at.elapsed() < MINIMIZE_HIDE_TIMEOUT)
        })
    }) {
        return;
    }
    // Don't carry a restored height into maximized mode (or vice versa), or
    // the old caption height biases the new layout measurement.
    let target_hwnd_pre = HWND(target as *mut _);
    // SAFETY: Read-only maximize query.
    let target_zoomed = unsafe { IsZoomed(target_hwnd_pre).as_bool() };
    let target_scale = window_scale(target_hwnd_pre).max(0.5);
    let prev_height = MANAGER.with_borrow(|mgr| {
        mgr.overlays
            .get(&target)
            .filter(|s| s.maximized == target_zoomed && (s.scale - target_scale).abs() <= 0.01)
            .map(|s| s.rect.bottom - s.rect.top)
            .filter(|&h| h > 0)
    });
    let geometry = if minimized {
        GeometryOutcome::Unsupported("minimized")
    } else {
        match eligibility(target, fast_path) {
            Eligibility::Yes => {
                MANAGER.with_borrow_mut(|mgr| {
                    if let Some(slot) = mgr.overlays.get_mut(&target) {
                        slot.ineligible_syncs = 0;
                    }
                });
                compute_geometry(target, prev_height)
            }
            Eligibility::Transient(reason) => {
                let hide = MANAGER.with_borrow_mut(|mgr| {
                    let Some(slot) = mgr.overlays.get_mut(&target) else {
                        return true;
                    };
                    slot.ineligible_syncs = slot.ineligible_syncs.saturating_add(1);
                    should_hide_for_eligibility(
                        slot.visible,
                        true,
                        slot.ineligible_syncs,
                    )
                });
                if !hide {
                    return;
                }
                GeometryOutcome::Unsupported(reason)
            }
            Eligibility::No(reason) => GeometryOutcome::Unsupported(reason),
        }
    };

    let geom = match geometry {
        GeometryOutcome::Ready(geom) => geom,
        // Transient measurement failure: keep whatever is on screen.
        GeometryOutcome::Transient => {
            if !MANAGER.with_borrow(|mgr| mgr.overlays.get(&target).is_some_and(|s| s.visible)) {
                debug_log(&format!("geometry transient, overlay not shown for {target:#x}"));
            }
            return;
        }
        GeometryOutcome::Unsupported(reason) => {
            let overlay = MANAGER.with_borrow_mut(|mgr| {
                let state = mgr.overlays.get_mut(&target)?;
                if !state.visible {
                    return None;
                }
                state.visible = false;
                state.minimizing_at = None;
                state.flight_pinned = None;
                state.hovered = false;
                state.pressed = None;
                state.tracking_leave = false;
                Some(state.overlay)
            });
            if let Some(overlay) = overlay {
                debug_log(&format!(
                    "overlay hidden for {target:#x} (reason={reason})"
                ));
                hide_hwnd(overlay);
            }
            return;
        }
    };

    let existing = MANAGER.with_borrow(|mgr| mgr.overlays.get(&target).copied());
    let newly_created = existing.is_none();
    let mut state = match existing {
        Some(s) => s,
        None => {
            let Some(overlay) = create_overlay_window() else {
                debug_log(&format!("create_overlay_window failed for {target:#x}"));
                return;
            };
            debug_log(&format!("overlay created for {target:#x}"));
            let allow_live = sampling_allowed();
            let (initial_bg, sampled_live, initial_profile) = if allow_live {
                sample_caption_bg_with_profile(target, geom.rect, true)
            } else {
                (
                    dwm_caption_color(target).unwrap_or_else(|| fallback_caption_bg(target)),
                    false,
                    None,
                )
            };
            let created = OverlayState {
                overlay,
                target,
                rect: geom.rect,
                scale: geom.scale,
                maximized: geom.maximized,
                visible: false,
                active,
                bg_color: initial_bg,
                bg_sampled: sampled_live,
                hovered: false,
                pressed: None,
                tracking_leave: false,
                missed_syncs: 0,
                ineligible_syncs: 0,
                minimizing_at: None,
                flight_pinned: None,
                bg_cache: [None, None],
                resample_at: (!sampled_live).then(|| Instant::now() + RESAMPLE_DELAY),
                last_desktop_check: None,
                last_sample_try: allow_live.then(Instant::now),
                frame: geom.frame,
            };
            MANAGER.with_borrow_mut(|mgr| {
                mgr.by_overlay.insert(overlay.0 as isize, target);
                mgr.overlays.insert(target, created);
                if let Some(rows) = initial_profile {
                    mgr.row_colors.insert(target, rows);
                }
            });
            created
        }
    };

    let prev_size = (
        state.rect.right - state.rect.left,
        state.rect.bottom - state.rect.top,
    );
    let new_size = (geom.width(), geom.height());
    // A different frame colour can only come from a different scale or a
    // maximize/restore. Plain resizing used to re-sample on every step, and
    // whatever tabs or icons sat next to the buttons at that moment flipped
    // the "dominant" colour back and forth.
    let layout_changed =
        (state.scale - geom.scale).abs() > 0.01 || state.maximized != geom.maximized;
    let size_changed = prev_size != new_size || layout_changed;
    let pos_changed = state.rect.left != geom.rect.left || state.rect.top != geom.rect.top;
    let active_changed = state.active != active;
    // A maximize/restore or scale change keeps the caption colour. Sampling
    // right then both read the window mid-animation (wrong colours) and cost
    // 40-60 ms before the overlay moved, which showed the native buttons.
    // Keep the colour, move at once; the confirming sample is scheduled below.
    let mut need_sample = !state.bg_sampled;
    let mut color_changed = false;
    let bg_before = state.bg_color;
    // False while `bg_color` still belongs to the previous active/inactive
    // state: it must not be stored in the cache slot of the new state.
    let mut colour_matches_state = !active_changed;

    if active_changed {
        // Reuse what this window looked like in the new state; sampling now
        // would read the title bar in the middle of DWM's fade. The delayed
        // sample below confirms (or corrects) it afterwards.
        match state.bg_cache[bg_slot(active)] {
            Some(cached) => {
                colour_matches_state = true;
                state.bg_color = cached;
                state.bg_sampled = true;
                // The per-row profile belongs to the OTHER state's colour and
                // would be painted over `bg_color`.
                MANAGER.with_borrow_mut(|mgr| {
                    mgr.row_colors.remove(&target);
                });
                color_changed = true;
            }
            // No colour known for the new state yet: keep the one on screen
            // (sampling now would read DWM's fade) and let the delayed sample
            // below fix it once, instead of flashing a wrong colour first.
            None => {}
        }
        state.resample_at = Some(Instant::now() + RESAMPLE_DELAY);
    }

    let can_sample = sampling_allowed();
    let mut new_profile: Option<Vec<[u8; 3]>> = None;
    if need_sample && can_sample {
        let (sampled_bg, sampled_now, profile) =
            sample_caption_bg_with_profile(target, geom.rect, !state.visible);
        // A failed or noisy sample must never overwrite a good live color.
        let (next_bg, sampled_live) =
            resolve_bg(state.bg_color, state.bg_sampled, sampled_bg, sampled_now);
        let accept_profile = sampled_now && next_bg == sampled_bg;
        color_changed |= next_bg != state.bg_color || (accept_profile && profile.is_some());
        state.bg_color = next_bg;
        state.bg_sampled = sampled_live;
        state.last_sample_try = Some(Instant::now());
        if sampled_now {
            colour_matches_state = true;
        }
        if accept_profile {
            new_profile = profile;
        }
    } else if need_sample && !state.bg_sampled {
        // While a minimize/restore animation is fading, use only this window's
        // own DWM/theme colour — never borrow another window's pixels.
        let fallback = dwm_caption_color(target).unwrap_or_else(|| fallback_caption_bg(target));
        color_changed |= fallback != state.bg_color;
        state.bg_color = fallback;
        state.resample_at = Some(Instant::now() + COLOR_SAMPLE_COOLDOWN);
    }
    if state.bg_sampled && colour_matches_state {
        state.bg_cache[bg_slot(active)] = Some(state.bg_color);
    }
    if color_changed && state.bg_color != bg_before {
        lag_log(
            "BG",
            target,
            &format!(
                "sync_target {bg_before:?} -> {:?} (active={active}, active_changed={active_changed}, layout_changed={layout_changed}, sampled={})",
                state.bg_color, state.bg_sampled
            ),
        );
    }
    // A sample taken while the window is being created, maximized or restored
    // can read the desktop / another window through DWM's animation (a dark
    // box on a light window). Such a "live" colour used to stay forever, so
    // every new or re-laid-out overlay confirms its colour once the window
    // has settled.
    if newly_created || layout_changed {
        let confirm_at = Instant::now() + RESAMPLE_DELAY + Duration::from_millis(120);
        state.resample_at = Some(state.resample_at.map_or(confirm_at, |t| t.max(confirm_at)));
    }

    // Trust the window, not our flag: if something hid the overlay, a flag
    // that still said "visible" meant it was never shown again.
    // SAFETY: Read-only visibility query on an overlay owned by this thread.
    let was_hwnd_visible = unsafe { IsWindowVisible(state.overlay).as_bool() };
    let was_visible = state.visible && was_hwnd_visible;
    let need_render = !was_visible || size_changed || active_changed || color_changed;

    state.rect = geom.rect;
    state.frame = geom.frame;
    state.scale = geom.scale;
    state.maximized = geom.maximized;
    state.active = active;
    if state.flight_pinned.is_none() {
        state.minimizing_at = None;
    }

    if !state.bg_sampled {
        request_fast_watchdog();
    }

    MANAGER.with_borrow_mut(|mgr| {
        if let Some(slot) = mgr.overlays.get_mut(&target) {
            slot.rect = state.rect;
            slot.frame = state.frame;
            slot.scale = state.scale;
            slot.maximized = state.maximized;
            slot.active = state.active;
            if slot.flight_pinned.is_none() {
                slot.minimizing_at = None;
            }
            slot.bg_color = state.bg_color;
            slot.bg_sampled = state.bg_sampled;
            slot.bg_cache = state.bg_cache;
            slot.resample_at = state.resample_at;
            slot.last_sample_try = state.last_sample_try;
        }
        if layout_changed {
            mgr.row_colors.remove(&target);
        }
        if let Some(rows) = new_profile {
            mgr.row_colors.insert(target, rows);
        }
    });

    let rendered_ok = if need_render {
        render_overlay(&state, style)
    } else {
        false
    };

    follow_virtual_desktop_if_due(target, state.overlay, newly_created || force_desktop_check);
    let target_hwnd = HWND(target as *mut _);
    if was_visible && ((!size_changed && !pos_changed) || rendered_ok) {
        let _ = restack_overlay(target_hwnd, state.overlay);
        return;
    }
    let mut flags = SWP_NOACTIVATE | SWP_NOZORDER;
    if !was_visible {
        flags |= SWP_SHOWWINDOW;
    }
    if !pos_changed {
        flags |= SWP_NOMOVE;
    }
    if !size_changed {
        flags |= SWP_NOSIZE;
    }

    // SAFETY: `state.overlay` is owned by this UI thread.
    let placed = unsafe {
        SetWindowPos(
            state.overlay,
            None,
            state.rect.left,
            state.rect.top,
            if size_changed { new_size.0 } else { 0 },
            if size_changed { new_size.1 } else { 0 },
            flags,
        )
    };
    let positioned = match placed {
        Ok(()) => true,
        Err(error) => {
            debug_log(&format!("SetWindowPos failed for {target:#x}: {error}"));
            false
        }
    };

    let plan = if positioned {
        restack_overlay(target_hwnd, state.overlay)
    } else {
        None
    };

    // Only mark the overlay visible once Windows actually showed it; otherwise
    // the next sync retries instead of believing a hidden overlay is on screen.
    if !was_visible && positioned {
        // SAFETY: Read-only visibility check on our own overlay HWND.
        let after_hwnd_visible = unsafe { IsWindowVisible(state.overlay).as_bool() };
        MANAGER.with_borrow_mut(|mgr| {
            if let Some(slot) = mgr.overlays.get_mut(&target) {
                slot.visible = after_hwnd_visible;
            }
        });
        debug_log(&format!(
            "overlay shown for {target:#x} (colour live={}, was_state={}, was_hwnd={}, after_hwnd={}, plan={plan:?}, target_topmost={})",
            state.bg_sampled,
            state.visible,
            was_hwnd_visible,
            after_hwnd_visible,
            is_topmost(target_hwnd)
        ));
    }
}

fn update_target_state(target: isize, active: bool, style: Style) {
    let Some(mut state) = MANAGER.with_borrow(|mgr| mgr.overlays.get(&target).copied()) else {
        return;
    };
    if !state.visible {
        sync_target(target, false, active, style, true, false);
        return;
    }
    // The flight's snapshot already has this overlay's colour baked in. Losing
    // focus mid-minimize must not repaint it with the inactive colour.
    if state.flight_pinned.is_some() {
        restack_overlay(HWND(target as *mut _), state.overlay);
        return;
    }
    let active_changed = state.active != active;
    let before = state.bg_color;
    let can_sample = sampling_allowed();
    let mut new_profile: Option<Vec<[u8; 3]>> = None;
    let mut used_cache = false;
    if active_changed {
        match state.bg_cache[bg_slot(active)] {
            // Known colour for the new state: use it now; the delayed sample
            // confirms it once DWM's fade is over.
            Some(cached) => {
                used_cache = true;
                state.bg_color = cached;
                state.bg_sampled = true;
            }
            // A live colour is already on screen: keep it and let the delayed
            // sample correct it once. Sampling mid-fade flashed a wrong one.
            None if state.bg_sampled => {}
            None if can_sample => {
                let (sampled_bg, sampled_now, profile) =
                    sample_caption_bg_with_profile(target, state.rect, false);
                let (next_bg, sampled_live) =
                    resolve_bg(state.bg_color, state.bg_sampled, sampled_bg, sampled_now);
                state.bg_color = next_bg;
                state.bg_sampled = sampled_live;
                if sampled_now && next_bg == sampled_bg {
                    new_profile = profile;
                }
            }
            // Sampling is paused (a flight is running): keep the live colour
            // already on screen. Replacing it with the theme fallback flashed
            // a dark box on a light window, then corrected it.
            None if state.bg_sampled => {}
            None => {
                state.bg_color =
                    dwm_caption_color(target).unwrap_or_else(|| fallback_caption_bg(target));
            }
        }
        state.resample_at = Some(
            Instant::now()
                + if can_sample {
                    RESAMPLE_DELAY
                } else {
                    COLOR_SAMPLE_COOLDOWN
                },
        );
    } else if !state.bg_sampled && can_sample {
        let (sampled_bg, sampled_now, profile) =
            sample_caption_bg_with_profile(target, state.rect, false);
        let (next_bg, sampled_live) =
            resolve_bg(state.bg_color, state.bg_sampled, sampled_bg, sampled_now);
        state.bg_color = next_bg;
        state.bg_sampled = sampled_live;
        if sampled_now && next_bg == sampled_bg {
            new_profile = profile;
        }
    }
    state.active = active;
    if state.bg_sampled && can_sample {
        state.bg_cache[bg_slot(active)] = Some(state.bg_color);
    }
    let color_changed = state.bg_color != before || new_profile.is_some();
    if state.bg_color != before {
        lag_log(
            "BG",
            target,
            &format!(
                "focus change {before:?} -> {:?} (active={active}, from_cache={used_cache}, sampled={})",
                state.bg_color, state.bg_sampled
            ),
        );
    }
    MANAGER.with_borrow_mut(|mgr| {
        if let Some(slot) = mgr.overlays.get_mut(&target) {
            slot.active = state.active;
            slot.bg_color = state.bg_color;
            slot.bg_sampled = state.bg_sampled;
            slot.bg_cache = state.bg_cache;
            slot.resample_at = state.resample_at;
        }
        if active_changed && used_cache && new_profile.is_none() {
            mgr.row_colors.remove(&target);
        }
        if let Some(rows) = new_profile {
            mgr.row_colors.insert(target, rows);
        }
    });
    if active_changed || color_changed {
        render_overlay(&state, style);
    }
    follow_virtual_desktop_if_due(target, state.overlay, false);
    restack_overlay(HWND(target as *mut _), state.overlay);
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

fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    // SAFETY: Read-only DWM attribute query on `hwnd`.
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&raw mut cloaked).cast(),
            size_of::<u32>() as u32,
        )
        .is_ok()
            && cloaked != 0
    }
}

fn is_topmost(hwnd: HWND) -> bool {
    // SAFETY: Read-only window style query on `hwnd`.
    unsafe { (GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0) != 0 }
}

fn eligibility(target: isize, fast_path: bool) -> Eligibility {
    let hwnd = HWND(target as *mut _);
    // SAFETY: Read-only Win32 attribute queries on `hwnd`.
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return Eligibility::No("not-window");
        }
        if IsIconic(hwnd).as_bool() {
            return Eligibility::No("iconic");
        }
        if !IsWindowVisible(hwnd).as_bool() {
            return Eligibility::Transient("not-visible");
        }
        if is_cloaked(hwnd) {
            return Eligibility::Transient("cloaked");
        }
        if !fast_path {
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == 0 || pid == GetCurrentProcessId() {
                return Eligibility::No("own-pid");
            }
            match tracker::process_image(pid) {
                // Elevated or protected processes cannot be queried, and
                // (UIPI) would ignore the close/minimize/maximize requests the
                // buttons send: lights that do nothing are worse than none.
                None => return Eligibility::No("no-image"),
                // Muelle Settings already draws its own macOS traffic lights.
                Some(image) if is_muelle_settings(&image) => {
                    return Eligibility::No("muelle-settings");
                }
                Some(_) => {}
            }
        }
        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if style & WS_CHILD.0 != 0 {
            return Eligibility::No("child");
        }
        if ex_style & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) != 0 {
            return Eligibility::No("tool-or-noactivate");
        }
        // Accept both classic captioned windows and modern frameless/custom-chrome
        // apps (Discord, Spotify, Telegram, Electron, WinUI 3, Qt, etc.).
        let window_controls_mask = WS_CAPTION.0
            | WS_SYSMENU.0
            | WS_MINIMIZEBOX.0
            | WS_MAXIMIZEBOX.0
            | WS_THICKFRAME.0;
        if style & window_controls_mask == 0 {
            return Eligibility::No("no-controls");
        }
        if is_fullscreen_window(hwnd) {
            return Eligibility::No("fullscreen");
        }
        Eligibility::Yes
    }
}

fn is_muelle_settings(image_path: &str) -> bool {
    let name = image_path.rsplit('\\').next().unwrap_or(image_path);
    name.eq_ignore_ascii_case("muelle-settings.exe")
        || name.eq_ignore_ascii_case("muelle settings.exe")
}

fn is_fullscreen_window(hwnd: HWND) -> bool {
    let Some(visible) = tracker::visible_rect(hwnd.0 as isize) else {
        return false;
    };
    // SAFETY: Read-only monitor and window geometry queries.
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
        let covers_screen = visible.left <= screen.left
            && visible.top <= screen.top
            && visible.right >= screen.right
            && visible.bottom >= screen.bottom;
        if !covers_screen {
            return false;
        }
        // Normally maximized windows still show their title bar, even when the
        // dock and menu bar auto-hide. Distinguish them from F11/game fullscreen
        // using the same check as `muelle_shell::tracker::fills_screen`: a
        // maximized window's outer rect overflows `rcMonitor` by its invisible
        // resize frame, whereas true fullscreen matches `rcMonitor` exactly.
        let mut outer = RECT::default();
        if GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_MAXIMIZE.0 != 0
            && GetWindowRect(hwnd, &mut outer).is_ok()
            && outer != screen
        {
            return false;
        }
        true
    }
}

/// Appends one diagnostic line to `%TEMP%\\muelle_traffic_lights.log`.
/// Best effort: failures are ignored.
fn debug_log(line: &str) {
    use std::io::Write;
    let path = std::env::temp_dir().join("muelle_traffic_lights.log");
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        // Milliseconds, to see how long an overlay stays hidden.
        let ms = std::time::UNIX_EPOCH
            .elapsed()
            .map_or(0, |elapsed| elapsed.as_millis());
        let _ = writeln!(file, "{ms} {line}");
    }
}

/// Lag diagnostics (see `lag_log`). They only write to the log file; turn
/// them off by setting this to `false`.
const LAG_DIAGNOSTICS: bool = true;
/// Longest log file kept; past this it starts over.
const LOG_MAX_BYTES: u64 = 8 * 1024 * 1024;

/// Writes a `LAG` line, at most one per `kind` and window every 200 ms so a
/// problem that repeats cannot flood the log. Kinds seen in the log:
///
/// * `EXPOSED`: the overlay was found BELOW its window: the native caption
///   buttons are visible. The line says how long it took to be put back.
/// * `STALE-FRAME`: the overlay still follows an older window rectangle (the
///   window moved or resized and the overlay has not caught up yet).
/// * `SLOW <what>`: a step on the UI thread took long enough to delay the
///   overlay (sync, geometry, colour sampling, the mouse hook).
/// * `BG`: the overlay's background colour changed, and which code did it.
/// * `HOOK`: what the mouse hook did on a click.
/// * `CLICK`: time from a maximize/restore click to the new measurement.
fn lag_log(kind: &'static str, target: isize, message: &str) {
    if !LAG_DIAGNOSTICS {
        return;
    }
    let due = LAG_LAST.with_borrow_mut(|last| {
        let now = Instant::now();
        match last.get(&(kind, target)) {
            Some(&at) if now.duration_since(at) < Duration::from_millis(200) => false,
            _ => {
                last.insert((kind, target), now);
                true
            }
        }
    });
    if !due {
        return;
    }
    let path = std::env::temp_dir().join("muelle_traffic_lights.log");
    if std::fs::metadata(&path).is_ok_and(|meta| meta.len() > LOG_MAX_BYTES) {
        let _ = std::fs::remove_file(&path);
    }
    debug_log(&format!("LAG {kind} {target:#x}: {message}"));
}

/// Logs `SLOW <what>` when dropped after `limit` or more.
struct SlowGuard {
    what: &'static str,
    target: isize,
    start: Instant,
    limit: Duration,
}

impl SlowGuard {
    fn new(what: &'static str, target: isize, limit_ms: u64) -> Self {
        Self {
            what,
            target,
            start: Instant::now(),
            limit: Duration::from_millis(limit_ms),
        }
    }
}

impl Drop for SlowGuard {
    fn drop(&mut self) {
        let took = self.start.elapsed();
        if LAG_DIAGNOSTICS && took >= self.limit {
            lag_log(
                self.what,
                self.target,
                &format!("took {} ms (limit {} ms)", took.as_millis(), self.limit.as_millis()),
            );
        }
    }
}

/// `Some(true)` when `overlay` is above `target` in the Z-order (the native
/// buttons are covered), `Some(false)` when it is below it.
fn overlay_above_target(target: HWND, overlay: HWND) -> Option<bool> {
    // SAFETY: Read-only Z-order traversal.
    unsafe {
        let mut cursor = GetWindow(target, GW_HWNDPREV);
        for _ in 0..4000 {
            let Ok(prev) = cursor else {
                return Some(false);
            };
            if prev.0.is_null() {
                return Some(false);
            }
            if prev == overlay {
                return Some(true);
            }
            cursor = GetWindow(prev, GW_HWNDPREV);
        }
        None
    }
}

/// Looks for the two things that show the native buttons: the overlay below
/// its window, and the overlay on an old rectangle. `after` is `false` before
/// a restack is applied and `true` right after it.
fn diagnose_overlay(target: HWND, overlay: HWND, after: bool) {
    if !LAG_DIAGNOSTICS {
        return;
    }
    let key = target.0 as isize;
    // SAFETY: Read-only window state queries.
    let (shown, target_shown) = unsafe {
        (
            IsWindowVisible(overlay).as_bool(),
            IsWindowVisible(target).as_bool() && !IsIconic(target).as_bool() && !is_cloaked(target),
        )
    };
    if !shown || !target_shown {
        EXPOSED_SINCE.with_borrow_mut(|since| {
            since.remove(&key);
        });
        return;
    }
    let Some(above) = overlay_above_target(target, overlay) else {
        return;
    };
    let tracked = EXPOSED_SINCE.with_borrow(|since| since.get(&key).copied());
    match (above, tracked) {
        (false, None) => {
            EXPOSED_SINCE.with_borrow_mut(|since| {
                since.insert(key, Instant::now());
            });
            let (foreground, class) = (tracker::foreground_window(), window_class(target));
            let since_hook = HOOK_AT
                .get()
                .filter(|&(clicked, _)| clicked == key)
                .map(|(_, at)| at.elapsed().as_millis());
            lag_log(
                "EXPOSED",
                key,
                &format!(
                    "overlay is BELOW its window (native buttons visible); class={class} foreground={foreground:#x} seen_before_restack={} overlay_topmost={} ms_since_hook_click={since_hook:?}",
                    !after,
                    is_topmost(overlay)
                ),
            );
        }
        (true, Some(since)) => {
            EXPOSED_SINCE.with_borrow_mut(|map| {
                map.remove(&key);
            });
            // Not rate limited: the length of the flash is the useful number.
            debug_log(&format!(
                "LAG EXPOSED {key:#x}: fixed after {} ms (from the first restack that saw it)",
                since.elapsed().as_millis()
            ));
        }
        (false, Some(since)) if after => {
            lag_log(
                "STILL-EXPOSED",
                key,
                &format!(
                    "still below its window after the restack, {} ms so far",
                    since.elapsed().as_millis()
                ),
            );
        }
        _ => {}
    }
    if !after {
        let stale = MANAGER.with_borrow(|mgr| {
            let state = mgr.overlays.get(&key)?;
            let now = tracker::visible_rect(key)?;
            (state.visible && !same_rect(now, state.frame)).then_some((state.frame, now))
        });
        if let Some((old, now)) = stale {
            lag_log(
                "STALE-FRAME",
                key,
                &format!(
                    "overlay follows {old:?} but the window is {now:?} (dx={}, dy={}, dw={}, dh={})",
                    now.left - old.left,
                    now.top - old.top,
                    (now.right - now.left) - (old.right - old.left),
                    (now.bottom - now.top) - (old.bottom - old.top),
                ),
            );
        }
    }
}

fn window_scale(hwnd: HWND) -> f32 {
    // SAFETY: Read-only DPI queries.
    unsafe {
        // The monitor's effective DPI is what the user actually sees. Legacy
        // DPI-unaware / system-aware windows report a stale value from
        // `GetDpiForWindow` (often 96) while DWM bitmap-scales their native
        // caption buttons, which made the overlay too small to cover them.
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let (mut dpi_x, mut dpi_y) = (0u32, 0u32);
        if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).is_ok()
            && dpi_x != 0
        {
            return dpi_x as f32 / 96.0;
        }
        let dpi = GetDpiForWindow(hwnd);
        if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 }
    }
}

fn window_class(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    // SAFETY: Buffer is writable and bounded by its length.
    let len = unsafe { GetClassNameW(hwnd, &mut buf) } as usize;
    String::from_utf16_lossy(&buf[..len])
}

fn compute_geometry(target: isize, prev_height: Option<i32>) -> GeometryOutcome {
    let _slow = SlowGuard::new("SLOW compute_geometry", target, 10);
    if let Some((clicked, at)) = MAXIMIZE_CLICK.get()
        && clicked == target
    {
        MAXIMIZE_CLICK.set(None);
        lag_log(
            "CLICK",
            target,
            &format!(
                "maximize/restore click -> window re-measured after {} ms",
                at.elapsed().as_millis()
            ),
        );
    }
    let hwnd = HWND(target as *mut _);
    let Some(visible) = tracker::visible_rect(target) else {
        return GeometryOutcome::Transient;
    };
    let scale = window_scale(hwnd).max(0.5);
    let frame_w = visible.right - visible.left;
    let frame_h = visible.bottom - visible.top;
    if (frame_w as f32) < MIN_TARGET_WIDTH * scale || (frame_h as f32) < MIN_TARGET_HEIGHT * scale {
        return GeometryOutcome::Unsupported("too-small");
    }

    // SAFETY: Read-only maximize query.
    let maximized = unsafe { IsZoomed(hwnd).as_bool() };
    // Fast path. Asking the window for its title bar (and probing its caption
    // buttons) is a synchronous message to an app that is busy resizing: the
    // log showed 20-45 ms here after every maximize/restore and 30-80 ms
    // while dragging, which is how long the overlay trailed the window and
    // the native buttons showed. The buttons keep their distance from the
    // top-right corner, so a recent full measurement of the same state is
    // applied to the new frame directly.
    let geom_key = (target, maximized, (scale * 100.0).round() as i32);
    if let Some(cached) = GEOM_CACHE
        .with_borrow(|cache| cache.get(&geom_key).copied())
        .filter(|cached| cached.at.elapsed() < GEOM_REUSE)
    {
        let right = visible.right - cached.right_gap;
        let top = visible.top + cached.top_gap;
        let rect = RECT {
            left: right - cached.width,
            top,
            right,
            bottom: top + cached.height,
        };
        if rect.left >= visible.left && rect.bottom <= visible.bottom {
            if prev_height != Some(cached.height) {
                debug_log(&format!(
                    "traffic lights: hwnd={target:#x} via=cache scale={scale:.2} maximized={maximized} \
                     window={visible:?} overlay={rect:?} height={}",
                    cached.height
                ));
            }
            return GeometryOutcome::Ready(OverlayGeometry {
                rect,
                frame: visible,
                scale,
                maximized,
            });
        }
    }
    let class = window_class(hwnd);
    let mut cacheable = true;
    let (rect, source) = match titlebar_buttons_rect(hwnd, &class, visible, scale) {
        TitlebarQuery::Rect(rect) => (rect, "titlebar"),
        // A busy window failed to answer: keep what is on screen rather than
        // jumping to the fallback measurement and back.
        TitlebarQuery::Timeout if prev_height.is_some() => return GeometryOutcome::Transient,
        TitlebarQuery::Timeout => {
            // Measured without the window's answer: not worth remembering.
            cacheable = false;
            (
                fallback_buttons_rect(hwnd, target, &class, visible, scale, maximized, prev_height),
                "fallback",
            )
        }
        TitlebarQuery::Unusable => (
            fallback_buttons_rect(hwnd, target, &class, visible, scale, maximized, prev_height),
            "fallback",
        ),
    };

    // Diagnostics: one line whenever the overlay height changes (new overlay,
    // resize, maximize), to see exactly what was measured for each app.
    if prev_height != Some(rect.bottom - rect.top) {
        debug_log(&format!(
            "traffic lights: hwnd={target:#x} class={class} via={source} scale={scale:.2} maximized={maximized} \
             window={visible:?} overlay={rect:?} height={}",
            rect.bottom - rect.top
        ));
    }

    if rect.right <= rect.left || rect.bottom <= rect.top {
        return GeometryOutcome::Transient;
    }
    if cacheable {
        GEOM_CACHE.with_borrow_mut(|cache| {
            cache.insert(
                geom_key,
                CachedRect {
                    right_gap: visible.right - rect.right,
                    top_gap: rect.top - visible.top,
                    width: rect.right - rect.left,
                    height: rect.bottom - rect.top,
                    at: Instant::now(),
                },
            );
        });
    }
    GeometryOutcome::Ready(OverlayGeometry {
        rect,
        frame: visible,
        scale,
        maximized,
    })
}

/// `WM_NCHITTEST` results for the caption buttons.
const HTMINBUTTON: usize = 8;
const HTMAXBUTTON: usize = 9;
const HTCLOSE: usize = 20;

/// Asks `hwnd` what is at the screen point `(x, y)`. `Some(true)` when it is
/// one of the three caption buttons, `None` when the window did not answer.
fn caption_button_at(hwnd: HWND, x: i32, y: i32) -> Option<bool> {
    Some(matches!(
        caption_hit_code(hwnd, x, y)?,
        HTMINBUTTON | HTMAXBUTTON | HTCLOSE
    ))
}

/// The raw `WM_NCHITTEST` answer of `hwnd` at a screen point.
fn caption_hit_code(hwnd: HWND, x: i32, y: i32) -> Option<usize> {
    let lparam = LPARAM(((u32::from(y as i16 as u16) << 16) | u32::from(x as i16 as u16)) as isize);
    let mut result = 0usize;
    // SAFETY: Short-timeout hit-test query; `SMTO_ABORTIFHUNG` keeps a hung
    // window from stalling the UI thread.
    let ok = unsafe {
        SendMessageTimeoutW(
            hwnd,
            WM_NCHITTEST,
            WPARAM(0),
            lparam,
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            25,
            Some(&mut result),
        )
    };
    if ok.0 == 0 {
        return None;
    }
    Some(result)
}

/// The real height of the caption-button column: how far down the window
/// itself answers "caption button" over the Close button. The old pixel scan
/// guessed it from colours and gave 36..63 px for the same kind of window, and
/// whatever stuck out below the overlay (a native hover highlight, a "Close"
/// tooltip, a clickable native button) was the visible "lag"/glitch.
/// `None` when the window does not report its buttons that way.
fn probe_caption_height(hwnd: HWND, visible: RECT, scale: f32) -> Option<i32> {
    let x = visible.right - (23.0 * scale).round() as i32;
    let y0 = visible.top + (10.0 * scale).round() as i32;
    let max_y = visible.top + (MAX_CAPTION_HEIGHT * scale).round() as i32;
    if !caption_button_at(hwnd, x, y0)? {
        return None;
    }
    let mut lo = y0; // last y known to be a button
    let mut hi: Option<i32> = None; // first y known not to be one
    let mut y = y0 + 4;
    while y <= max_y {
        if caption_button_at(hwnd, x, y)? {
            lo = y;
        } else {
            hi = Some(y);
            break;
        }
        y += 4;
    }
    let mut hi = hi?;
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        if caption_button_at(hwnd, x, mid)? {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let height = lo - visible.top + 1;
    let min_h = (MIN_CAPTION_HEIGHT * scale).round() as i32;
    let max_h = (MAX_CAPTION_HEIGHT * scale).round() as i32;
    (min_h..=max_h).contains(&height).then_some(height)
}

/// Height of the system's caption-button area (`DWMWA_CAPTION_BUTTON_BOUNDS`,
/// relative to the window's top edge): the second source when the window does
/// not answer the hit-test probe, e.g. File Explorer whose buttons DWM draws.
fn dwm_caption_height(hwnd: HWND, scale: f32) -> Option<i32> {
    let mut bounds = RECT::default();
    // SAFETY: Read-only DWM attribute query into a RECT.
    let ok = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CAPTION_BUTTON_BOUNDS,
            (&raw mut bounds).cast(),
            size_of::<RECT>() as u32,
        )
    };
    if ok.is_err() {
        return None;
    }
    let height = bounds.bottom;
    let min_h = (MIN_CAPTION_HEIGHT * scale).round() as i32;
    let max_h = (MAX_CAPTION_HEIGHT * scale).round() as i32;
    (bounds.right > bounds.left && (min_h..=max_h).contains(&height)).then_some(height)
}

thread_local! {
    static PROBE_TRIES: RefCell<HashMap<(isize, bool), (u8, Instant)>> =
        RefCell::new(HashMap::new());
    static DIAGNOSED: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
    /// Last hit-test measured caption height per (window, maximized, scale%).
    /// The probe sometimes gets no answer (a busy window, a DWM animation); the
    /// overlay then jumped between that height and the smaller DWM one (45 <->
    /// 61 px in the log for the very same window).
    static PROBE_CACHE: RefCell<HashMap<(isize, bool, i32), i32>> = RefCell::new(HashMap::new());
    /// When each `PROBE_CACHE` entry was measured. A measurement this young is
    /// reused as is: the probe is ~10 `WM_NCHITTEST` round trips into the
    /// target on the UI thread, which delayed the overlay after a maximize or
    /// restore (the native buttons showed meanwhile), and mid-resize it
    /// sometimes answered with a wrong height (36 px under a 60 px caption).
    static PROBE_AT: RefCell<HashMap<(isize, bool, i32), Instant>> = RefCell::new(HashMap::new());
    /// A big colour change seen once and waiting for a second sample to agree.
    static PENDING_BG: RefCell<HashMap<isize, [u8; 3]>> = RefCell::new(HashMap::new());
    /// When the caption probe last got no answer from a window.
    static PROBE_FAILED: RefCell<HashMap<(isize, bool, i32), Instant>> = RefCell::new(HashMap::new());
    /// Overlay rectangle of a window relative to its frame, per (window,
    /// maximized, scale): lets a maximize/restore or a resize place the overlay
    /// without asking the busy window anything (see `compute_geometry`).
    static GEOM_CACHE: RefCell<HashMap<(isize, bool, i32), CachedRect>> = RefCell::new(HashMap::new());
    /// The last minimize click on an overlay, for the timeline in the log.
    static MINIMIZE_CLICK: std::cell::Cell<Option<(isize, Instant)>> = const { std::cell::Cell::new(None) };
    /// The last click the mouse hook pre-raised an overlay for.
    static HOOK_AT: std::cell::Cell<Option<(isize, Instant)>> = const { std::cell::Cell::new(None) };
    /// Last `lag_log` line per (kind, window), to rate-limit the log.
    static LAG_LAST: RefCell<HashMap<(&'static str, isize), Instant>> = RefCell::new(HashMap::new());
    /// Windows whose overlay was last seen below them, and since when.
    static EXPOSED_SINCE: RefCell<HashMap<isize, Instant>> = RefCell::new(HashMap::new());
    /// The last maximize/restore click on an overlay, to time the re-measure.
    static MAXIMIZE_CLICK: std::cell::Cell<Option<(isize, Instant)>> = const { std::cell::Cell::new(None) };
    /// Last colour logged per window, so the log shows where a wrong one came from.
    static LAST_SAMPLE: RefCell<HashMap<isize, ([u8; 3], bool)>> = RefCell::new(HashMap::new());
}

/// Whether a window that never answered the height probe should be asked
/// again: at most `PROBE_RETRIES` times, `PROBE_RETRY_INTERVAL` apart.
fn probe_retry_due(target: isize, maximized: bool, scale: f32) -> bool {
    let key = (target, maximized, (scale * 100.0).round() as i32);
    if PROBE_CACHE.with_borrow(|cache| cache.contains_key(&key)) {
        return false;
    }
    PROBE_TRIES.with_borrow_mut(|tries| {
        let now = Instant::now();
        let (count, last) = tries.entry((target, maximized)).or_insert((0, now));
        if *count >= PROBE_RETRIES || now.duration_since(*last) < PROBE_RETRY_INTERVAL {
            return false;
        }
        *count += 1;
        *last = now;
        true
    })
}

/// Once per window class, writes to the log what the window answers to
/// `WM_NCHITTEST` down the Close-button column and what DWM reports, so a
/// class that defeats the probe can be understood instead of guessed.
fn diagnose_caption(hwnd: HWND, class: &str, visible: RECT, scale: f32) {
    if !DIAGNOSED.with_borrow_mut(|seen| seen.insert(class.to_owned())) {
        return;
    }
    let x = visible.right - (23.0 * scale).round() as i32;
    let codes: Vec<String> = (0..12)
        .map(|k| {
            let y = visible.top + (k as f32 * 6.0 * scale).round() as i32;
            match caption_hit_code(hwnd, x, y) {
                Some(code) => format!("{}:{code}", y - visible.top),
                None => format!("{}:timeout", y - visible.top),
            }
        })
        .collect();
    let mut bounds = RECT::default();
    // SAFETY: Read-only DWM attribute query into a RECT.
    let dwm = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CAPTION_BUTTON_BOUNDS,
            (&raw mut bounds).cast(),
            size_of::<RECT>() as u32,
        )
    };
    debug_log(&format!(
        "caption probe DIAGNOSTIC class={class} scale={scale:.2} x={x} hit(y-offset:code)=[{}] dwm_bounds={:?} ({:?})",
        codes.join(" "),
        bounds,
        dwm.is_ok()
    ));
}

/// What asking a window for its caption buttons gave.
enum TitlebarQuery {
    /// The measured button group.
    Rect(RECT),
    /// The window answered, but not with a usable button group.
    Unusable,
    /// The window did not answer in time (busy or hung). The caller must not
    /// fall back to a different measurement for that: the two disagree and
    /// the overlay visibly jumped between them.
    Timeout,
}

fn titlebar_buttons_rect(hwnd: HWND, class: &str, visible: RECT, scale: f32) -> TitlebarQuery {
    // Win11 File Explorer, Chromium/Electron apps, and Windows Terminal draw
    // custom caption buttons where `WM_GETTITLEBARINFOEX` either lies or is
    // shorter than the rendered hover strip. Use our calibrated geometry for them.
    if is_custom_chrome_class(class) {
        return TitlebarQuery::Unusable;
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
        return TitlebarQuery::Timeout;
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
    let Some(u) = union else {
        return TitlebarQuery::Unusable;
    };
    let w = (u.right - u.left) as f32;
    let h = (u.bottom - u.top) as f32;
    if w < 60.0 * scale || w > 220.0 * scale || h < 18.0 * scale || h > 56.0 * scale {
        return TitlebarQuery::Unusable;
    }
    // Verify the buttons actually sit in the top-right band of the visible frame.
    if u.top < visible.top - 4
        || u.top > visible.top + (24.0 * scale) as i32
        || u.right < visible.right - (30.0 * scale) as i32
        || u.right > visible.right + 4
    {
        return TitlebarQuery::Unusable;
    }
    // Clamp strictly inside the visible frame and anchor top cleanly near the
    // visible frame edge so no gap or strip peeks above the buttons.
    let pad = 1;
    let top = (u.top - pad).min(visible.top + 2).max(visible.top);
    let bottom = (u.bottom + pad).min(visible.bottom);
    // A restored Windows 11 window has a 1 px border (and rounded corner) on
    // its top and right edges. Cover the buttons but not the border, as the
    // fallback path does (`top_pad` / `right_pad`); flush with the frame the
    // overlay stuck out past the window's edges (Notepad).
    // SAFETY: Read-only maximize query.
    let inset = i32::from(!unsafe { IsZoomed(hwnd).as_bool() });
    TitlebarQuery::Rect(RECT {
        left: (u.left - pad).max(visible.left),
        top: top.max(visible.top + inset),
        right: (u.right + pad).min(visible.right - inset),
        bottom,
    })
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

/// Scans the unobstructed caption strip (or the button bar itself while the
/// overlay is still hidden) with 1-pixel vertical precision in a single
/// `BitBlt` to find the exact row where the caption bar meets the content.
fn detect_caption_height(
    target: isize,
    left: i32,
    right: i32,
    top: i32,
    visible_left: i32,
    scale: f32,
    fallback_h: i32,
    prev_h: Option<i32>,
) -> Option<i32> {
    let allow_inside = prev_h.is_none();
    let (strip_start, strip_end) = if allow_inside {
        // Overlay is hidden: sample across the native button bar itself, where
        // the dominant color cleanly ignores the thin − □ × glyphs.
        (
            left + (4.0 * scale).round() as i32,
            right - (4.0 * scale).round() as i32,
        )
    } else {
        // Overlay is visible: sample immediately to the left of Minimize so
        // buttons/overlay never interfere.
        let start = (left - (64.0 * scale).round() as i32).max(visible_left + 8);
        let end = left - (4.0 * scale).round() as i32;
        (start, end)
    };
    let strip_w = strip_end - strip_start;
    if strip_w < 16 {
        return None;
    }
    let min_h = (MIN_CAPTION_HEIGHT * scale).round() as i32;
    let max_h = (MAX_CAPTION_HEIGHT * scale).round() as i32;
    let ref_y = top + (6.0 * scale).round().max(4.0) as i32;
    if !is_strip_on_target(target, strip_start, strip_end - 1, ref_y) {
        return None;
    }
    let rows = sample::column_colors(strip_start, top, strip_w, max_h)?;
    let ref_start = (4.0 * scale).round().max(2.0) as usize;
    let ref_end = (12.0 * scale).round().max(ref_start as f32 + 2.0) as usize;
    let ref_end = ref_end.min(rows.len());
    if ref_start >= ref_end {
        return None;
    }
    // Use the median row colour across the upper interior of the title bar so
    // a 1px top highlight or border never skews the reference colour.
    let base_color = median_color(&rows[ref_start..ref_end]);

    let mut consecutive_diff = 0u8;
    let mut detected: Option<i32> = None;
    let start_dy = (min_h.max(0) as usize).min(rows.len());
    for (dy, &row) in rows.iter().enumerate().skip(start_dy) {
        if color_distance(row, base_color) > 10 {
            consecutive_diff += 1;
            if consecutive_diff >= 2 {
                let candidate = (dy as i32 - 1).clamp(min_h, max_h);
                if is_strip_on_target(target, strip_start, strip_end - 1, top + candidate) {
                    detected = Some(candidate);
                }
                break;
            }
        } else {
            consecutive_diff = 0;
        }
    }

    let _ = fallback_h;
    if let (Some(det), Some(prev)) = (detected, prev_h)
        && (det - prev).abs() <= 1
    {
        return Some(prev);
    }
    detected
}

/// True when every row of a sampled strip is (nearly) the same colour, i.e.
/// the strip holds only the bare title bar. Subtle gradients stay below
/// `MAX_ROW_DEVIATION`.
fn rows_are_uniform(rows: &[[u8; 3]]) -> bool {
    if rows.len() < 3 {
        return false;
    }
    let mid = median_color(rows);
    rows.iter().all(|&row| color_distance(row, mid) <= MAX_ROW_DEVIATION)
}

fn median_color(colors: &[[u8; 3]]) -> [u8; 3] {
    let mut rs: Vec<u8> = colors.iter().map(|c| c[0]).collect();
    let mut gs: Vec<u8> = colors.iter().map(|c| c[1]).collect();
    let mut bs: Vec<u8> = colors.iter().map(|c| c[2]).collect();
    rs.sort_unstable();
    gs.sort_unstable();
    bs.sort_unstable();
    let mid = colors.len() / 2;
    [rs[mid], gs[mid], bs[mid]]
}

fn fallback_buttons_rect(
    hwnd: HWND,
    target: isize,
    class: &str,
    visible: RECT,
    scale: f32,
    maximized: bool,
    prev_height: Option<i32>,
) -> RECT {
    let mut visible = visible;
    if maximized {
        // Mid-maximize the frame can start above the work area, which measured
        // the caption 11 px too tall for a moment (72, then 61).
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: Read-only monitor query with a sized output struct.
        let found = unsafe {
            let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            GetMonitorInfoW(monitor, &mut info).as_bool()
        };
        if found {
            visible.top = visible.top.max(info.rcWork.top);
        }
    }
    let height_logical = match class {
        "CabinetWClass" => 32.0,
        "Chrome_WidgetWin_1" | "MozillaWindowClass" => if maximized { 34.0 } else { 40.0 },
        "CASCADIA_HOSTING_WINDOW_CLASS" => if maximized { 36.0 } else { 40.0 },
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
                if (24.0..=52.0).contains(&offset) {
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
    let fallback_h = (height_logical * scale).round() as i32;
    let top_pad = if maximized { 0 } else { 1 };
    let right_pad = if maximized { 0 } else { 1 };
    let right = visible.right - right_pad;
    let left = (right - width).max(visible.left);
    let top = visible.top + top_pad;
    // Trust a clean pixel-detected edge directly across the full caption range
    // so apps with taller/shorter tab strips neither overhang nor expose the
    // native hover strip beneath the overlay.
    let cache_key = (target, maximized, (scale * 100.0).round() as i32);
    let cached_probe = PROBE_CACHE.with_borrow(|cache| cache.get(&cache_key).copied());
    let probe_age = PROBE_AT.with_borrow(|at| at.get(&cache_key).map(Instant::elapsed));
    // A window that did not answer the probe (File Explorer) is not asked
    // again for a while: each try cost 15-30 ms of the UI thread, on every
    // re-measure, and delayed the overlay behind a moving window.
    let failed_recently = PROBE_FAILED.with_borrow(|failed| {
        failed
            .get(&cache_key)
            .is_some_and(|at| at.elapsed() < PROBE_FAIL_BACKOFF)
    });
    let hit = if failed_recently
        || (cached_probe.is_some() && probe_age.is_some_and(|age| age < PROBE_REUSE))
    {
        None
    } else {
        let answer = probe_caption_height(hwnd, visible, scale);
        if answer.is_none() {
            PROBE_FAILED.with_borrow_mut(|failed| {
                failed.insert(cache_key, Instant::now());
            });
        }
        answer
    };
    // A re-measure far from a recent one is a bad answer (mid-resize), not a
    // new caption; only an old measurement gives way to such a change.
    let hit = hit.filter(|&h| {
        cached_probe.is_none_or(|old| {
            (h - old).abs() <= (8.0 * scale) as i32
                || probe_age.is_none_or(|age| age >= PROBE_DISTRUST)
        })
    });
    if let Some(h) = hit {
        PROBE_CACHE.with_borrow_mut(|cache| {
            cache.insert(cache_key, h);
        });
        PROBE_AT.with_borrow_mut(|at| {
            at.insert(cache_key, Instant::now());
        });
    }
    let probed = hit
        .map(|h| (h, "hit-test"))
        .or_else(|| {
            PROBE_CACHE
                .with_borrow(|cache| cache.get(&cache_key).copied())
                .map(|h| (h, "hit-test (cached)"))
        })
        // DWM's bounds can be shorter than what the app really draws (Terminal:
        // 44 px under a 60 px title bar), so never go below the class default.
        .or_else(|| {
            dwm_caption_height(hwnd, scale)
                .map(|h| {
                    let floor = fallback_h + top_pad - 1;
                    // Explorer's DWM bounds overshoot (72 px over a 60 px bar).
                    let h = if class == "CabinetWClass" { floor } else { h.max(floor) };
                    (h, "dwm-bounds")
                })
        });
    if probed.is_none() {
        diagnose_caption(hwnd, class, visible, scale);
    }
    let height = if let Some((h, source)) = probed {
        // `h` runs from the frame's top edge to the last button row (inclusive).
        let height = (h + 1 - top_pad).max(1);
        if prev_height != Some(height) {
            debug_log(&format!(
                "caption height from {source}: {height} (class={class}, hwnd={target:#x})"
            ));
        }
        height
    } else {
        detect_caption_height(
            target,
            left,
            right,
            top,
            visible.left,
            scale,
            fallback_h,
            prev_height,
        )
        .or(prev_height)
        .unwrap_or(fallback_h)
        // The pixel scan can stop early (36 px under a 51 px caption).
        .max(fallback_h)
    };
    RECT {
        left,
        top,
        right,
        bottom: (top + height).min(visible.bottom),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ZOrderPlan {
    /// Target is covered by another visible non-topmost window (`prev`).
    /// Demote the overlay out of the topmost band first when `demote` is true.
    BelowSibling { prev: HWND, demote: bool },
    /// Target is the top non-topmost window (no other visible non-topmost window
    /// sits above it). Pin above `target` (trying `HWND_TOP` first, then the
    /// bottom of the topmost band immediately below `below_topmost`).
    TopOfNormalBand { below_topmost: Option<HWND> },
    /// Target itself is `WS_EX_TOPMOST`; stay directly above it in that band.
    Topmost { prev: Option<HWND> },
}

fn is_our_overlay(hwnd: HWND) -> bool {
    MANAGER.with_borrow(|mgr| mgr.by_overlay.contains_key(&(hwnd.0 as isize)))
}

/// Decides how to position `overlay` in Z-order directly above `target`, or
/// returns `None` when `overlay` is already the first visible non-cloaked
/// window above `target` (avoiding redundant `SetWindowPos` calls and flicker).
///
/// Properly respects the topmost/non-topmost band boundary so a background
/// window's overlay stays strictly beneath covering windows, while the top
/// non-topmost window's overlay stays strictly beneath the dock, menu bar,
/// menus, and other topmost system windows.
fn plan_zorder(target: HWND, overlay: HWND) -> Option<ZOrderPlan> {
    let target_topmost = is_topmost(target);
    let overlay_topmost = is_topmost(overlay);
    // SAFETY: Read-only Z-order traversal and style queries.
    unsafe {
        let mut cursor = GetWindow(target, GW_HWNDPREV);
        let mut steps = 0usize;
        loop {
            let Ok(prev) = cursor else {
                break;
            };
            if prev.0.is_null() {
                break;
            }
            // Many hidden top-level windows can sit above a background window.
            // Giving up early would float the overlay above windows covering
            // its target; leave it where it is instead.
            steps += 1;
            if steps > MAX_ZORDER_WALK {
                return None;
            }
            if prev == overlay {
                // Already the very first visible non-cloaked window above `target`
                // (whether in the non-topmost band or at the bottom of topmost).
                return None;
            }
            // Another window's overlay is never an obstacle for this one. All
            // overlays that live at the bottom of the topmost band used to
            // fight for "first above the target": only one of them can be it,
            // so every other overlay re-promoted itself on every restack
            // (`promoted ... ok=false` x hundreds in the log), flickered, and
            // lost to the window it had just been raised above on a click.
            if is_our_overlay(prev) {
                cursor = GetWindow(prev, GW_HWNDPREV);
                continue;
            }
            // Ignore hidden or DWM-cloaked helper windows so we never pin under one.
            if IsWindowVisible(prev).as_bool() && !is_cloaked(prev) {
                let prev_topmost = is_topmost(prev);
                if target_topmost {
                    return Some(ZOrderPlan::Topmost { prev: Some(prev) });
                }
                if prev_topmost {
                    // Skip any other traffic-light overlay that may not have
                    // demoted yet so we pin below real topmost windows (menu
                    // bar, dock, menus, Alt+Tab).
                    let below_topmost = if is_our_overlay(prev) {
                        find_non_overlay_topmost_above(prev)
                    } else {
                        Some(prev)
                    };
                    return Some(ZOrderPlan::TopOfNormalBand { below_topmost });
                }
                return Some(ZOrderPlan::BelowSibling {
                    prev,
                    demote: overlay_topmost,
                });
            }
            cursor = GetWindow(prev, GW_HWNDPREV);
        }
        Some(if target_topmost {
            ZOrderPlan::Topmost { prev: None }
        } else {
            ZOrderPlan::TopOfNormalBand {
                below_topmost: None,
            }
        })
    }
}

fn find_non_overlay_topmost_above(start: HWND) -> Option<HWND> {
    // SAFETY: Read-only Z-order traversal.
    unsafe {
        let mut cursor = GetWindow(start, GW_HWNDPREV);
        for _ in 0..MAX_ZORDER_WALK {
            let Ok(prev) = cursor else {
                break;
            };
            if prev.0.is_null() {
                break;
            }
            if IsWindowVisible(prev).as_bool()
                && !is_cloaked(prev)
                && is_topmost(prev)
                && !is_our_overlay(prev)
            {
                return Some(prev);
            }
            cursor = GetWindow(prev, GW_HWNDPREV);
        }
        None
    }
}

/// Returns `true` when the screen coordinate `(x, y)` actually hits `target`
/// (or one of its child windows), preventing us from sampling another window or
/// the desktop wallpaper behind it.
fn is_point_on_target(target: isize, x: i32, y: i32) -> bool {
    let target_hwnd = HWND(target as *mut _);
    // SAFETY: Read-only window hit-test queries.
    unsafe {
        let hit = WindowFromPoint(POINT { x, y });
        if hit.0.is_null() {
            return false;
        }
        hit == target_hwnd || GetAncestor(hit, GA_ROOT) == target_hwnd
    }
}

fn is_strip_on_target(target: isize, left: i32, right: i32, y: i32) -> bool {
    // Five points, not three: another window's edge between two probes used
    // to slip through and its pixels were sampled as this window's colour.
    let span = right - left;
    (0..=4).all(|i| is_point_on_target(target, left + span * i / 4, y))
}

/// Smooths isolated outlier rows (e.g. a thin glyph/icon crossing the sampled
/// strip) while keeping real vertical gradients and the top border intact.
fn smooth_row_profile(mut rows: Vec<[u8; 3]>) -> Vec<[u8; 3]> {
    if rows.len() < 3 {
        return rows;
    }
    let orig = rows.clone();
    for i in 1..(rows.len() - 1) {
        let prev = orig[i - 1];
        let curr = orig[i];
        let next = orig[i + 1];
        if color_distance(prev, next) <= 12
            && color_distance(curr, prev) > 20
            && color_distance(curr, next) > 20
        {
            rows[i] = [
                ((u16::from(prev[0]) + u16::from(next[0])) / 2) as u8,
                ((u16::from(prev[1]) + u16::from(next[1])) / 2) as u8,
                ((u16::from(prev[2]) + u16::from(next[2])) / 2) as u8,
            ];
        }
    }
    rows
}

/// Computes the true title-bar background colour from a vertical row profile.
/// Pill buttons (e.g. "Restart to Update →"), avatars and icons sit in the
/// middle of the title bar, leaving the top and bottom edge bands clean.
fn edge_band_base_color(rows: &[[u8; 3]]) -> [u8; 3] {
    let len = rows.len();
    if len < 8 {
        return median_color(rows);
    }
    let band = (len / 7).clamp(2, 6);
    let top_end = (1 + band).min(len);
    let bot_start = len.saturating_sub(1 + band);
    let top = median_color(&rows[1..top_end]);
    let bot = median_color(&rows[bot_start..(len - 1).max(bot_start + 1)]);
    if color_distance(top, bot) <= MAX_ROW_DEVIATION {
        let mut edges = Vec::with_capacity(band * 2);
        edges.extend_from_slice(&rows[1..top_end]);
        edges.extend_from_slice(&rows[bot_start..(len - 1).max(bot_start + 1)]);
        return median_color(&edges);
    }
    // Top and bottom disagree: one of them touched content. Always trust the
    // TOP. Title bars have padding above their widgets, whereas a pill button
    // ("Restart to Update"), tab or separator commonly reaches the bottom row.
    // The old rule chose the edge closest to the overall median, and when such
    // a pill covers most rows the median IS the pill colour: the whole overlay
    // was then painted VS Code blue.
    top
}

/// Replaces any rows that deviate strongly from `base_bg` (such as a bright
/// pill button or badge sitting beside the caption buttons) while preserving
/// genuine subtle Mica/Acrylic gradients.
fn sanitize_row_profile(mut rows: Vec<[u8; 3]>, base_bg: [u8; 3]) -> Vec<[u8; 3]> {
    for row in &mut rows {
        if color_distance(*row, base_bg) > MAX_ROW_DEVIATION {
            *row = base_bg;
        }
    }
    smooth_row_profile(rows)
}

/// True while a mouse button is held or the cursor is within a small halo of
/// the given screen rectangle.
fn pointer_disturbs(left: i32, right: i32, top: i32, bottom: i32) -> bool {
    // SAFETY: Read-only input queries.
    unsafe {
        if (GetAsyncKeyState(i32::from(VK_LBUTTON.0)) as u16 & 0x8000) != 0
            || (GetAsyncKeyState(i32::from(VK_RBUTTON.0)) as u16 & 0x8000) != 0
        {
            return true;
        }
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_err() {
            return false;
        }
        let halo = 40;
        pt.x >= left - halo && pt.x <= right + halo && pt.y >= top - halo && pt.y <= bottom + halo
    }
}

/// Copies a strip of the screen only when it belongs to `target` both BEFORE
/// and AFTER the copy. Checking only before left a window in which another
/// window (or a flying copy of a minimized one) appeared between the check
/// and the `BitBlt`: its pixels were then taken as this window's caption
/// colour and, being "live", survived every later fallback.
/// Also refuses while any genie flight is on screen.
fn sample_verified_strip(
    target: isize,
    left: i32,
    right: i32,
    y_top: i32,
    y_bot: i32,
    top: i32,
    height: i32,
) -> Option<Vec<[u8; 3]>> {
    if MANAGER.with_borrow(|mgr| mgr.active_flights > 0) {
        return None;
    }
    // While the pointer is near the strip (hover highlight) or a button is
    // held, the pixels are not the bare title bar. Only skip when a good live
    // colour already exists, so the very first sample is never delayed.
    let has_live = MANAGER.with_borrow(|mgr| {
        mgr.overlays
            .get(&target)
            .is_some_and(|state| state.bg_sampled)
    });
    if has_live && pointer_disturbs(left, right, top, top + height) {
        return None;
    }
    let on_target = || {
        is_strip_on_target(target, left, right, y_top)
            && is_strip_on_target(target, left, right, y_bot)
    };
    if !on_target() {
        return None;
    }
    let width = right - left + 1;
    let rows = sample::column_colors(left, top, width, height)?;
    if !on_target() || MANAGER.with_borrow(|mgr| mgr.active_flights > 0) {
        debug_log(&format!(
            "sample discarded (window covered during copy) {target:#x}"
        ));
        return None;
    }
    Some(rows)
}

/// Samples the target window's actual caption background color **and** its
/// per-row vertical gradient profile in a single `BitBlt` where possible.
/// Returns `(representative_rgb, sampled_live, per_row_colors)`.
fn sample_caption_bg_with_profile(
    target: isize,
    rect: RECT,
    allow_inside: bool,
) -> ([u8; 3], bool, Option<Vec<[u8; 3]>>) {
    let _slow = SlowGuard::new("SLOW sample", target, 25);
    let result = sample_caption_bg_with_profile_inner(target, rect, allow_inside);
    let (rgb, live) = (result.0, result.1);
    let changed = LAST_SAMPLE.with_borrow_mut(|last| {
        last.insert(target, (rgb, live)) != Some((rgb, live))
    });
    if changed {
        debug_log(&format!(
            "colour {target:#x} class={} rgb={rgb:?} live={live} (inside={allow_inside}, dwm={:?})",
            window_class(HWND(target as *mut _)),
            dwm_caption_color(target)
        ));
    }
    result
}

fn sample_caption_bg_with_profile_inner(
    target: isize,
    rect: RECT,
    allow_inside: bool,
) -> ([u8; 3], bool, Option<Vec<[u8; 3]>>) {
    let height = (rect.bottom - rect.top).max(1);
    let y_top = rect.top + 4.min(height.saturating_sub(1));
    let y_bot = rect.bottom - 1;

    // 0. The bare title bar right next to the buttons is the colour the
    //    confirming sample settles on. The bar under the native buttons is not
    //    always the same (Chromium paints its own hover/gradient there: the log
    //    showed [31,31,31] under the buttons against [24,24,24] beside them,
    //    which painted the overlay one shade off until the confirming sample,
    //    ~0.4 s later). So even with the overlay hidden, try one narrow strip
    //    beside the buttons first; it is used only when it is uniform (no pill,
    //    icon or tab in it).
    if allow_inside {
        let scale = window_scale(HWND(target as *mut _)).max(0.5);
        let visible_left = tracker::visible_rect(target)
            .map_or(rect.left - (240.0 * scale).round() as i32, |r| r.left + 8);
        let end = rect.left - (3.0 * scale).round().max(2.0) as i32;
        let start = (rect.left - (8.0 * scale).round() as i32).max(visible_left);
        if end > start + 4
            && let Some(rows) =
                sample_verified_strip(target, start, end - 1, y_top, y_bot, rect.top, height)
            && rows_are_uniform(&rows)
        {
            let base = median_color(&rows);
            let clean = sanitize_row_profile(rows, base);
            return (base, true, Some(clean));
        }
    }

    // 1. When the overlay is still hidden, ALWAYS sample directly across the
    //    native button bar itself first — no pill buttons, avatars, or badges
    //    live there, and `dominant()` cleanly ignores thin − □ × glyphs.
    if allow_inside {
        let width = (rect.right - rect.left - 8).max(16);
        let strip_l = rect.left + 4;
        let strip_r = strip_l + width - 1;
        if let Some(rows) =
            sample_verified_strip(target, strip_l, strip_r, y_top, y_bot, rect.top, height)
        {
            let base = edge_band_base_color(&rows);
            let clean = sanitize_row_profile(rows, base);
            return (base, true, Some(clean));
        }
    }

    // 2. When the overlay is visible, sample a WIDE strip to the left first so
    //    a pill button like "Restart to Update →" next to Minimize cannot
    //    dominate the strip, then narrow only if the wide strip is obstructed.
    let scale = window_scale(HWND(target as *mut _)).max(0.5);
    let visible_left = tracker::visible_rect(target)
        .map_or(rect.left - (240.0 * scale).round() as i32, |r| r.left + 8);
    let end = rect.left - (3.0 * scale).round().max(2.0) as i32;
    // Narrow strips first: right next to the buttons there is normally only
    // the bare title bar. A wide strip can be dominated (row by row) by a
    // pill like "Restart to Update" that is wider than the empty gap, which
    // turned the whole overlay blue. A narrow strip is accepted only when it
    // is uniform (no pill, icon or tab inside); otherwise widen it, as before.
    for logical_w in [8.0_f32, 14.0, 48.0, 120.0, 220.0] {
        let narrow = logical_w <= 14.0;
        let start = (rect.left - (logical_w * scale).round() as i32).max(visible_left);
        if end <= start + if narrow { 4 } else { 12 } {
            continue;
        }
        if let Some(rows) =
            sample_verified_strip(target, start, end - 1, y_top, y_bot, rect.top, height)
        {
            if narrow && !rows_are_uniform(&rows) {
                continue;
            }
            let base = if narrow {
                median_color(&rows)
            } else {
                edge_band_base_color(&rows)
            };
            let clean = sanitize_row_profile(rows, base);
            return (base, true, Some(clean));
        }
    }

    // 3. Explicit DWM caption color (only when the app set a real color).
    if let Some(dwm) = dwm_caption_color(target) {
        return (dwm, false, None);
    }

    // 4. Last-resort theme fallback; keep `sampled_live = false` so we retry
    //    once the window paints and is unobstructed.
    (fallback_caption_bg(target), false, None)
}

/// Decides whether a freshly sampled caption color should replace the current
/// one. Returns the `(color, sampled_live)` pair to store.
///
/// * A fallback (non-live) sample never replaces a previously sampled live
///   color: this was the cause of the overlay background randomly turning
///   dark-gray / light-gray whenever the title bar was covered or unreadable.
/// * A live sample that is only marginally different is ignored (hysteresis),
///   so Mica/acrylic gradients and anti-aliasing don't cause color flicker.
fn resolve_bg(
    current: [u8; 3],
    current_live: bool,
    next: [u8; 3],
    next_live: bool,
) -> ([u8; 3], bool) {
    if current_live && (!next_live || color_distance(current, next) < BG_HYSTERESIS) {
        return (current, true);
    }
    (next, next_live)
}

fn color_distance(a: [u8; 3], b: [u8; 3]) -> i32 {
    (i32::from(a[0]) - i32::from(b[0])).abs()
        + (i32::from(a[1]) - i32::from(b[1])).abs()
        + (i32::from(a[2]) - i32::from(b[2])).abs()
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
        let mut flags = SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_HIDEWINDOW;
        let insert_after = if is_topmost(hwnd) {
            Some(HWND_NOTOPMOST)
        } else {
            flags |= SWP_NOZORDER;
            None
        };
        let _ = SetWindowPos(hwnd, insert_after, 0, 0, 0, 0, flags);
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

fn render_overlay(state: &OverlayState, style: Style) -> bool {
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
    let fade_w = (LEFT_FADE_WIDTH * state.scale).clamp(0.0, w_f * 0.12);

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
    let mut updated = false;
    unsafe {
        let screen = GetDC(None);
        if screen.is_invalid() {
            return false;
        }
        let memory = CreateCompatibleDC(Some(screen));
        let mut bits = std::ptr::null_mut();
        if let Ok(bitmap) =
            CreateDIBSection(Some(screen), &info, DIB_RGB_COLORS, &mut bits, None, 0)
            && !bits.is_null()
        {
            let previous = SelectObject(memory, bitmap.into());
            let pixels = std::slice::from_raw_parts_mut(bits.cast::<u32>(), (width * height) as usize);
            let row_colors = MANAGER.with_borrow(|mgr| {
                mgr.row_colors
                    .get(&state.target)
                    .filter(|rows| rows.len() == height as usize)
                    .cloned()
            });
            paint_pixels(
                pixels,
                width as usize,
                height as usize,
                state.bg_color,
                row_colors.as_deref(),
                corner_r,
                fade_w,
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
            match UpdateLayeredWindow(
                state.overlay,
                Some(screen),
                Some(&dst),
                Some(&size),
                Some(memory),
                Some(&src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            ) {
                Ok(()) => updated = true,
                Err(error) => {
                    debug_log(&format!(
                        "UpdateLayeredWindow failed for {:#x}: {error}",
                        state.target
                    ));
                }
            }
            SelectObject(memory, previous);
            let _ = DeleteObject(bitmap.into());
        }
        let _ = DeleteDC(memory);
        ReleaseDC(None, screen);
    }
    updated
}

#[allow(clippy::too_many_arguments)]
fn paint_pixels(
    pixels: &mut [u32],
    width: usize,
    height: usize,
    bg: [u8; 3],
    row_colors: Option<&[[u8; 3]]>,
    corner_r: f32,
    fade_w: f32,
    centers: [(f32, f32); 3],
    radius: f32,
    active: bool,
    show_glyphs: bool,
    pressed: Option<WindowControl>,
) {
    let w_f = width as f32;

    for y in 0..height {
        let [bg_r, bg_g, bg_b] = row_colors.and_then(|rows| rows.get(y)).copied().unwrap_or(bg);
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
            // Soft horizontal fade along the left edge so the overlay blends
            // seamlessly into the title bar with no hard vertical cut line.
            if fade_w > 0.0 && px < fade_w {
                let t = (px / fade_w).clamp(0.0, 1.0);
                // Smoothstep curve for a clean visual transition.
                bg_alpha *= t * t * (3.0 - 2.0 * t);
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

fn local_cursor(rect: RECT, lparam: LPARAM) -> (f32, f32) {
    let mut pt = POINT::default();
    // SAFETY: Read-only pointer query with stack output.
    if unsafe { GetCursorPos(&mut pt) }.is_ok() {
        ((pt.x - rect.left) as f32, (pt.y - rect.top) as f32)
    } else {
        cursor_xy(lparam)
    }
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
            let redraw = MANAGER.with_borrow_mut(|mgr| {
                let target = *mgr.by_overlay.get(&(hwnd.0 as isize))?;
                let style = mgr.style;
                let state = mgr.overlays.get_mut(&target)?;
                let (px, py) = local_cursor(state.rect, lparam);
                let w = (state.rect.right - state.rect.left) as f32;
                let h = (state.rect.bottom - state.rect.top) as f32;
                let hit = hit_test_button(w, h, state.scale, style, px, py)?;
                state.pressed = Some(hit);
                state.hovered = true;
                Some((*state, style))
            });
            if let Some((state, style)) = redraw {
                // Capture outside the RefCell borrow: Windows may synchronously
                // deliver WM_CAPTURECHANGED.
                // SAFETY: Captures mouse for our own live overlay HWND.
                unsafe {
                    SetCapture(hwnd);
                }
                render_overlay(&state, style);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            // Read and clear `pressed` BEFORE calling ReleaseCapture(): releasing
            // capture synchronously dispatches WM_CAPTURECHANGED, which would
            // otherwise clear `state.pressed` and silently swallow every click.
            let outcome = MANAGER.with_borrow_mut(|mgr| {
                let target = *mgr.by_overlay.get(&(hwnd.0 as isize))?;
                let style = mgr.style;
                let state = mgr.overlays.get_mut(&target)?;
                let pressed = state.pressed.take()?;
                let (px, py) = local_cursor(state.rect, lparam);
                let w = (state.rect.right - state.rect.left) as f32;
                let h = (state.rect.bottom - state.rect.top) as f32;
                let released = hit_test_button(w, h, state.scale, style, px, py);
                let action = (released == Some(pressed)).then_some((target, pressed));
                Some((*state, style, action))
            });
            // SAFETY: Releases capture owned by our overlay window, outside borrow.
            unsafe {
                if GetCapture() == hwnd {
                    let _ = ReleaseCapture();
                }
            }
            if let Some((state, style, action)) = outcome {
                render_overlay(&state, style);
                if let Some((target, control)) = action {
                    MANAGER.with_borrow_mut(|mgr| {
                        mgr.burst_until = Some(Instant::now() + CLICK_BURST);
                    });
                    request_fast_watchdog();
                    match control {
                        WindowControl::Close => {
                            let _ = tracker::request_close_window(target);
                        }
                        WindowControl::Minimize => {
                            // Pin the overlay before the window starts moving.
                            MANAGER.with_borrow_mut(|mgr| {
                                if let Some(slot) = mgr.overlays.get_mut(&target) {
                                    slot.minimizing_at = Some(Instant::now());
                                }
                            });
                            MINIMIZE_CLICK.set(Some((target, Instant::now())));
                            if LAG_DIAGNOSTICS {
                                debug_log(&format!("LAG minimize click on {target:#x} (timeline starts)"));
                            }
                            let _ = tracker::request_minimize_window(target);
                        }
                        WindowControl::Maximize => {
                            MAXIMIZE_CLICK.set(Some((target, Instant::now())));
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
            None,
            8.0,
            2.0,
            centers,
            radius,
            true,
            false,
            None,
        );
        // Very top-right pixel should be fully transparent (outside corner radius).
        assert_eq!(pixels[w - 1] >> 24, 0);
        // Far left edge fades smoothly from transparent.
        assert!((pixels[(h - 1) * w] >> 24) < 64);
        // Past the fade width (under the native caption buttons), fully opaque.
        assert_eq!(pixels[(h - 1) * w + 20] >> 24, 255);
    }

    #[test]
    fn narrow_strip_with_a_pill_is_not_uniform() {
        let dark = [24, 24, 24];
        assert!(rows_are_uniform(&vec![dark; 40]));
        let mut rows = vec![dark; 40];
        for row in &mut rows[8..32] {
            *row = [0, 122, 204];
        }
        assert!(!rows_are_uniform(&rows));
    }

    #[test]
    fn smooth_row_profile_replaces_isolated_outlier_but_keeps_gradient() {
        let rows = vec![[30, 30, 30], [240, 240, 240], [32, 32, 32], [40, 40, 40]];
        let smoothed = smooth_row_profile(rows);
        assert_eq!(smoothed[0], [30, 30, 30]);
        assert_eq!(smoothed[1], [31, 31, 31]);
        assert_eq!(smoothed[2], [32, 32, 32]);
        assert_eq!(smoothed[3], [40, 40, 40]);
    }

    #[test]
    fn edge_band_and_sanitize_ignore_bright_titlebar_pill_button() {
        let dark = [24, 24, 24];
        let blue = [0, 122, 204];
        let mut rows = vec![dark; 36];
        // Simulate a tall bright-blue "Restart to Update ->" pill in the middle.
        for row in &mut rows[8..28] {
            *row = blue;
        }
        let base = edge_band_base_color(&rows);
        assert_eq!(base, dark);
        let clean = sanitize_row_profile(rows, base);
        assert!(clean.iter().all(|&c| c == dark));
    }

    #[test]
    fn a_pill_reaching_the_bottom_edge_does_not_become_the_background() {
        let dark = [24, 24, 24];
        let blue = [0, 122, 204];
        let mut rows = vec![dark; 40];
        for row in &mut rows[6..40] {
            *row = blue;
        }
        assert_eq!(edge_band_base_color(&rows), dark);
    }

    #[test]
    fn caption_colour_slots_keep_active_and_inactive_apart() {
        assert_ne!(bg_slot(true), bg_slot(false));
        let mut cache: [Option<[u8; 3]>; 2] = [None, None];
        cache[bg_slot(true)] = Some([32, 32, 32]);
        assert_eq!(cache[bg_slot(false)], None);
        assert_eq!(cache[bg_slot(true)], Some([32, 32, 32]));
    }

    #[test]
    fn a_live_colour_survives_fallbacks_and_noise_but_not_real_changes() {
        let live = [32, 32, 32];
        // A fallback (not sampled live) never replaces a live colour.
        assert_eq!(resolve_bg(live, true, [243, 243, 243], false), (live, true));
        // Noise below the hysteresis is ignored.
        assert_eq!(resolve_bg(live, true, [36, 33, 32], true), (live, true));
        // A real change (a theme switch) is accepted.
        let light = [243, 243, 243];
        assert_eq!(resolve_bg(live, true, light, true), (light, true));
        // Without a live colour yet, anything is better than nothing.
        assert_eq!(resolve_bg(live, false, light, false), (light, false));
    }

    #[test]
    fn rect_comparison_sees_every_edge() {
        let a = RECT { left: 1, top: 2, right: 30, bottom: 40 };
        assert!(same_rect(a, a));
        for moved in [
            RECT { left: 2, ..a },
            RECT { top: 3, ..a },
            RECT { right: 31, ..a },
            RECT { bottom: 41, ..a },
        ] {
            assert!(!same_rect(a, moved));
        }
    }

    #[test]
    fn sync_guard_blocks_reentrancy_and_releases_on_drop() {
        let guard = enter_sync(false);
        assert!(guard.is_some());
        assert!(enter_sync(true).is_none());
        let pending = MANAGER.with_borrow(|mgr| mgr.pending_reconcile);
        assert!(pending);
        drop(guard);
        assert!(!MANAGER.with_borrow(|mgr| mgr.busy));
        assert!(!MANAGER.with_borrow(|mgr| mgr.pending_reconcile));
        // Clean up any fast_until set by Drop.
        MANAGER.with_borrow_mut(|mgr| mgr.fast_until = None);
    }

    #[test]
    fn desktop_visibility_change_only_marks_dirty_when_enabled() {
        MANAGER.with_borrow_mut(|mgr| {
            mgr.style.enabled = false;
            mgr.desktop_dirty = false;
        });
        on_desktop_visibility_changed();
        assert!(!MANAGER.with_borrow(|mgr| mgr.desktop_dirty));
        MANAGER.with_borrow_mut(|mgr| mgr.style.enabled = true);
        on_desktop_visibility_changed();
        assert!(MANAGER.with_borrow(|mgr| mgr.desktop_dirty));
        MANAGER.with_borrow_mut(|mgr| {
            mgr.style.enabled = false;
            mgr.desktop_dirty = false;
        });
    }

    #[test]
    fn transient_ineligibility_waits_before_hiding_visible_overlay() {
        assert!(!should_hide_for_eligibility(true, true, 1));
        assert!(should_hide_for_eligibility(true, true, MAX_TRANSIENT_INELIGIBLE_SYNCS));
        assert!(should_hide_for_eligibility(true, false, 1));
        assert!(should_hide_for_eligibility(false, true, 1));
    }

    #[test]
    fn is_our_overlay_tracks_by_overlay_map() {
        let fake = HWND(0x1234_5678 as *mut _);
        assert!(!is_our_overlay(fake));
        MANAGER.with_borrow_mut(|mgr| {
            mgr.by_overlay.insert(fake.0 as isize, 1);
        });
        assert!(is_our_overlay(fake));
        MANAGER.with_borrow_mut(|mgr| {
            mgr.by_overlay.remove(&(fake.0 as isize));
        });
        assert!(!is_our_overlay(fake));
    }

    #[test]
    fn color_sample_hold_blocks_until_expiry() {
        let now = Instant::now();
        assert!(sampling_allowed_at(None, now));
        assert!(!sampling_allowed_at(Some(now + Duration::from_millis(50)), now));
        assert!(sampling_allowed_at(Some(now), now));
    }

    #[test]
    fn minimize_hide_waits_for_window_gone_or_timeout() {
        assert!(!should_hide_minimizing(false, Duration::from_millis(40), false));
        // Gone, but still inside the grace period: stay up.
        assert!(!should_hide_minimizing(true, Duration::from_millis(0), false));
        assert!(should_hide_minimizing(true, MINIMIZE_GRACE, false));
        // Not gone: never hidden by the timeout alone.
        assert!(!should_hide_minimizing(false, MINIMIZE_HIDE_TIMEOUT, false));
        // A flight-pinned overlay outlives the normal 250 ms timeout.
        assert!(!should_hide_minimizing(false, MINIMIZE_HIDE_TIMEOUT, true));
        assert!(should_hide_minimizing(false, FLIGHT_PIN_TIMEOUT, true));
    }

    #[test]
    fn paint_patch_onto_image_draws_opaque_traffic_lights_at_target_rect() {
        let patch = CapturePatch {
            rect: RECT {
                left: 100,
                top: 10,
                right: 238,
                bottom: 42,
            },
            scale: 1.0,
            maximized: true,
            active: true,
            bg_color: [24, 24, 24],
            row_colors: None,
            style: Style {
                enabled: true,
                diameter: 12,
                spacing: 8,
            },
        };
        let mut image = IconImage {
            width: 240,
            height: 60,
            bgra: vec![255; 240 * 60 * 4],
        };
        paint_patch_onto_image(&patch, &mut image, (0, 0));
        // Inside the right-side traffic-light strip (past the 2px fade), native
        // white pixels are replaced by the dark patch background.
        let idx = (20 * 240 + 120) * 4;
        assert_eq!(&image.bgra[idx..idx + 4], &[24, 24, 24, 255]);
        // Pixels outside the patch rect remain untouched.
        let outside = (20 * 240 + 10) * 4;
        assert_eq!(&image.bgra[outside..outside + 4], &[255, 255, 255, 255]);
    }
}