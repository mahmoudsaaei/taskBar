//! Full-size DWM stand-in. Only our HWND changes; the source is never restored,
//! activated, moved or messaged. DWM maintains its pixels without capture loops.
use super::*;
use windows::Win32::{
    Graphics::{
        Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
        Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow},
    },
    UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetWindowLongW, GetWindowPlacement, HTTRANSPARENT, IsIconic, IsWindow,
        IsWindowVisible, LWA_ALPHA, SetLayeredWindowAttributes, WINDOWPLACEMENT, WM_NCHITTEST,
        WPF_RESTORETOMAXIMIZED, WS_EX_LAYERED, WS_EX_TRANSPARENT,
    },
};

const DWELL: Duration = Duration::from_millis(250);

#[derive(Default)]
pub(super) struct Dwell {
    target: Option<isize>,
    entered: Option<Instant>,
    attempted: bool,
}

impl Dwell {
    pub fn target(&mut self, target: Option<isize>, now: Instant) -> bool {
        if self.target == target {
            return false;
        }
        self.target = target;
        self.entered = target.map(|_| now);
        self.attempted = false;
        true
    }

    /// One attempt per uninterrupted hover, including failures. No retry loop.
    pub fn due(&mut self, now: Instant) -> Option<isize> {
        if self.attempted || now.saturating_duration_since(self.entered?) < DWELL {
            return None;
        }
        self.attempted = true;
        self.target
    }
}

fn workspace_rect(rect: RECT, info: MONITORINFO, tool: bool) -> RECT {
    let (dx, dy) = if tool {
        (0, 0)
    } else {
        (
            info.rcWork.left - info.rcMonitor.left,
            info.rcWork.top - info.rcMonitor.top,
        )
    };
    RECT {
        left: rect.left + dx,
        top: rect.top + dy,
        right: rect.right + dx,
        bottom: rect.bottom + dy,
    }
}

fn bounds(source: HWND, remembered: Option<RECT>) -> Result<RECT> {
    // These queries do not send synchronous messages to the source's UI thread.
    anyhow::ensure!(
        unsafe { IsWindow(Some(source)) }.as_bool() && unsafe { IsWindowVisible(source) }.as_bool(),
        "preview source disappeared"
    );
    let mut cloak = 0u32;
    let cloaked = unsafe {
        DwmGetWindowAttribute(
            source,
            DWMWA_CLOAKED,
            (&raw mut cloak).cast(),
            size_of::<u32>() as u32,
        )
    };
    anyhow::ensure!(
        cloaked.is_err() || cloak == 0,
        "preview source is on another desktop"
    );
    let rect = if unsafe { IsIconic(source) }.as_bool() {
        let mut placement = WINDOWPLACEMENT {
            length: size_of::<WINDOWPLACEMENT>() as u32,
            ..Default::default()
        };
        unsafe { GetWindowPlacement(source, &mut placement) }?;
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        anyhow::ensure!(
            unsafe {
                GetMonitorInfoW(
                    MonitorFromWindow(source, MONITOR_DEFAULTTONEAREST),
                    &mut info,
                )
            }
            .as_bool(),
            "preview monitor disappeared"
        );
        if placement.flags.0 & WPF_RESTORETOMAXIMIZED.0 != 0 {
            info.rcWork
        } else if let Some(rect) = remembered {
            // A snapped window's normal placement can still be its pre-snap rect.
            rect
        } else {
            let tool =
                unsafe { GetWindowLongW(source, GWL_EXSTYLE) } as u32 & WS_EX_TOOLWINDOW.0 != 0;
            workspace_rect(placement.rcNormalPosition, info, tool)
        }
    } else {
        tracker::screen_rect(source.0 as isize)
            .ok_or_else(|| anyhow::anyhow!("preview geometry unavailable"))?
            .0
    };
    anyhow::ensure!(
        rect.right > rect.left && rect.bottom > rect.top,
        "empty preview geometry"
    );
    Ok(rect)
}

pub(super) struct Preview {
    hwnd: HWND,
    thumbnails: Thumbnails,
}

impl Preview {
    pub fn show(source: isize, picker: HWND, remembered: Option<RECT>) -> Result<Self> {
        let rect = bounds(HWND(source as *mut _), remembered)?;
        Self::at(source, picker, rect)
    }

    fn at(source: isize, picker: HWND, rect: RECT) -> Result<Self> {
        let instance = unsafe { GetModuleHandleW(None) }?;
        let class = w!("MuelleWindowPeek");
        unsafe {
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(proc),
                hInstance: instance.into(),
                lpszClassName: class,
                ..Default::default()
            });
        }
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE
                    | WS_EX_TOOLWINDOW
                    | WS_EX_TOPMOST
                    | WS_EX_NOREDIRECTIONBITMAP
                    | WS_EX_LAYERED
                    | WS_EX_TRANSPARENT,
                class,
                w!(""),
                WS_POPUP,
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
                None,
                None,
                Some(instance.into()),
                None,
            )
        }?;
        // From here, failures release both the DWM relationship and our window.
        let mut preview = Self {
            hwnd,
            thumbnails: Thumbnails::new(hwnd),
        };
        unsafe {
            SetLayeredWindowAttributes(
                hwnd,
                windows::Win32::Foundation::COLORREF(0),
                255,
                LWA_ALPHA,
            )?;
        }
        preview.thumbnails.sync(&[source]);
        let placed = preview.thumbnails.place_preview(
            source,
            RECT {
                left: 0,
                top: 0,
                right: rect.right - rect.left,
                bottom: rect.bottom - rect.top,
            },
            255,
        );
        anyhow::ensure!(placed.is_some(), "DWM preview unavailable");
        // Insert below the picker so neither its controls nor its mouse target
        // are obscured. No source HWND is ever passed to SetWindowPos.
        unsafe {
            SetWindowPos(
                hwnd,
                Some(picker),
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )?;
        }
        Ok(preview)
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        self.thumbnails.sync(&[]);
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        _ => unsafe { DefWindowProcW(hwnd, msg, w, l) },
    }
}

#[cfg(test)]
mod tests;
