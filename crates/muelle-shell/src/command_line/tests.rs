use super::quote;
use windows::{
    Win32::{
        Foundation::{HLOCAL, LocalFree},
        UI::Shell::CommandLineToArgvW,
    },
    core::HSTRING,
};

fn parse(line: &str) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let mut count = 0;
    let args = unsafe { CommandLineToArgvW(&HSTRING::from(line), &mut count) };
    if args.is_null() {
        return Err(windows::core::Error::from_thread().into());
    }
    let result = unsafe { std::slice::from_raw_parts(args, count as usize) }
        .iter()
        .skip(1)
        .map(|arg| unsafe { arg.to_string() }.map_err(Into::into))
        .collect();
    unsafe {
        let _ = LocalFree(Some(HLOCAL(args.cast())));
    }
    result
}

const PATHS: &[&str] = &[
    "C:\\",
    "D:\\",
    r"C:\second file.txt",
    r"\\server\share\",
    r"C:\Trabajo 日本語\",
    "",
    "a\tb",
    "embedded\"quote",
    "slashes\\\\\"quote",
    "ends\\\\",
];

#[test]
fn native_parser_preserves_roots_unicode_and_argument_boundaries()
-> Result<(), Box<dyn std::error::Error>> {
    let parameters = PATHS
        .iter()
        .map(|arg| quote(arg))
        .collect::<Vec<_>>()
        .join(" ");
    assert_eq!(parse(&format!("capture.exe {parameters}"))?, PATHS);
    // Reproduce the original failure independently of the replacement helper.
    let legacy = format!("capture.exe \"{}\" \"{}\"", PATHS[0], PATHS[2]);
    assert_ne!(parse(&legacy)?, [PATHS[0], PATHS[2]]);
    Ok(())
}

#[test]
fn process_receives_the_original_arguments_with_no_shell_interpreter()
-> Result<(), Box<dyn std::error::Error>> {
    use std::{os::windows::process::CommandExt, process::Command};
    let parameters = PATHS
        .iter()
        .map(|arg| quote(arg))
        .collect::<Vec<_>>()
        .join(" ");
    let child = Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            "command_line::tests::argv_child",
            "--ignored",
            "--nocapture",
            "--",
        ])
        .raw_arg(parameters)
        .env("MUELLE_ARGV_TEST_EXPECTED", serde_json::to_string(PATHS)?)
        .creation_flags(0x0800_0000) // No console window for the test-owned child.
        .output()?;
    assert!(
        child.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&child.stdout),
        String::from_utf8_lossy(&child.stderr)
    );
    Ok(())
}

#[test]
#[ignore = "Internal argv capture fixture, launched only by the parent test"]
fn argv_child() -> Result<(), Box<dyn std::error::Error>> {
    let Ok(expected) = std::env::var("MUELLE_ARGV_TEST_EXPECTED") else {
        return Ok(());
    };
    let expected: Vec<String> = serde_json::from_str(&expected)?;
    let actual: Vec<String> = std::env::args()
        .skip_while(|arg| arg != "--")
        .skip(1)
        .collect();
    assert_eq!(actual, expected);
    Ok(())
}
