//! Real COM ABI with an owned fake desktop; no user wallpaper is changed.
use super::*;
use std::{cell::RefCell, rc::Rc};
use windows::{
    Win32::{
        Foundation::{COLORREF, E_FAIL, E_NOTIMPL, E_OUTOFMEMORY, RECT},
        System::Com::CoTaskMemAlloc,
        UI::Shell::{
            DESKTOP_SLIDESHOW_DIRECTION, DESKTOP_SLIDESHOW_STATE, DESKTOP_WALLPAPER_POSITION,
            IDesktopWallpaper_Impl,
        },
    },
    core::{BOOL, Ref, Result as WinResult, implement},
};

#[derive(Default)]
struct State {
    items: Option<IShellItemArray>,
    status: DESKTOP_SLIDESHOW_STATE,
    options: DESKTOP_SLIDESHOW_OPTIONS,
    tick: u32,
    current: Vec<PathBuf>,
    applied: Vec<(String, String)>,
    reject: bool,
}

#[implement(IDesktopWallpaper)]
struct Desktop(Rc<RefCell<State>>);

fn text(value: &str) -> WinResult<PWSTR> {
    let units: Vec<_> = value.encode_utf16().chain(Some(0)).collect();
    let pointer = unsafe { CoTaskMemAlloc(units.len() * 2) }.cast::<u16>();
    if pointer.is_null() {
        return Err(E_OUTOFMEMORY.into());
    }
    unsafe {
        std::ptr::copy_nonoverlapping(units.as_ptr(), pointer, units.len());
    }
    Ok(PWSTR(pointer))
}

impl IDesktopWallpaper_Impl for Desktop_Impl {
    fn SetWallpaper(&self, monitor: &PCWSTR, path: &PCWSTR) -> WinResult<()> {
        self.0
            .borrow_mut()
            .applied
            .push((unsafe { monitor.to_string()? }, unsafe {
                path.to_string()?
            }));
        Ok(())
    }
    fn GetWallpaper(&self, monitor: &PCWSTR) -> WinResult<PWSTR> {
        let index = unsafe { monitor.to_string()? }
            .parse::<usize>()
            .map_err(|_| windows::core::Error::from(E_FAIL))?;
        text(&self.0.borrow().current[index].to_string_lossy())
    }
    fn GetMonitorDevicePathAt(&self, index: u32) -> WinResult<PWSTR> {
        text(&index.to_string())
    }
    fn GetMonitorDevicePathCount(&self) -> WinResult<u32> {
        Ok(self.0.borrow().current.len() as u32)
    }
    fn GetMonitorRECT(&self, _: &PCWSTR) -> WinResult<RECT> {
        Err(E_NOTIMPL.into())
    }
    fn SetBackgroundColor(&self, _: COLORREF) -> WinResult<()> {
        Err(E_NOTIMPL.into())
    }
    fn GetBackgroundColor(&self) -> WinResult<COLORREF> {
        Err(E_NOTIMPL.into())
    }
    fn SetPosition(&self, _: DESKTOP_WALLPAPER_POSITION) -> WinResult<()> {
        Err(E_NOTIMPL.into())
    }
    fn GetPosition(&self) -> WinResult<DESKTOP_WALLPAPER_POSITION> {
        Err(E_NOTIMPL.into())
    }
    fn SetSlideshow(&self, items: Ref<IShellItemArray>) -> WinResult<()> {
        let mut state = self.0.borrow_mut();
        if state.reject {
            return Err(E_FAIL.into());
        }
        state.items = Some(items.ok()?.clone());
        state.status = DSS_SLIDESHOW;
        Ok(())
    }
    fn GetSlideshow(&self) -> WinResult<IShellItemArray> {
        self.0.borrow().items.clone().ok_or_else(|| E_FAIL.into())
    }
    fn SetSlideshowOptions(&self, options: DESKTOP_SLIDESHOW_OPTIONS, tick: u32) -> WinResult<()> {
        let mut state = self.0.borrow_mut();
        state.options = options;
        state.tick = tick;
        Ok(())
    }
    fn GetSlideshowOptions(
        &self,
        options: *mut DESKTOP_SLIDESHOW_OPTIONS,
        tick: *mut u32,
    ) -> WinResult<()> {
        let state = self.0.borrow();
        unsafe {
            *options = state.options;
            *tick = state.tick;
        }
        Ok(())
    }
    fn AdvanceSlideshow(&self, _: &PCWSTR, _: DESKTOP_SLIDESHOW_DIRECTION) -> WinResult<()> {
        Err(E_NOTIMPL.into())
    }
    fn GetStatus(&self) -> WinResult<DESKTOP_SLIDESHOW_STATE> {
        Ok(self.0.borrow().status)
    }
    fn Enable(&self, _: BOOL) -> WinResult<()> {
        Err(E_NOTIMPL.into())
    }
}

#[test]
fn fresh_windows_timing_defaults_to_four_minutes_but_existing_preferences_are_preserved()
-> Result<(), String> {
    let _apartment = Apartment::new()?;
    let root = Directory::new();
    let state = Rc::new(RefCell::new(State::default()));
    let desktop: IDesktopWallpaper = Desktop(state.clone()).into();
    assert_eq!(snapshot(&desktop, &root.0)?.interval_minutes, 4);
    state.borrow_mut().tick = 180_000;
    assert_eq!(snapshot(&desktop, &root.0)?.interval_minutes, 3);
    Ok(())
}

#[test]
fn native_activation_preserves_previous_timing_on_rejection_and_freezes_each_screen()
-> Result<(), String> {
    let _apartment = Apartment::new()?;
    let root = Directory::new();
    let paths: Vec<_> = [1, 2]
        .into_iter()
        .map(|id| cache::materialize(entry(id)?, &root.0, fetch))
        .collect::<Result<_, _>>()?;
    let state = Rc::new(RefCell::new(State {
        tick: 120_000,
        current: paths.clone(),
        reject: true,
        ..Default::default()
    }));
    let desktop: IDesktopWallpaper = Desktop(state.clone()).into();
    assert!(start(&desktop, &paths, 600_000).is_err());
    assert_eq!(state.borrow().tick, 120_000);
    assert_eq!(state.borrow().options, DESKTOP_SLIDESHOW_OPTIONS::default());
    assert!(!snapshot(&desktop, &root.0)?.enabled);
    state.borrow_mut().reject = false;
    start(&desktop, &paths, 600_000)?;
    assert!(snapshot(&desktop, &root.0)?.enabled);
    assert_eq!(snapshot(&desktop, &root.0)?.interval_minutes, 10);
    assert!(!snapshot(&desktop, &root.0.join("unrelated"))?.enabled);
    assert!(freeze(&desktop, |_| Err("Windows refused".into())).is_err());
    assert!(state.borrow().applied.is_empty());
    freeze(&desktop, |path| {
        assert_eq!(path, paths[0]);
        let mut state = state.borrow_mut();
        state.status = DESKTOP_SLIDESHOW_STATE::default();
        // A global static change flattens the screens; restore from the
        // snapshot, not from reads made after that operation.
        state.current.fill(paths[0].clone());
        Ok(())
    })?;
    assert_eq!(
        state.borrow().applied,
        vec![
            ("0".into(), paths[0].to_string_lossy().into_owned()),
            ("1".into(), paths[1].to_string_lossy().into_owned()),
        ]
    );
    assert!(!snapshot(&desktop, &root.0)?.enabled);
    assert_eq!(snapshot(&desktop, &root.0)?.interval_minutes, 10);
    Ok(())
}
