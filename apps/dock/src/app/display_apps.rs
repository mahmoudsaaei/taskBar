//! Per-display presentation of the shared roster, never a second window tracker.
use super::{App, Entry, Role, window_of};
use muelle_config::DockApps;
use muelle_core::layout::ItemKind;
use muelle_shell::system;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use windows::Win32::Foundation::RECT;

thread_local! {
    /// Windows that moved while the app state was borrowed (see
    /// [`defer_display_app`]); the next flush queues them.
    static DEFERRED: RefCell<HashSet<isize>> = RefCell::new(HashSet::new());
}

/// Keeps a window move that arrives while the app state is borrowed. Windows
/// delivers out-of-context window events whenever the UI thread waits inside
/// one of the app's own calls, and a display change moves every window at
/// once, so these moves come in bursts. The next flush queues them like any
/// other move instead of dropping them.
pub(super) fn defer_display_app(hwnd: isize) {
    DEFERRED.with(|deferred| {
        deferred.borrow_mut().insert(hwnd);
    });
}

#[derive(Default)]
pub(super) struct DisplayApps {
    screens: HashMap<isize, RECT>,
    pending: HashSet<isize>,
}

impl App {
    pub(super) fn sync_display_apps(&mut self) -> bool {
        if self.config.dock_apps == DockApps::All {
            let changed = !self.display_apps.screens.is_empty();
            self.display_apps = DisplayApps::default();
            return changed;
        }
        let tracked: HashSet<_> = self.windows.iter().map(|w| w.hwnd).collect();
        self.display_apps
            .pending
            .retain(|hwnd| tracked.contains(hwnd));
        let before = self.display_apps.screens.len();
        self.display_apps
            .screens
            .retain(|hwnd, _| tracked.contains(hwnd));
        let mut changed = before != self.display_apps.screens.len();
        for window in &self.windows {
            if let std::collections::hash_map::Entry::Vacant(entry) =
                self.display_apps.screens.entry(window.hwnd)
                && let Some(screen) = system::window_screen(window.hwnd)
            {
                entry.insert(screen);
                changed = true;
            }
        }
        changed | self.flush_display_apps()
    }

    /// Location bursts share the existing fullscreen timer. Unknown/child windows
    /// and disabled filtering cost no native query or enumeration.
    pub(super) fn queue_display_app(&mut self, hwnd: isize) -> bool {
        self.config.dock_apps == DockApps::Display
            && self.display_apps.screens.contains_key(&hwnd)
            && self.display_apps.pending.insert(hwnd)
    }

    pub(super) fn flush_display_apps(&mut self) -> bool {
        for hwnd in DEFERRED.with(|deferred| std::mem::take(&mut *deferred.borrow_mut())) {
            self.queue_display_app(hwnd);
        }
        let mut changed = false;
        for hwnd in self.display_apps.pending.drain() {
            if let Some(screen) = system::window_screen(hwnd)
                && self.display_apps.screens.get(&hwnd) != Some(&screen)
            {
                self.display_apps.screens.insert(hwnd, screen);
                changed = true;
            }
        }
        changed
    }

    pub(super) fn window_on_display(&self, hwnd: isize, screen: Option<RECT>) -> bool {
        self.config.dock_apps == DockApps::All
            || screen.is_none()
            || self
                .display_apps
                .screens
                .get(&hwnd)
                .is_none_or(|cached| Some(*cached) == screen)
    }

    pub(super) fn app_display(&self) -> Option<RECT> {
        (self.config.dock_apps == DockApps::Display)
            .then(|| {
                self.stage
                    .as_ref()
                    .map(|stage| stage.key.screen)
                    .or_else(|| self.dock_monitor().map(|m| m.screen))
            })
            .flatten()
    }

    pub(super) fn windows_of_on(&self, id: &str, screen: Option<RECT>) -> Vec<isize> {
        self.windows
            .iter()
            .filter(|w| w.app_id == id && self.window_on_display(w.hwnd, screen))
            .map(|w| w.hwnd)
            .collect()
    }

    pub(super) fn entries_on_display(&self, screen: RECT) -> Vec<Entry> {
        let entries = self.current_entries();
        if self.config.dock_apps == DockApps::All {
            return entries;
        }
        let local: HashSet<&str> = self
            .windows
            .iter()
            .filter(|w| self.window_on_display(w.hwnd, Some(screen)))
            .map(|w| w.app_id.as_str())
            .collect();
        let running: HashSet<&str> = self.windows.iter().map(|w| w.app_id.as_str()).collect();
        filter_entries(entries, self.roster.pinned(), &running, &local, |hwnd| {
            self.window_on_display(hwnd, Some(screen))
        })
    }
}

fn filter_entries(
    entries: Vec<Entry>,
    pinned: &[String],
    running: &HashSet<&str>,
    local: &HashSet<&str>,
    window_visible: impl Fn(isize) -> bool,
) -> Vec<Entry> {
    let mut result: Vec<Entry> = Vec::with_capacity(entries.len());
    for mut entry in entries {
        if let Some(id) = entry.id.as_deref() {
            match entry.role {
                Role::App => {
                    if running.contains(id)
                        && !local.contains(id)
                        && !pinned.iter().any(|p| p == id)
                    {
                        continue;
                    }
                    entry.running = local.contains(id);
                }
                Role::Group => {
                    entry.running = entry.members.iter().any(|id| local.contains(id.as_str()));
                }
                Role::Window if window_of(id).is_some_and(|hwnd| !window_visible(hwnd)) => continue,
                _ => {}
            }
        }
        if entry.kind == ItemKind::Separator
            && result
                .last()
                .is_none_or(|last| last.kind == ItemKind::Separator)
        {
            continue;
        }
        result.push(entry);
    }
    if result
        .last()
        .is_some_and(|last| last.kind == ItemKind::Separator)
    {
        result.pop();
    }
    result
}

#[cfg(test)]
mod tests;
