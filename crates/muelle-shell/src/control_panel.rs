//! Control Panel items that `rundll32.exe` runs (issue #161): Date and Time,
//! Region, Mouse, Sound... Each is its own app on the taskbar, with its own
//! name and icon, not one "Windows host process (Rundll32)" for all of them.
//!
//! Windows registers each item under `ControlPanel\NameSpace` with the
//! command that opens it, its localized name and its icon. A window's
//! process command line is matched against those commands, and the window
//! takes the item's shell identity, which names, draws and opens it as
//! Explorer does. An applet Windows does not register (the screen saver's)
//! takes its `.cpl` file's identity, which still keeps it apart.

use std::{path::Path, sync::OnceLock};

use windows::{
    Wdk::System::Threading::{NtQueryInformationProcess, ProcessCommandLineInformation},
    Win32::{
        Foundation::{HANDLE, UNICODE_STRING},
        System::{
            Registry::{
                HKEY, HKEY_CLASSES_ROOT, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ,
                RRF_RT_REG_SZ, RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW,
            },
            SystemInformation::GetSystemDirectoryW,
        },
    },
    core::{HSTRING, PCWSTR, PWSTR, w},
};

/// The folder of every Control Panel item, as the shell parses it.
const ALL_ITEMS: &str = "::{26ee0668-a00a-44d7-9371-beb064c98683}\\0\\::";

/// What a `rundll32.exe` command runs, as compared: lower case, file names
/// without their folders, and an applet's index spelled one way.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Call {
    dll: String,
    entry: String,
    /// For `Control_RunDLL`, the `.cpl` file as written (its folder too);
    /// otherwise the arguments.
    target: String,
    /// The applet within the `.cpl` (`@0` for its first); empty otherwise.
    applet: String,
}

impl Call {
    /// `None` unless `line` runs `rundll32.exe`.
    fn parse(line: &str) -> Option<Self> {
        let mut tokens = tokens(line).into_iter();
        if !file_name(&tokens.next()?).eq_ignore_ascii_case("rundll32.exe") {
            return None;
        }
        let mut function = tokens.next()?;
        // "shell32.dll, Control_RunDLL" splits at the space.
        if function.ends_with(',') {
            function.push_str(&tokens.next().unwrap_or_default());
        }
        let (dll, entry) = function.split_once(',')?;
        let (dll, entry) = (file_name(dll).to_lowercase(), entry.trim().to_lowercase());
        let rest: Vec<String> = tokens.collect();
        if entry == "control_rundll" || entry == "control_rundllasuser" {
            // "main.cpl,@1", "tabletpc.cpl @1" and "desk.cpl,,@screensaver"
            // (no applet, so the first, at its screen saver page).
            let joined = rest.join(",");
            let mut parts = joined.split(',');
            let target = parts.next()?.trim().to_owned();
            let applet = parts.next().unwrap_or("").trim().to_lowercase();
            Some(Self {
                dll,
                entry: "control_rundll".into(),
                target,
                applet: if applet.is_empty() {
                    "@0".into()
                } else {
                    applet
                },
            })
        } else {
            Some(Self {
                dll,
                entry,
                target: rest.join(" ").to_lowercase(),
                applet: String::new(),
            })
        }
    }

    fn same(&self, other: &Self) -> bool {
        let target = |call: &Self| {
            if call.entry == "control_rundll" {
                file_name(&call.target).to_lowercase()
            } else {
                call.target.clone()
            }
        };
        self.dll == other.dll
            && self.entry == other.entry
            && self.applet == other.applet
            && target(self) == target(other)
    }

    /// The `.cpl` file a `Control_RunDLL` call opens, with its folder.
    fn applet_file(&self) -> Option<String> {
        if self.entry != "control_rundll" || !self.target.to_lowercase().ends_with(".cpl") {
            return None;
        }
        let path = Path::new(&self.target);
        let path = if path
            .parent()
            .is_some_and(|parent| !parent.as_os_str().is_empty())
        {
            path.to_path_buf()
        } else {
            Path::new(&system_directory()?).join(path)
        };
        path.is_file()
            .then(|| path.to_string_lossy().to_lowercase())
    }
}

fn file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

/// Splits a command line at spaces outside quotes, dropping the quotes.
fn tokens(line: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut started = false;
    for c in line.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            c if c.is_whitespace() && !quoted => {
                if started {
                    tokens.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            c => {
                current.push(c);
                started = true;
            }
        }
    }
    if started {
        tokens.push(current);
    }
    tokens
}

/// The identity of a window of `process`, which runs `program`, when it is
/// a Control Panel item.
pub(crate) fn window_identity(process: HANDLE, program: &str) -> Option<String> {
    if !file_name(program).eq_ignore_ascii_case("rundll32.exe") {
        return None;
    }
    let call = Call::parse(&command_line(process)?)?;
    registered()
        .iter()
        .find(|(item, _)| item.same(&call))
        .map(|(_, clsid)| format!("{ALL_ITEMS}{clsid}"))
        .or_else(|| call.applet_file())
}

/// The command line `process` started with.
fn command_line(process: HANDLE) -> Option<String> {
    let mut buffer = vec![0u64; 512];
    let mut needed = 0u32;
    for _ in 0..2 {
        let size = (buffer.len() * size_of::<u64>()) as u32;
        // SAFETY: The buffer is `size` bytes and aligned for UNICODE_STRING;
        // a handle with PROCESS_QUERY_LIMITED_INFORMATION may ask this.
        let status = unsafe {
            NtQueryInformationProcess(
                process,
                ProcessCommandLineInformation,
                buffer.as_mut_ptr().cast(),
                size,
                &mut needed,
            )
        };
        if status.is_ok() {
            // SAFETY: On success the buffer starts with a UNICODE_STRING whose
            // text lies within the same buffer.
            return unsafe {
                let text = &*buffer.as_ptr().cast::<UNICODE_STRING>();
                (!text.Buffer.is_null()).then(|| {
                    String::from_utf16_lossy(std::slice::from_raw_parts(
                        text.Buffer.0,
                        usize::from(text.Length) / 2,
                    ))
                })
            };
        }
        buffer.resize(
            (needed as usize)
                .div_ceil(size_of::<u64>())
                .max(buffer.len() + 1),
            0,
        );
    }
    None
}

fn system_directory() -> Option<String> {
    let mut buffer = [0u16; 260];
    // SAFETY: Writes into the buffer, returning the length written.
    let len = unsafe { GetSystemDirectoryW(Some(&mut buffer)) } as usize;
    (len > 0 && len < buffer.len()).then(|| String::from_utf16_lossy(&buffer[..len]))
}

/// The Control Panel items `rundll32.exe` runs, as Windows registers them,
/// read once: they change only when Windows or a driver is installed.
fn registered() -> &'static [(Call, String)] {
    static ITEMS: OnceLock<Vec<(Call, String)>> = OnceLock::new();
    ITEMS.get_or_init(|| {
        let namespace =
            w!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\ControlPanel\NameSpace");
        [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER]
            .into_iter()
            .flat_map(|root| subkeys(root, namespace))
            .filter_map(|clsid| {
                let command = string(
                    HKEY_CLASSES_ROOT,
                    &HSTRING::from(format!(r"CLSID\{clsid}\Shell\Open\Command")),
                )?;
                Some((Call::parse(&command)?, clsid.to_lowercase()))
            })
            .collect()
    })
}

fn subkeys(root: HKEY, path: PCWSTR) -> Vec<String> {
    let mut names = Vec::new();
    let mut key = HKEY::default();
    // SAFETY: Read-only registry access; the key is closed below, and each
    // name is read into a buffer of the length given.
    unsafe {
        if RegOpenKeyExW(root, path, None, KEY_READ, &mut key).is_err() {
            return names;
        }
        for index in 0.. {
            let mut name = [0u16; 128];
            let mut len = name.len() as u32;
            if RegEnumKeyExW(
                key,
                index,
                Some(PWSTR(name.as_mut_ptr())),
                &mut len,
                None,
                None,
                None,
                None,
            )
            .is_err()
            {
                break;
            }
            names.push(String::from_utf16_lossy(&name[..len as usize]));
        }
        let _ = RegCloseKey(key);
    }
    names
}

/// A key's default value, its variables expanded.
fn string(root: HKEY, path: &HSTRING) -> Option<String> {
    let mut buffer = [0u16; 1024];
    let mut bytes = size_of_val(&buffer) as u32 - 2;
    // SAFETY: `buffer` and `bytes` describe a valid buffer, its last unit
    // kept for a terminator; read-only query.
    unsafe {
        RegGetValueW(
            root,
            path,
            PCWSTR::null(),
            RRF_RT_REG_SZ,
            None,
            Some(buffer.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    }
    .is_ok()
    .then(|| {
        // Expanded, the size reported is still the stored one: the text
        // ends at its terminator instead.
        let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
        String::from_utf16_lossy(&buffer[..len])
    })
}

#[cfg(test)]
mod tests {
    use super::{Call, registered};

    fn call(line: &str) -> Call {
        Call::parse(line).unwrap_or_else(|| panic!("not a rundll32 command: {line}"))
    }

    #[test]
    fn a_window_matches_its_item_however_the_command_is_written() {
        let registered = call(
            r"C:\WINDOWS\System32\rundll32.exe C:\WINDOWS\System32\shell32.dll,Control_RunDLL C:\WINDOWS\System32\timedate.cpl",
        );
        for running in [
            r#""C:\WINDOWS\System32\rundll32.exe" C:\WINDOWS\System32\shell32.dll,Control_RunDLL C:\WINDOWS\System32\timedate.cpl"#,
            r#""C:\WINDOWS\system32\rundll32.exe" Shell32.dll,Control_RunDLL "C:\Windows\System32\TIMEDATE.cpl","#,
            r"rundll32.exe shell32.dll, Control_RunDLL timedate.cpl,@0",
        ] {
            assert!(call(running).same(&registered), "{running}");
        }
        // Another file, or another applet of the same file, is another item.
        let mouse = call(r"rundll32.exe shell32.dll,Control_RunDLL main.cpl");
        let keyboard = call(r"rundll32.exe shell32.dll,Control_RunDLL main.cpl,@1");
        assert!(!mouse.same(&registered) && !mouse.same(&keyboard));
        assert!(
            call(r"rundll32.exe shell32.dll,Control_RunDLL tabletpc.cpl @1").same(&call(
                r"rundll32.exe shell32.dll,Control_RunDLL C:\WINDOWS\System32\tabletpc.cpl,@1"
            ))
        );
        // A page of the first applet is still that applet.
        let page = call(r"rundll32.exe Shell32.dll,Control_RunDLL desk.cpl,,@screensaver");
        assert_eq!(
            (page.target.as_str(), page.applet.as_str()),
            ("desk.cpl", "@0")
        );
        // Other shell32 dialogs compare their arguments.
        let options = call(r"rundll32.exe shell32.dll,Options_RunDLL 0");
        assert!(options.same(&call(
            r"C:\WINDOWS\System32\rundll32.exe C:\WINDOWS\System32\shell32.dll,Options_RunDLL 0"
        )));
        assert!(!options.same(&call(r"rundll32.exe shell32.dll,Options_RunDLL 1")));
        assert!(Call::parse(r"C:\Program Files\App\app.exe --flag").is_none());
    }

    #[test]
    fn an_unregistered_applet_keeps_its_own_file() {
        let page = call(r"rundll32.exe Shell32.dll,Control_RunDLL desk.cpl,,@screensaver");
        if let Some(file) = page.applet_file() {
            assert!(file.ends_with(r"\system32\desk.cpl"), "{file}");
        }
        assert_eq!(
            call(r"rundll32.exe shell32.dll,Options_RunDLL 0").applet_file(),
            None
        );
    }

    #[test]
    fn windows_registers_date_and_time_with_its_rundll32_command() {
        let date = call(r"rundll32.exe shell32.dll,Control_RunDLL timedate.cpl");
        assert!(
            registered().iter().any(|(item, clsid)| item.same(&date)
                && clsid == "{e2e7934b-dce5-43c4-9576-7fe4f75e7480}"),
            "{:?}",
            registered()
        );
    }

    /// Opens Date and Time as the Dock would open its pin, then finds its
    /// window as the Dock tracks it: its own app, named and drawn as the
    /// Control Panel item, not rundll32.exe. Closes it after.
    #[test]
    #[ignore = "native: opens Date and Time for a moment"]
    fn native_date_and_time_is_its_own_app() -> Result<(), String> {
        use windows::Win32::{
            Foundation::{LPARAM, WPARAM},
            System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx},
            UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE},
        };
        let id = format!(
            "{}{{e2e7934b-dce5-43c4-9576-7fe4f75e7480}}",
            super::ALL_ITEMS
        );
        // SAFETY: This test thread's own apartment.
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let name = crate::names::display_name(&id);
        assert!(!name.is_empty() && !name.contains("::"), "{name}");
        assert!(crate::icons::load_icon(&id, 32).is_ok());
        let mut tracker = crate::tracker::WindowTracker::default();
        let before: Vec<isize> = tracker.list().iter().map(|w| w.hwnd).collect();
        crate::launcher::open(&id).map_err(|error| format!("{error:?}"))?;
        let mut found = None;
        for _ in 0..50 {
            std::thread::sleep(std::time::Duration::from_millis(100));
            found = tracker
                .list()
                .into_iter()
                .find(|w| !before.contains(&w.hwnd) && w.app_id.contains("e2e7934b"));
            if found.is_some() {
                break;
            }
        }
        let window = found.ok_or("Date and Time not tracked as its own item")?;
        assert_eq!(window.app_id, id);
        // SAFETY: Asks the window this test opened to close.
        unsafe {
            let _ = PostMessageW(
                Some(windows::Win32::Foundation::HWND(window.hwnd as *mut _)),
                WM_CLOSE,
                WPARAM(0),
                LPARAM(0),
            );
        }
        println!("{name}");
        Ok(())
    }
}
