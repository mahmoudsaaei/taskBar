use super::*;
use crate::wallpapers::tests::{Directory, fetch};
use std::cell::Cell;
mod desktop;

#[test]
#[ignore = "Read-only Windows slideshow diagnostics; no wallpaper or setting changes"]
fn native_current_slideshow_diagnostics() -> Result<(), String> {
    with_desktop(|desktop| {
        let root = gallery_dir()?;
        eprintln!("status={:?}", unsafe { desktop.GetStatus() });
        let mut options = DESKTOP_SLIDESHOW_OPTIONS::default();
        let mut tick = 0;
        eprintln!("options_result={:?}", unsafe {
            desktop.GetSlideshowOptions(&mut options, &mut tick)
        });
        eprintln!("options={options:?}, tick={tick}");
        match unsafe { desktop.GetSlideshow() } {
            Ok(items) => {
                eprintln!("items_count={:?}", unsafe { items.GetCount() });
                match items_paths(&items) {
                    Ok(paths) => eprintln!(
                        "source_count={}, gallery_owned={}",
                        paths.len(),
                        owns(&root, &paths)
                    ),
                    Err(error) => eprintln!("source_error={error}"),
                }
            }
            Err(error) => eprintln!("slideshow_error={error:?}"),
        }
        eprintln!("snapshot={:?}", snapshot(desktop, &root));
        Ok(())
    })
}

#[test]
fn intervals_are_bounded_and_unknown_values_cannot_reach_windows() {
    for minutes in INTERVALS {
        assert_eq!(interval(minutes), Ok(minutes * 60_000));
    }
    for minutes in [0, 11, 15, 30, 60, 1440, u32::MAX] {
        assert!(interval(minutes).is_err());
    }
}

#[test]
fn only_the_gallery_source_is_owned_not_other_windows_slideshows() {
    let root = Path::new(r"C:\Users\User\AppData\Local\Muelle\Wallpapers");
    assert!(owns(root, &[root.to_path_buf()]));
    assert!(owns(
        root,
        &[root.join("desktop-01.jpg"), root.join("desktop-24.jpg")]
    ));
    assert!(!owns(root, &[]));
    for path in [
        root.join("other.jpg"),
        root.join("../desktop-01.jpg"),
        PathBuf::from(r"C:\Photos\desktop-01.jpg"),
    ] {
        assert!(!owns(root, &[root.join("desktop-01.jpg"), path]));
    }
}

#[test]
fn partial_downloads_never_activate_and_retry_reuses_verified_images_offline() -> Result<(), String>
{
    let root = Directory::new();
    let downloads = Cell::new(0);
    let result = prepare(
        &root.0,
        |asset, file| {
            downloads.set(downloads.get() + 1);
            if asset.id == 3 {
                return Err("offline".into());
            }
            fetch(asset, file)
        },
        |_| panic!("must not activate a partial gallery"),
        |_| {},
    );
    assert_eq!(result, Err("Preparing wallpaper 3: offline".into()));
    assert_eq!(downloads.get(), 3);
    let activated = Cell::new(false);
    prepare(
        &root.0,
        |asset, file| {
            assert!(asset.id >= 3, "verified downloads must be reused");
            fetch(asset, file)
        },
        |paths| {
            assert_eq!(paths.len(), catalog::all()?.len());
            assert!(owns(&root.0, paths));
            activated.set(true);
            Ok(())
        },
        |_| {},
    )?;
    assert!(activated.get());
    prepare(
        &root.0,
        |_, _| panic!("offline cache must not fetch"),
        |_| Ok(()),
        |_| {},
    )?;
    Ok(())
}

#[test]
fn native_shell_array_round_trips_only_verified_catalog_files_without_changing_windows()
-> Result<(), String> {
    let _apartment = Apartment::new()?;
    let root = Directory::new();
    let mut completed = Vec::new();
    prepare(
        &root.0,
        fetch,
        |paths| {
            let items = shell_items(paths)?;
            let read = items_paths(&items)?;
            assert_eq!(read.len(), paths.len());
            for (actual, expected) in read.iter().zip(paths) {
                assert!(
                    actual
                        .to_string_lossy()
                        .eq_ignore_ascii_case(&expected.to_string_lossy())
                );
            }
            assert!(owns(&root.0, &read));
            Ok(())
        },
        |progress| completed.push((progress.completed, progress.total)),
    )?;
    let count = catalog::all()?.len();
    assert_eq!(
        completed,
        (1..=count).map(|done| (done, count)).collect::<Vec<_>>()
    );
    Ok(())
}

#[test]
fn verification_allows_transient_shell_state_but_is_bounded_and_checks_timing() -> Result<(), String>
{
    let mut reads = 0;
    let mut waits = Vec::new();
    let state = confirmed(
        true,
        3,
        || {
            reads += 1;
            match reads {
                1 => Err("temporarily unavailable".into()),
                2 => Ok(Slideshow {
                    enabled: false,
                    interval_minutes: 3,
                }),
                _ => Ok(Slideshow {
                    enabled: true,
                    interval_minutes: 3,
                }),
            }
        },
        |duration| waits.push(duration),
    )?;
    assert!(state.enabled);
    assert_eq!(reads, 3);
    assert_eq!(waits.len(), 2);
    reads = 0;
    waits.clear();
    let result = confirmed(
        true,
        3,
        || {
            reads += 1;
            Ok(Slideshow {
                enabled: true,
                interval_minutes: 10,
            })
        },
        |duration| waits.push(duration),
    );
    assert!(result.is_err());
    assert_eq!(reads, 6);
    assert_eq!(waits.iter().sum::<std::time::Duration>().as_millis(), 1550);
    waits.clear();
    confirmed(
        false,
        0,
        || {
            Ok(Slideshow {
                enabled: false,
                interval_minutes: 10,
            })
        },
        |duration| waits.push(duration),
    )?;
    assert!(waits.is_empty(), "confirmed state should never wait");
    Ok(())
}

#[test]
fn persistent_windows_images_reuse_an_old_cache_without_network_or_deleting_other_files()
-> Result<(), String> {
    let old = Directory::new();
    let persistent = Directory::new();
    let asset = entry(1)?;
    let cached = cache::materialize(asset, &old.0, fetch)?;
    let current = cache::materialize(asset, &persistent.0, |asset, output| {
        assert!(cache::copy_cached(asset, &old.0, output)?);
        Ok(())
    })?;
    assert_eq!(
        std::fs::read(cached).map_err(|error| error.to_string())?,
        std::fs::read(&current).map_err(|error| error.to_string())?
    );
    // Removing the ordinary app cache cannot break Windows' persistent source.
    drop(old);
    cache::materialize(asset, &persistent.0, |_, _| {
        panic!("verified source is offline")
    })?;
    Ok(())
}
