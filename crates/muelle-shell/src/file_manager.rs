//! The file manager the user chose to open folders with.
//!
//! Replacements for File Explorer (OneCommander, Directory Opus, Files, ...)
//! make their own verb the default of the `Folder` class. A double-click on a
//! folder, the Recycle Bin or This PC then opens them, while `explorer.exe`
//! started directly still opens File Explorer.

use windows::{
    Win32::System::Registry::{HKEY_CLASSES_ROOT, RRF_RT_REG_SZ, RegGetValueW},
    core::{PCWSTR, w},
};

/// This PC, which the File Explorer pin opens in a replacement file manager.
pub const THIS_PC: &str = "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}";

/// Verbs File Explorer registers on folders itself. `none` is what some
/// Windows installs leave as the default of `Directory\shell`.
const EXPLORER_VERBS: [&str; 7] = [
    "open",
    "explore",
    "opennewprocess",
    "opennewtab",
    "opennewwindow",
    "pintohome",
    "none",
];

/// Whether folders open in a file manager other than File Explorer.
#[must_use]
pub fn is_replaced() -> bool {
    folder_default_verb().is_some_and(|verb| is_replacement_verb(&verb))
}

fn is_replacement_verb(verb: &str) -> bool {
    let verb = verb.trim();
    !verb.is_empty()
        && !EXPLORER_VERBS
            .iter()
            .any(|explorer| explorer.eq_ignore_ascii_case(verb))
}

/// The default value of `HKCR\Folder\shell`: the per-user choice when there
/// is one, otherwise the machine's.
fn folder_default_verb() -> Option<String> {
    let mut buffer = [0u16; 260];
    let mut bytes = size_of_val(&buffer) as u32;
    // SAFETY: `buffer` and `bytes` describe a valid buffer; read-only query.
    let read = unsafe {
        RegGetValueW(
            HKEY_CLASSES_ROOT,
            w!(r"Folder\shell"),
            PCWSTR::null(),
            RRF_RT_REG_SZ,
            None,
            Some(buffer.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    };
    read.is_ok().then(|| {
        let len = (bytes as usize / 2).saturating_sub(1).min(buffer.len());
        String::from_utf16_lossy(&buffer[..len])
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explorer_and_empty_defaults_are_not_a_replacement() {
        for verb in ["", "  ", "open", "Open", "explore", "OpenNewWindow", "none"] {
            assert!(!is_replacement_verb(verb), "{verb:?}");
        }
    }

    #[test]
    fn a_third_party_default_verb_is_a_replacement() {
        for verb in ["OpenInOneCommander", "openindopus", "openinfiles"] {
            assert!(is_replacement_verb(verb), "{verb:?}");
        }
    }

    #[test]
    fn reading_the_folder_default_never_fails_loudly() {
        // Whatever this machine has set, the query returns without panicking.
        let _ = is_replaced();
    }
}
