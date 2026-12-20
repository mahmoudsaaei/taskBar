//! One-shot navigation from the Dock, shared by new and existing Settings windows.
use std::sync::atomic::{AtomicBool, Ordering};

pub const WEATHER_ARG: &str = "--weather";
/// Captured by the click, before the shell queue or process startup can lag.
pub fn display_point(args: &[String]) -> Option<(i32, i32)> {
    let value = args
        .iter()
        .find_map(|arg| arg.strip_prefix("--display-point="))?;
    let (x, y) = value.split_once(',')?;
    Some((x.parse().ok()?, y.parse().ok()?))
}
pub const EVENT: &str = "settings-navigation";

pub struct Navigation(AtomicBool);

impl Navigation {
    pub fn new(weather: bool) -> Self {
        Self(AtomicBool::new(weather))
    }

    pub fn request_weather(&self) {
        self.0.store(true, Ordering::Release);
    }

    fn take(&self) -> Option<&'static str> {
        self.0.swap(false, Ordering::AcqRel).then_some("weather")
    }
}

#[tauri::command]
pub fn settings_target(navigation: tauri::State<'_, Navigation>) -> Option<&'static str> {
    navigation.take()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn display_point_preserves_signed_physical_coordinates_and_rejects_bad_arguments() {
        assert_eq!(
            display_point(&["--weather".into(), "--display-point=-1050,-200".into()]),
            Some((-1050, -200))
        );
        for value in [
            "--weather",
            "--display-point=10",
            "--display-point=10,20,30",
            "--display-point=2147483648,0",
        ] {
            assert_eq!(display_point(&[value.into()]), None);
        }
    }

    #[test]
    fn navigation_survives_window_startup_and_is_consumed_once() {
        let navigation = Navigation::new(true);
        assert_eq!(navigation.take(), Some("weather"));
        assert_eq!(navigation.take(), None);
        navigation.request_weather();
        navigation.request_weather();
        assert_eq!(navigation.take(), Some("weather"));
        assert_eq!(navigation.take(), None);
    }
}
