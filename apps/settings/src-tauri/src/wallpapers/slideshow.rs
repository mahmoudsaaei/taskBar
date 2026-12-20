//! Windows owns the schedule, including sleep/battery behavior. No Muelle timer.
use super::*;
use serde::Serialize;
use windows::Win32::UI::Shell::{
    Common::ITEMIDLIST, DESKTOP_SLIDESHOW_OPTIONS, DSO_SHUFFLEIMAGES, DSS_SLIDESHOW,
    IShellItemArray, SHCreateShellItemArrayFromIDLists, SHParseDisplayName, SIGDN_FILESYSPATH,
};

const DEFAULT_MINUTES: u32 = 4;
const INTERVALS: [u32; 10] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10];

/// These become Windows' background source. Keep them outside disposable app
/// data so closing/uninstalling Muelle cannot break a slideshow the user chose.
pub(super) fn gallery_dir() -> Result<PathBuf, String> {
    env::var_os("LOCALAPPDATA")
        .map(|root| PathBuf::from(root).join("Muelle Wallpapers"))
        .ok_or_else(|| "The local application data folder is unavailable".into())
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Slideshow {
    pub enabled: bool,
    pub interval_minutes: u32,
}

#[derive(Clone, Serialize)]
pub struct Progress {
    completed: usize,
    total: usize,
}

fn interval(minutes: u32) -> Result<u32, String> {
    if !INTERVALS.contains(&minutes) {
        return Err("Unsupported wallpaper interval".into());
    }
    Ok(minutes * 60_000)
}

fn owns(root: &Path, paths: &[PathBuf]) -> bool {
    if paths.len() == 1
        && root
            .to_string_lossy()
            .eq_ignore_ascii_case(&paths[0].to_string_lossy())
    {
        return true;
    }
    !paths.is_empty()
        && paths.len() <= catalog::all().map_or(0, <[_]>::len)
        && paths.iter().all(|path| selected_path(root, path).is_some())
}

fn items_paths(items: &IShellItemArray) -> Result<Vec<PathBuf>, String> {
    // Bound even a slideshow configured by another app; no scans or hashes here.
    let count = unsafe { items.GetCount() }.map_err(|error| error.to_string())?;
    if count == 0 || count > catalog::all()?.len() as u32 {
        return Ok(Vec::new());
    }
    (0..count)
        .map(|index| {
            let path = unsafe {
                items
                    .GetItemAt(index)
                    .and_then(|item| item.GetDisplayName(SIGDN_FILESYSPATH))
            }
            .map_err(|error| error.to_string())?;
            let text = Text(path);
            unsafe { text.0.to_string() }
                .map(PathBuf::from)
                .map_err(|error| error.to_string())
        })
        .collect()
}

fn snapshot(desktop: &IDesktopWallpaper, root: &Path) -> Result<Slideshow, String> {
    let status = unsafe { desktop.GetStatus() }.map_err(|error| error.to_string())?;
    let enabled = if status.0 & DSS_SLIDESHOW.0 != 0 {
        let items = unsafe { desktop.GetSlideshow() }.map_err(|error| error.to_string())?;
        owns(root, &items_paths(&items)?)
    } else {
        false
    };
    let mut tick = DEFAULT_MINUTES * 60_000;
    let mut options = DESKTOP_SLIDESHOW_OPTIONS::default();
    // Windows retains timing when switching to a still image. Reuse that
    // preference when enabling again, rather than resetting it on every visit.
    if let Err(error) = unsafe { desktop.GetSlideshowOptions(&mut options, &mut tick) } {
        if enabled {
            return Err(error.to_string());
        }
        tick = DEFAULT_MINUTES * 60_000;
    }
    Ok(Slideshow {
        enabled,
        interval_minutes: if tick == 0 {
            DEFAULT_MINUTES
        } else {
            tick / 60_000
        },
    })
}

/// Read the system, not a second config flag that could disagree with Windows.
#[tauri::command]
pub async fn wallpaper_slideshow() -> Result<Slideshow, String> {
    tauri::async_runtime::spawn_blocking(|| {
        with_desktop(|desktop| snapshot(desktop, &gallery_dir()?))
    })
    .await
    .map_err(|error| error.to_string())?
}

struct Item(*mut ITEMIDLIST);
impl Drop for Item {
    fn drop(&mut self) {
        unsafe { CoTaskMemFree(Some(self.0.cast())) };
    }
}

fn shell_items(paths: &[PathBuf]) -> Result<IShellItemArray, String> {
    let mut ids = Vec::with_capacity(paths.len());
    for path in paths {
        let name = HSTRING::from(path.as_os_str());
        let mut id = Item(std::ptr::null_mut());
        // SAFETY: NUL-terminated path and valid out pointer. Item releases even
        // partially constructed lists. The resulting array owns its own copies.
        unsafe { SHParseDisplayName(&name, None, &mut id.0, 0, None) }
            .map_err(|error| error.to_string())?;
        ids.push(id);
    }
    let pointers: Vec<_> = ids.iter().map(|id| id.0.cast_const()).collect();
    unsafe { SHCreateShellItemArrayFromIDLists(&pointers) }.map_err(|error| error.to_string())
}

fn prepare(
    root: &Path,
    mut fetch: impl FnMut(&catalog::Wallpaper, &mut std::fs::File) -> Result<(), String>,
    activate: impl FnOnce(&[PathBuf]) -> Result<(), String>,
    mut progress: impl FnMut(Progress),
) -> Result<(), String> {
    let assets = catalog::all()?;
    let mut paths = Vec::with_capacity(assets.len());
    for asset in assets {
        paths.push(
            cache::materialize(asset, root, |asset, file| fetch(asset, file))
                .map_err(|error| format!("Preparing wallpaper {}: {error}", asset.id))?,
        );
        progress(Progress {
            completed: paths.len(),
            total: assets.len(),
        });
    }
    // No desktop writes until every image is verified and available offline.
    activate(&paths).map_err(|error| format!("Activating Windows slideshow: {error}"))
}

fn confirmed(
    enabled: bool,
    minutes: u32,
    mut read: impl FnMut() -> Result<Slideshow, String>,
    mut wait: impl FnMut(std::time::Duration),
) -> Result<Slideshow, String> {
    // Only during an explicit change. Allow the shell to settle without an
    // idle poller, repeating writes, or reporting an optimistic UI state.
    let mut last = String::new();
    for delay in [0, 50, 100, 200, 400, 800] {
        if delay != 0 {
            wait(std::time::Duration::from_millis(delay));
        }
        match read() {
            Ok(state)
                if state.enabled == enabled && (!enabled || state.interval_minutes == minutes) =>
            {
                return Ok(state);
            }
            Ok(state) => {
                last = format!(
                    "observed enabled={}, interval={} min",
                    state.enabled, state.interval_minutes
                )
            }
            Err(error) => last = error,
        }
    }
    Err(format!("Verifying Windows slideshow: {last}"))
}

fn start(desktop: &IDesktopWallpaper, paths: &[PathBuf], tick: u32) -> Result<(), String> {
    let items = shell_items(paths)?;
    let mut old_options = DESKTOP_SLIDESHOW_OPTIONS::default();
    let mut old_tick = 0;
    unsafe { desktop.GetSlideshowOptions(&mut old_options, &mut old_tick) }
        .map_err(|error| error.to_string())?;
    unsafe { desktop.SetSlideshowOptions(DSO_SHUFFLEIMAGES, tick) }
        .map_err(|error| error.to_string())?;
    if let Err(error) = unsafe { desktop.SetSlideshow(&items) } {
        if let Err(rollback) = unsafe { desktop.SetSlideshowOptions(old_options, old_tick) } {
            return Err(format!("{error}; restoring slideshow timing: {rollback}"));
        }
        return Err(error.to_string());
    }
    Ok(())
}

fn freeze(
    desktop: &IDesktopWallpaper,
    set: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<(), String> {
    let count =
        unsafe { desktop.GetMonitorDevicePathCount() }.map_err(|error| error.to_string())?;
    if !(1..=32).contains(&count) {
        return Err("No desktop monitors are available".into());
    }
    // Snapshot all screens before switching out of slideshow mode.
    let mut monitors = Vec::new();
    for index in 0..count {
        let id = Text(
            unsafe { desktop.GetMonitorDevicePathAt(index) }.map_err(|error| error.to_string())?,
        );
        let path = Text(unsafe { desktop.GetWallpaper(id.0) }.map_err(|error| error.to_string())?);
        let path = unsafe { path.0.to_string() }.map_err(|error| error.to_string())?;
        if path.is_empty() {
            return Err("The current wallpaper is unavailable".into());
        }
        monitors.push((id, PathBuf::from(path)));
    }
    set(&monitors[0].1)?;
    // Preserve separate images on multiple monitors instead of flattening them.
    for (id, path) in monitors {
        let path = HSTRING::from(path.as_os_str());
        unsafe { desktop.SetWallpaper(id.0, &path) }.map_err(|error| error.to_string())?;
    }
    Ok(())
}

#[tauri::command]
pub async fn set_wallpaper_slideshow(
    enabled: bool,
    interval_minutes: u32,
    progress: tauri::ipc::Channel<Progress>,
) -> Result<Slideshow, String> {
    let tick = if enabled {
        interval(interval_minutes)?
    } else {
        0
    };
    let guard = ApplyGuard::acquire()?;
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = guard;
        let root = gallery_dir()?;
        with_desktop(|desktop| {
            let before = snapshot(desktop, &root)?;
            if enabled && !before.enabled {
                // Lazily construct ONE short-lived HTTP client only if cache
                // materialization actually needs a download. Nothing at startup.
                let mut client = None;
                prepare(
                    &root,
                    |asset, file| {
                        if cache::copy_cached(asset, &cache_dir()?, file)? {
                            return Ok(());
                        }
                        let client = match &client {
                            Some(client) => client,
                            None => client.insert(cache::client()?),
                        };
                        cache::download_with(client, asset, file)
                    },
                    |paths| start(desktop, paths, tick),
                    |state| {
                        let _ = progress.send(state);
                    },
                )?;
            } else if enabled {
                let mut options = DESKTOP_SLIDESHOW_OPTIONS::default();
                let mut old_tick = 0;
                unsafe { desktop.GetSlideshowOptions(&mut options, &mut old_tick) }
                    .map_err(|error| error.to_string())?;
                unsafe { desktop.SetSlideshowOptions(options, tick) }
                    .map_err(|error| error.to_string())?;
            } else if before.enabled {
                freeze(desktop, set_static)?;
            }
            let after = confirmed(
                enabled,
                interval_minutes,
                || snapshot(desktop, &root),
                std::thread::sleep,
            )?;
            muelle_shell::dock_link::notify_wallpaper_changed();
            Ok(after)
        })
    })
    .await
    .map_err(|error| error.to_string())?
    .inspect_err(|error| muelle_shell::log::line(&format!("wallpaper slideshow: {error}")))
}

#[cfg(test)]
mod tests;
