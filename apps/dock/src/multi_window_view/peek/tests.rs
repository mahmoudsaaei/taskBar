use super::*;

#[test]
fn hover_dwell_has_one_attempt_and_cancels_on_exit_or_target_change() {
    let start = Instant::now();
    let mut dwell = Dwell::default();
    assert!(dwell.target(Some(1), start));
    assert_eq!(dwell.due(start + DWELL / 2), None);
    assert!(!dwell.target(Some(1), start + DWELL / 2));
    assert_eq!(dwell.due(start + DWELL), Some(1));
    // A failed or successful attempt must do no more work while stationary.
    assert_eq!(dwell.due(start + DWELL * 100), None);
    assert!(dwell.target(Some(2), start + DWELL));
    assert_eq!(dwell.due(start + DWELL), None);
    assert!(dwell.target(None, start + DWELL));
    assert_eq!(dwell.due(start + DWELL * 100), None);
    assert!(dwell.target(Some(2), start + DWELL * 100));
    assert_eq!(dwell.due(start + DWELL * 101), Some(2));
}

#[test]
fn minimized_placement_uses_its_own_monitor_work_area_and_tool_window_coordinates() {
    for info in [
        MONITORINFO {
            rcMonitor: RECT {
                left: -1920,
                top: 0,
                right: 0,
                bottom: 1080,
            },
            rcWork: RECT {
                left: -1880,
                top: 30,
                right: 0,
                bottom: 1040,
            },
            ..Default::default()
        },
        MONITORINFO {
            rcMonitor: RECT {
                left: 0,
                top: -1200,
                right: 1600,
                bottom: 0,
            },
            rcWork: RECT {
                left: 0,
                top: -1170,
                right: 1600,
                bottom: 0,
            },
            ..Default::default()
        },
    ] {
        let normal = RECT {
            left: info.rcMonitor.left + 100,
            top: info.rcMonitor.top + 100,
            right: info.rcMonitor.left + 900,
            bottom: info.rcMonitor.top + 700,
        };
        assert_eq!(workspace_rect(normal, info, true), normal);
        let rect = workspace_rect(normal, info, false);
        assert_eq!(
            rect.left - normal.left,
            info.rcWork.left - info.rcMonitor.left
        );
        assert_eq!(rect.top - normal.top, info.rcWork.top - info.rcMonitor.top);
        assert_eq!(rect.right - rect.left, normal.right - normal.left);
    }
}

#[test]
#[ignore = "Owned offscreen sources and picker only; synthetic hover, no pointer or focus changes"]
fn native_picker_reuses_one_peek_and_cancels_on_leave_escape_and_window_list_changes() -> Result<()>
{
    use std::collections::HashMap;
    use windows::Win32::System::WinRT::{
        CreateDispatcherQueueController, DQTAT_COM_STA, DQTYPE_THREAD_CURRENT,
        DispatcherQueueOptions,
    };
    use windows::Win32::UI::WindowsAndMessaging::{SWP_NOMOVE, SWP_NOSIZE};
    struct Owned(HWND);
    impl Drop for Owned {
        fn drop(&mut self) {
            unsafe {
                let _ = DestroyWindow(self.0);
            }
        }
    }
    let _queue = unsafe {
        CreateDispatcherQueueController(DispatcherQueueOptions {
            dwSize: size_of::<DispatcherQueueOptions>() as u32,
            threadType: DQTYPE_THREAD_CURRENT,
            apartmentType: DQTAT_COM_STA,
        })
    }?;
    let gfx = Gfx::new()?;
    let source = Owned(unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("STATIC"),
            w!(""),
            WS_POPUP,
            -32000,
            -32000,
            400,
            280,
            None,
            None,
            None,
            None,
        )?
    });
    unsafe {
        SetWindowPos(
            source.0,
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        )?;
    }
    let mut view = MultiWindowView::show(
        &gfx,
        "peek-test".into(),
        vec![source.0.0 as isize],
        &Anchor {
            screen: RECT {
                left: -32000,
                top: -32000,
                right: -30800,
                bottom: -31200,
            },
            icon: RECT {
                left: -31500,
                top: -31300,
                right: -31450,
                bottom: -31250,
            },
            edge: DockEdge::Bottom,
        },
        1.0,
        Theme::new(crate::appearance::current()),
    )?;
    view.animated = false;
    let card = view.layout.cards[0];
    let local = POINT {
        x: (card.left + card.right) / 2,
        y: (card.top + card.bottom) / 2,
    };
    let point = POINT {
        x: local.x + view.layout.bounds.left,
        y: local.y + view.layout.bounds.top,
    };
    let remembered = HashMap::new();
    let start = Instant::now();
    view.sync_peek_at(point, start, &remembered);
    assert!(view.peek.is_none());
    view.sync_peek_at(point, start + DWELL, &remembered);
    let hwnd = view
        .peek
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("peek did not open"))?
        .hwnd;
    for _ in 0..30 {
        view.sync_peek_at(point, start + DWELL * 2, &remembered);
    }
    assert_eq!(view.peek.as_ref().map(|preview| preview.hwnd), Some(hwnd));
    view.sync_peek_at(
        POINT {
            x: view.layout.bounds.left - 1,
            y: view.layout.bounds.top,
        },
        start + DWELL * 2,
        &remembered,
    );
    assert!(view.peek.is_none());
    assert!(!unsafe { IsWindow(Some(hwnd)) }.as_bool());
    view.sync_peek_at(point, start + DWELL * 3, &remembered);
    view.sync_peek_at(point, start + DWELL * 4, &remembered);
    assert!(view.peek.is_some());
    assert!(!view.tick_at(point, view.foreground, true, false, start + DWELL * 4)?);
    assert!(view.peek.is_none());
    view.sync_peek_at(point, start + DWELL * 5, &remembered);
    view.sync_peek_at(point, start + DWELL * 6, &remembered);
    assert!(view.peek.is_some());
    assert!(!view.sync_windows(&gfx, vec![])?);
    assert!(view.peek.is_none());
    Ok(())
}

#[test]
#[ignore = "Own offscreen windows/DWM only; no user input, app activation or window changes"]
fn native_peek_releases_its_window_and_thumbnail_without_touching_sources() -> Result<()> {
    use windows::Win32::System::Threading::{
        GR_GDIOBJECTS, GR_USEROBJECTS, GetCurrentProcess, GetGuiResources,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowRect, SW_SHOWMINNOACTIVE, SW_SHOWNOACTIVATE, ShowWindow,
        WS_OVERLAPPEDWINDOW,
    };
    struct Owned(HWND);
    impl Drop for Owned {
        fn drop(&mut self) {
            unsafe {
                let _ = DestroyWindow(self.0);
            }
        }
    }
    let source = Owned(unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("STATIC"),
            w!("Muelle peek test"),
            WS_OVERLAPPEDWINDOW,
            -32000,
            -32000,
            400,
            280,
            None,
            None,
            None,
            None,
        )?
    });
    let picker = Owned(unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
            w!("STATIC"),
            w!("Muelle picker test"),
            WS_POPUP,
            -32000,
            -31500,
            216,
            152,
            None,
            None,
            None,
            None,
        )?
    });
    unsafe {
        let _ = ShowWindow(source.0, SW_SHOWNOACTIVATE);
        let _ = ShowWindow(picker.0, SW_SHOWNOACTIVATE);
    }
    let rect = RECT {
        left: -32000,
        top: -32000,
        right: -31600,
        bottom: -31720,
    };
    drop(Preview::at(source.0.0 as isize, picker.0, rect)?);
    let resources = || unsafe {
        (
            GetGuiResources(GetCurrentProcess(), GR_USEROBJECTS),
            GetGuiResources(GetCurrentProcess(), GR_GDIOBJECTS),
        )
    };
    let baseline = resources();
    for minimized in [false, true] {
        if minimized {
            unsafe {
                let _ = ShowWindow(source.0, SW_SHOWMINNOACTIVE);
            }
        }
        let mut before = RECT::default();
        unsafe {
            GetWindowRect(source.0, &mut before)?;
        }
        for _ in 0..12 {
            let preview = Preview::at(source.0.0 as isize, picker.0, rect)?;
            let hwnd = preview.hwnd;
            assert!(unsafe { IsWindowVisible(hwnd) }.as_bool());
            assert_eq!(
                unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32 & WS_EX_NOACTIVATE.0,
                WS_EX_NOACTIVATE.0
            );
            assert_ne!(unsafe { GetForegroundWindow() }, hwnd);
            assert_eq!(unsafe { IsIconic(source.0) }.as_bool(), minimized);
            let mut current = RECT::default();
            unsafe {
                GetWindowRect(source.0, &mut current)?;
            }
            assert_eq!(current, before);
            assert_eq!(
                unsafe { proc(hwnd, WM_NCHITTEST, WPARAM(0), LPARAM(0)) },
                LRESULT(HTTRANSPARENT as isize)
            );
            drop(preview);
            assert!(!unsafe { IsWindow(Some(hwnd)) }.as_bool());
        }
    }
    let after = resources();
    assert!(
        after.0 <= baseline.0 + 1,
        "USER handles grew: {baseline:?} -> {after:?}"
    );
    assert!(
        after.1 <= baseline.1 + 1,
        "GDI handles grew: {baseline:?} -> {after:?}"
    );
    // A closed HWND must fail cleanly and never activate another window.
    let raw = source.0;
    drop(source);
    assert!(Preview::show(raw.0 as isize, picker.0, None).is_err());
    Ok(())
}

#[test]
#[ignore = "Briefly shows two small owned test windows and samples only their pixels; never activates user apps"]
fn native_peek_pixels_follow_the_source_without_a_capture_or_repaint_loop() -> Result<()> {
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        SetThreadDpiAwarenessContext,
    };
    use windows::Win32::{
        Graphics::{
            Dwm::DwmFlush,
            Gdi::{
                BLACK_BRUSH, FillRect, GetDC, GetPixel, GetStockObject, HBRUSH, ReleaseDC,
                WHITE_BRUSH,
            },
        },
        UI::WindowsAndMessaging::{SW_SHOWNOACTIVATE, ShowWindow, WINDOW_STYLE, WindowFromPoint},
    };
    struct Owned(HWND);
    impl Drop for Owned {
        fn drop(&mut self) {
            unsafe {
                let _ = DestroyWindow(self.0);
            }
        }
    }
    struct Dpi(DPI_AWARENESS_CONTEXT);
    impl Drop for Dpi {
        fn drop(&mut self) {
            unsafe {
                SetThreadDpiAwarenessContext(self.0);
            }
        }
    }
    let _dpi =
        Dpi(unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) });
    let monitor =
        muelle_shell::system::primary_monitor().ok_or_else(|| anyhow::anyhow!("monitor"))?;
    let left = monitor.screen.left + 48;
    let top = monitor.screen.top + 80;
    let source = Owned(unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
            w!("STATIC"),
            w!(""),
            WS_POPUP | WINDOW_STYLE(6),
            left,
            top,
            100,
            70,
            None,
            None,
            None,
            None,
        )?
    });
    let picker = Owned(unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
            w!("STATIC"),
            w!(""),
            WS_POPUP,
            left,
            top + 100,
            100,
            70,
            None,
            None,
            None,
            None,
        )?
    });
    unsafe {
        let _ = ShowWindow(source.0, SW_SHOWNOACTIVATE);
        let _ = ShowWindow(picker.0, SW_SHOWNOACTIVATE);
    }
    let rect = RECT {
        left: left + 150,
        top,
        right: left + 250,
        bottom: top + 70,
    };
    // Test binaries can inherit STARTUPINFO(SW_HIDE). Unlike the first
    // ShowWindow call, SetWindowPos(SHOWWINDOW) cannot silently honor that
    // launch flag instead of showing our source.
    unsafe {
        SetWindowPos(
            source.0,
            Some(HWND_TOPMOST),
            left,
            top,
            100,
            70,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        )?;
    }
    assert!(unsafe { IsWindowVisible(source.0) }.as_bool());
    let _preview = Preview::at(source.0.0 as isize, picker.0, rect)?;
    let sample = || {
        let dc = unsafe { GetDC(None) };
        let color = unsafe { GetPixel(dc, rect.left + 50, rect.top + 35) };
        unsafe {
            let _ = ReleaseDC(None, dc);
        }
        color.0
    };
    // Only repaint our own source; the same DWM relationship must deliver
    // both colors itself without an update call on the preview.
    for (brush, expected) in [(WHITE_BRUSH, 0x00ff_ffff), (BLACK_BRUSH, 0)] {
        unsafe {
            let dc = GetDC(Some(source.0));
            FillRect(
                dc,
                &RECT {
                    left: 0,
                    top: 0,
                    right: 100,
                    bottom: 70,
                },
                HBRUSH(GetStockObject(brush).0),
            );
            let _ = ReleaseDC(Some(source.0), dc);
        }
        let until = Instant::now() + Duration::from_millis(500);
        loop {
            unsafe {
                DwmFlush()?;
            }
            if sample() == expected {
                break;
            }
            if Instant::now() >= until {
                let dc = unsafe { GetDC(None) };
                let source_pixel = unsafe { GetPixel(dc, left + 50, top + 35) }.0;
                unsafe {
                    let _ = ReleaseDC(None, dc);
                }
                let mut cloak = 0u32;
                let _ = unsafe {
                    DwmGetWindowAttribute(source.0, DWMWA_CLOAKED, (&raw mut cloak).cast(), 4)
                };
                let hit = unsafe {
                    WindowFromPoint(POINT {
                        x: left + 50,
                        y: top + 35,
                    })
                };
                anyhow::bail!(
                    "preview pixels did not follow source: {:x} != {expected:x}; source={source_pixel:x}; cloak={cloak}; hit={hit:?} expected={:?}; pos={left},{top}",
                    sample(),
                    source.0
                );
            }
        }
    }
    Ok(())
}
