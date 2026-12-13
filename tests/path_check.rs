#![cfg(windows)]

//! Headless check for the three PATH repair states.
//!
//! Run with a release executable:
//! `CRAFTHOST_TEST_EXE=target/release/crafthost.exe cargo test --test path_check -- --ignored --nocapture`
//!
//! The test never reads or writes the real user PATH. It passes a scratch value
//! to the same function the App Settings button uses.

use std::env;
use std::fs;
use std::path::PathBuf;

use crafthost::cli::{path_with_folder, verify_cli_path_at};

#[test]
#[ignore = "needs CRAFTHOST_TEST_EXE pointing at a release build"]
fn path_entry_missing_passes_after_repair() {
    let source = env::var_os("CRAFTHOST_TEST_EXE")
        .map(PathBuf::from)
        .expect("set CRAFTHOST_TEST_EXE to the release crafthost.exe");
    assert!(
        source.is_file(),
        "missing test executable {}",
        source.display()
    );

    // The installed app never lives under a source `target` folder. Copy the
    // build to a normal folder so the development-entry cleanup does not remove
    // the very entry this test adds.
    let folder = env::temp_dir().join(format!("Crafthost path check {}", std::process::id()));
    fs::create_dir_all(&folder).expect("create the test folder");
    let exe = folder.join("crafthost.exe");
    fs::copy(&source, &exe).expect("copy the release executable");
    let folder_text = folder.to_string_lossy().to_string();
    let clean = r"C:\Windows\System32;C:\Windows";
    assert!(
        !clean.to_lowercase().contains(&folder_text.to_lowercase()),
        "the scratch PATH must not contain the test folder"
    );

    let missing = verify_cli_path_at(&exe, clean).expect_err("missing PATH must fail");
    assert!(missing.contains("does not contain"), "{missing}");
    assert!(missing.contains("crafthost --version"), "{missing}");
    println!("missing PATH: ERR {missing}");

    let (repaired, changed) = path_with_folder(clean, &folder_text);
    assert!(changed);
    let repaired_version = verify_cli_path_at(&exe, &repaired).expect("repaired PATH must pass");
    assert_eq!(repaired_version, crafthost::version::version_line());
    println!("repaired PATH: OK {repaired_version}");

    let present_version = verify_cli_path_at(&exe, &repaired).expect("present PATH must pass");
    assert_eq!(present_version, crafthost::version::version_line());
    println!("present PATH: OK {present_version}");

    let _ = fs::remove_dir_all(&folder);
}

#[test]
#[ignore = "needs rustc to build a silent child for the failure message"]
fn failure_message_names_command_output_and_exit_code() {
    let folder = env::temp_dir().join(format!("Crafthost empty check {}", std::process::id()));
    fs::create_dir_all(&folder).expect("create the test folder");
    let source = folder.join("empty.rs");
    fs::write(&source, "fn main() {}\n").expect("write the silent child source");
    let exe = folder.join("crafthost.exe");
    let status = std::process::Command::new("rustc")
        .arg(&source)
        .arg("-o")
        .arg(&exe)
        .status()
        .expect("run rustc for the silent child");
    assert!(status.success(), "rustc failed with {status}");

    let clean = r"C:\Windows\System32;C:\Windows";
    let (path, changed) = path_with_folder(clean, &folder.to_string_lossy());
    assert!(changed);
    let error = verify_cli_path_at(&exe, &path).expect_err("silent child must fail");
    assert!(
        error.contains("cmd.exe /D /C \"crafthost --version\""),
        "{error}"
    );
    assert!(error.contains("printed nothing"), "{error}");
    assert!(error.contains("exited with code 0"), "{error}");
    assert!(error.contains("stderr: nothing"), "{error}");
    println!("silent version: ERR {error}");

    let _ = fs::remove_dir_all(&folder);
}
