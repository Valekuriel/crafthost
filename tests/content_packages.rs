//! Integration tests for signed content packages. This file runs as its own
//! test binary so the process-wide content overrides cannot race with the
//! library unit tests.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;

use crafthost::content_packages;
use crafthost::feature_flags::FEATURE_PUBLIC_KEY;
use crafthost::loader::ServerFlavor;
use crafthost::theme::{self, ColorScheme};
use crafthost::update::Channel;

static LOCK: Mutex<()> = Mutex::new(());
static COUNTER: AtomicU32 = AtomicU32::new(0);

const IDENTICAL: &[u8] = include_bytes!("fixtures/content-identical.crafthostpack");
const OVERRIDE: &[u8] = include_bytes!("fixtures/content-override.crafthostpack");

fn temp_dir(name: &str) -> PathBuf {
    let id = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "crafthost-content-test-{}-{}-{id}",
        std::process::id(),
        name
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn active_file(dir: &Path, channel: Channel) -> PathBuf {
    dir.join("content")
        .join(channel.as_str())
        .join("active.crafthostpack")
}

fn write_active(dir: &Path, channel: Channel, bytes: &[u8]) {
    let path = active_file(dir, channel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, bytes).unwrap();
}

fn flip_manifest_payload_char(bytes: &[u8]) -> Vec<u8> {
    let mut copy = bytes.to_vec();
    let len = u32::from_be_bytes([copy[8], copy[9], copy[10], copy[11]]) as usize;
    let manifest = std::str::from_utf8(&copy[12..12 + len]).unwrap();
    let needle = "\"payload\":\"";
    let start = manifest.find(needle).unwrap() + needle.len();
    let absolute = 12 + start;
    copy[absolute] = if copy[absolute] == b'A' { b'B' } else { b'A' };
    copy
}

#[test]
fn identical_and_override_packages_verify_and_apply_cleanly() {
    let _guard = LOCK.lock().unwrap();
    let dir = temp_dir("override");

    // The first package carries exactly the built-in content: nothing changes.
    write_active(&dir, Channel::Beta, IDENTICAL);
    let info = content_packages::load_installed(&dir, Channel::Beta).expect("identical loads");
    assert_eq!(info.version, "2026.12.31.1");
    assert_eq!(info.channel, "beta");
    assert_eq!(info.files_count, 5);
    assert_eq!(info.source, "saved copy");
    assert_eq!(ColorScheme::Amber.label(), "Amber");
    assert_eq!(*ColorScheme::Amber.palette(), theme::AMBER);
    assert_eq!(ColorScheme::Classic.label(), "Classic");
    assert_eq!(*ColorScheme::Classic.palette(), theme::CLASSIC);
    assert_eq!(*ColorScheme::AprilFools.palette(), theme::APRIL_FOOLS);
    assert_eq!(ServerFlavor::Vanilla.label(), "Vanilla");
    assert_eq!(
        ServerFlavor::Vanilla.description(),
        "Official Mojang server. No mods or plugins."
    );
    assert_eq!(
        ServerFlavor::Velocity.proxy_versions(),
        &["3.5.1", "3.4.0", "3.1.1"]
    );
    assert_eq!(ServerFlavor::BungeeCord.proxy_versions(), &["latest"]);
    assert_eq!(
        content_packages::active_guides_title().as_deref(),
        Some("Get Crafthost running on your platform.")
    );
    assert_eq!(content_packages::active_guides_blocks(), 3);
    let flags = content_packages::active_flag_definitions();
    assert!(flags.iter().any(|f| f.key == "player_peaks_history"));
    assert_eq!(flags.len(), 1);

    // A newer signed package can change content without a new app build.
    write_active(&dir, Channel::Beta, OVERRIDE);
    let info = content_packages::load_installed(&dir, Channel::Beta).expect("override loads");
    assert_eq!(info.version, "2026.12.31.2");
    assert_eq!(ColorScheme::Amber.label(), "Amber Custom");
    assert_eq!(
        ColorScheme::Amber.palette().accent,
        egui::Color32::from_rgb(1, 2, 3)
    );
    // Unchanged entries still match the built-ins.
    assert_eq!(ColorScheme::Classic.label(), "Classic");
    assert_eq!(ColorScheme::Classic.palette().accent, theme::CLASSIC.accent);
    assert_eq!(ServerFlavor::Vanilla.label(), "Vanilla Custom");
    assert_eq!(
        ServerFlavor::Vanilla.description(),
        "Custom vanilla description."
    );
    assert_eq!(ServerFlavor::Velocity.proxy_versions(), &["9.9.9"]);
    assert_eq!(ServerFlavor::Paper.label(), "Paper");
    assert_eq!(
        content_packages::translate("test.custom"),
        Some("custom value")
    );
    let flags = content_packages::active_flag_definitions();
    assert!(flags.iter().any(|f| f.key == "new_flag_from_package"));
    assert_eq!(flags.len(), 2);

    // Removing the package restores every built-in value.
    content_packages::remove_installed(&dir, Channel::Beta).unwrap();
    assert!(content_packages::load_installed(&dir, Channel::Beta).is_none());
    assert_eq!(ColorScheme::Amber.label(), "Amber");
    assert_eq!(*ColorScheme::Amber.palette(), theme::AMBER);
    assert_eq!(ServerFlavor::Vanilla.label(), "Vanilla");
    assert_eq!(
        ServerFlavor::Velocity.proxy_versions(),
        &["3.5.1", "3.4.0", "3.1.1"]
    );
    assert!(content_packages::active_flag_definitions().is_empty());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn manifest_checksums_signature_channel_and_version_fail_closed() {
    let _guard = LOCK.lock().unwrap();
    let parsed =
        content_packages::parse_package(IDENTICAL, "beta", "0.5.0").expect("fixture verifies");
    assert_eq!(parsed.payload.version, "2026.12.31.1");
    assert_eq!(parsed.payload.min_app_version, "0.5.0");
    assert_eq!(parsed.payload.files.len(), 5);
    assert_eq!(
        parsed
            .payload
            .files
            .iter()
            .map(|f| f.path.as_str())
            .collect::<Vec<_>>(),
        vec![
            "data/feature_flags.json",
            "data/guides.json",
            "data/loaders.json",
            "data/themes.json",
            "data/translations.json"
        ]
    );
    assert_eq!(parsed.content.themes.len(), 8);
    assert_eq!(parsed.content.loaders.len(), 16);
    assert_eq!(parsed.content.flags.len(), 1);
    assert_eq!(parsed.content.guides_blocks, 3);
    assert!(FEATURE_PUBLIC_KEY.starts_with("BJCem6"));

    // Broken signature: a single changed manifest character is rejected.
    let broken_signature = flip_manifest_payload_char(IDENTICAL);
    let error = content_packages::parse_package(&broken_signature, "beta", "0.5.0")
        .expect_err("broken signature must fail");
    assert!(error.contains("signature"), "{error}");

    // Broken file checksum: a single changed content byte is rejected.
    let mut broken_file = IDENTICAL.to_vec();
    let last = broken_file.len() - 1;
    broken_file[last] ^= 0xFF;
    let error = content_packages::parse_package(&broken_file, "beta", "0.5.0")
        .expect_err("checksum mismatch must fail");
    assert!(error.contains("checksum mismatch"), "{error}");

    // Wrong channel, older app, truncated and wrong magic all fail.
    let error = content_packages::parse_package(IDENTICAL, "stable", "0.5.0")
        .expect_err("channel mismatch must fail");
    assert!(error.contains("another channel"), "{error}");
    let error =
        content_packages::parse_package(IDENTICAL, "beta", "0.4.9").expect_err("old app must fail");
    assert!(error.contains("needs app version"), "{error}");
    let mut truncated = IDENTICAL.to_vec();
    truncated.truncate(truncated.len() - 10);
    assert!(content_packages::parse_package(&truncated, "beta", "0.5.0").is_err());
    let mut bad_magic = IDENTICAL.to_vec();
    bad_magic[0] = b'X';
    let error = content_packages::parse_package(&bad_magic, "beta", "0.5.0")
        .expect_err("bad magic must fail");
    assert!(error.contains("unknown format"), "{error}");
}

#[test]
fn damaged_active_package_falls_back_to_previous_and_then_builtin() {
    let _guard = LOCK.lock().unwrap();
    let dir = temp_dir("fallback");
    // previous = older valid package, active = newer but damaged package.
    let previous = dir
        .join("content")
        .join("beta")
        .join("previous.crafthostpack");
    fs::create_dir_all(previous.parent().unwrap()).unwrap();
    fs::write(&previous, IDENTICAL).unwrap();
    let mut damaged = OVERRIDE.to_vec();
    let last = damaged.len() - 1;
    damaged[last] ^= 0xFF;
    write_active(&dir, Channel::Beta, &damaged);

    let info = content_packages::load_installed(&dir, Channel::Beta)
        .expect("falls back to the previous valid package");
    assert_eq!(info.version, "2026.12.31.1");
    assert_eq!(info.source, "saved copy");
    // The fallback was promoted to active and keeps working.
    let promoted = fs::read(active_file(&dir, Channel::Beta)).unwrap();
    assert_eq!(promoted, IDENTICAL);
    assert_eq!(ColorScheme::Amber.label(), "Amber");

    // A damaged signature in both slots leaves only the built-ins.
    let bad_sig = flip_manifest_payload_char(OVERRIDE);
    let active = active_file(&dir, Channel::Beta);
    fs::write(&active, &bad_sig).unwrap();
    fs::write(&previous, flip_manifest_payload_char(IDENTICAL)).unwrap();
    assert!(content_packages::load_installed(&dir, Channel::Beta).is_none());
    assert_eq!(*ColorScheme::Amber.palette(), theme::AMBER);
    assert_eq!(ServerFlavor::Vanilla.label(), "Vanilla");
    assert!(content_packages::active_flag_definitions().is_empty());

    // A package for beta is never loaded on stable.
    write_active(&dir, Channel::Stable, IDENTICAL);
    assert!(content_packages::load_installed(&dir, Channel::Stable).is_none());
    content_packages::clear_active();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn progress_fraction_is_bounded() {
    let mut progress = content_packages::ContentProgress {
        phase: "downloading".to_string(),
        downloaded: 50,
        total: 200,
        version: "2026.12.31.1".to_string(),
    };
    assert!((progress.fraction() - 0.25).abs() < f32::EPSILON);
    progress.downloaded = 500;
    assert_eq!(progress.fraction(), 1.0);
    progress.phase = "checking".to_string();
    assert_eq!(progress.fraction(), 0.0);
}
