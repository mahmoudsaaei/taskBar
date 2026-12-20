//! Connected display identities, queried on configuration/display events only.
use super::{Monitor, monitor_info};
use windows::{
    Win32::{
        Foundation::{LPARAM, RECT},
        Graphics::Gdi::{
            DISPLAY_DEVICE_ACTIVE, DISPLAY_DEVICEW, EnumDisplayDevicesW, EnumDisplayMonitors,
            GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW,
        },
        UI::{
            HiDpi::{
                DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
                SetThreadDpiAwarenessContext,
            },
            WindowsAndMessaging::{EDD_GET_DEVICE_INTERFACE_NAME, MONITORINFOF_PRIMARY},
        },
    },
    core::{BOOL, PCWSTR},
};

pub struct Display {
    /// OS monitor interface identity, not its temporary enumeration index.
    pub id: String,
    pub name: String,
    pub monitor: Monitor,
    pub primary: bool,
}

struct DpiContext(DPI_AWARENESS_CONTEXT);
impl Drop for DpiContext {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            // SAFETY: Restore only this thread's previous, valid DPI context.
            unsafe {
                SetThreadDpiAwarenessContext(self.0);
            }
        }
    }
}

fn text(value: &[u16]) -> String {
    String::from_utf16_lossy(&value[..value.iter().position(|c| *c == 0).unwrap_or(value.len())])
}

fn describe(handle: HMONITOR) -> Option<Display> {
    // SAFETY: Correctly sized local outputs; all calls are synchronous/read-only.
    unsafe {
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if !GetMonitorInfoW(handle, &mut info.monitorInfo).as_bool() {
            return None;
        }
        let mut device = DISPLAY_DEVICEW {
            cb: size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        let mut found = false;
        for index in 0..64 {
            if !EnumDisplayDevicesW(
                PCWSTR(info.szDevice.as_ptr()),
                index,
                &mut device,
                EDD_GET_DEVICE_INTERFACE_NAME,
            )
            .as_bool()
            {
                break;
            }
            if device.StateFlags.contains(DISPLAY_DEVICE_ACTIVE) {
                found = true;
                break;
            }
        }
        if !found {
            return None;
        }
        let id = text(&device.DeviceID);
        // An unidentified virtual display must not be saved as an unstable index.
        if id.is_empty() {
            return None;
        }
        let name = text(&device.DeviceString);
        Some(Display {
            id,
            name,
            monitor: monitor_info(handle)?,
            primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
        })
    }
}

#[must_use]
pub fn connected() -> Vec<Display> {
    // Worker/test threads may otherwise virtualize 125% displays to 96 DPI.
    // SAFETY: Scoped thread context; no process or display settings are changed.
    let _dpi = DpiContext(unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
    });
    unsafe extern "system" fn append(handle: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        // SAFETY: EnumDisplayMonitors owns the callback lifetime; the caller owns
        // the vector. There is no callback retained after enumeration returns.
        let displays = unsafe { &mut *(data.0 as *mut Vec<Display>) };
        if displays.len() < 64
            && let Some(display) = describe(handle)
        {
            displays.push(display);
        }
        BOOL(1)
    }
    let mut displays = Vec::new();
    // SAFETY: The synchronous callback receives a live, exclusively owned vector.
    if !unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(append),
            LPARAM((&raw mut displays) as isize),
        )
    }
    .as_bool()
    {
        displays.clear();
    }
    displays
}

/// Missing hardware leaves the saved preference intact; the caller falls back
/// to the primary monitor until Windows reports that device connected again.
#[must_use]
pub fn selected(displays: &[Display], id: &str) -> Option<Monitor> {
    displays
        .iter()
        .find(|display| display.id.eq_ignore_ascii_case(id))
        .map(|display| display.monitor)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn display(id: &str, x: i32) -> Display {
        Display {
            id: id.into(),
            name: "Display".into(),
            primary: false,
            monitor: Monitor {
                screen: RECT {
                    left: x,
                    top: 0,
                    right: x + 1920,
                    bottom: 1080,
                },
                work_left: x,
                work_top: 0,
                work_right: x + 1920,
                work_bottom: 1080,
                scale: 1.0,
            },
        }
    }

    #[test]
    fn preference_tracks_identity_after_rearrangement_and_survives_disconnect() {
        let id = "monitor-b";
        let connected = [display("monitor-a", 0), display(id, -1920)];
        assert_eq!(
            selected(&connected, "MONITOR-B").map(|m| m.screen.left),
            Some(-1920)
        );
        let rearranged = [display("monitor-a", -1920), display(id, 1920)];
        assert_eq!(selected(&rearranged, id).map(|m| m.screen.left), Some(1920));
        assert!(selected(&[display("monitor-a", 1920)], id).is_none());
        assert_eq!(selected(&rearranged, id).map(|m| m.screen.left), Some(1920));
    }

    #[test]
    #[ignore = "Read-only enumeration of connected Windows displays"]
    fn native_display_identities_are_unique_and_resolvable() {
        let displays = connected();
        for (index, display) in displays.iter().enumerate() {
            assert!(!display.id.is_empty());
            assert!(display.monitor.screen.right > display.monitor.screen.left);
            assert!(
                displays[..index]
                    .iter()
                    .all(|other| !other.id.eq_ignore_ascii_case(&display.id))
            );
            assert_eq!(selected(&displays, &display.id), Some(display.monitor));
            eprintln!(
                "display: {} ({}x{}), scale {}",
                display.name,
                display.monitor.screen.right - display.monitor.screen.left,
                display.monitor.screen.bottom - display.monitor.screen.top,
                display.monitor.scale
            );
        }
        eprintln!("{} identified display(s)", displays.len());
    }
}
