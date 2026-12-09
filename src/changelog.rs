//! Short notes shown once after the app replaces itself with a new release.
//!
//! The notes are compiled into the build, so showing them needs no network and
//! no HTML. Only the set of versions the user has dismissed is stored in the
//! app data folder.

use std::fs;
use std::path::PathBuf;

use crate::model;
use crate::version::VERSION;

pub struct ReleaseNote {
    pub version: &'static str,
    pub items: &'static [&'static str],
}

/// What changed in each release that ships these notes. The newest entry is
/// shown after an in-app update to that exact version.
pub const RELEASES: &[ReleaseNote] = &[ReleaseNote {
    version: "0.2.2",
    items: &[
        "Updates are saved and installed as crafthost-<version>-windows-x64.exe, and the previous executable is removed.",
        "Java 21 and newer start with --enable-native-access=ALL-UNNAMED, so the JDK native-access warning no longer fills the console. Java 8 and 17 start unchanged.",
        "Test Join opens the correct client jar and checks a missing asset index and the natives before it starts.",
        "Mods & Plugins: search Modrinth for the server's Minecraft version and loader, and install a mod or plugin with its required dependencies, all or nothing.",
        "A short changelog appears once after an update. Dismiss it and it stays closed for that version.",
    ],
}];

/// The notes for one release, with a leading `v` accepted like other version
/// comparisons in the app.
pub fn notes_for(version: &str) -> Option<&'static ReleaseNote> {
    let version = version.trim();
    let version = version
        .strip_prefix('v')
        .or_else(|| version.strip_prefix('V'))
        .unwrap_or(version)
        .trim();
    RELEASES.iter().find(|note| note.version == version)
}

/// The version whose notes must open now. The helper passes the version that
/// it installed; the notes appear only when that is the running build, this
/// build has notes for it, and the user has not dismissed it before.
pub fn pending_version(installed: &str, running: &str, seen: &[String]) -> Option<String> {
    let note = notes_for(installed)?;
    if note.version != running || seen.iter().any(|version| version == note.version) {
        return None;
    }
    Some(note.version.to_string())
}

fn state_path() -> PathBuf {
    model::data_dir().join("changelog-seen.txt")
}

/// Versions whose notes were dismissed, one per line. An unreadable file is
/// treated as empty: the user then sees the notes once and can dismiss them.
pub fn seen_versions() -> Vec<String> {
    fs::read_to_string(state_path())
        .map(|text| {
            text.lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn save_seen(seen: &[String]) -> Result<(), String> {
    let path = state_path();
    let dir = path.parent().unwrap_or_else(|| std::path::Path::new("."));
    fs::create_dir_all(dir)
        .map_err(|error| format!("could not create {}: {error}", dir.display()))?;
    let tmp = path.with_extension("txt.tmp");
    let mut text = seen.join("\n");
    text.push('\n');
    if let Err(error) = fs::write(&tmp, text) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("could not write {}: {error}", tmp.display()));
    }
    fs::rename(&tmp, &path)
        .map_err(|error| format!("could not replace {}: {error}", path.display()))
}

/// The one-time notes window. `open` holds the version whose notes are shown.
#[derive(Default)]
pub struct Changelog {
    pub open: Option<String>,
}

impl Changelog {
    /// Reads the dismissed set and decides whether this launch must show notes.
    pub fn after_update(installed: &str) -> Self {
        let seen = seen_versions();
        Self {
            open: pending_version(installed, VERSION, &seen),
        }
    }

    /// Closes the window and remembers the version, so it never opens again.
    pub fn dismiss(&mut self, version: &str) -> Result<(), String> {
        self.open = None;
        let mut seen = seen_versions();
        if !seen.iter().any(|existing| existing == version) {
            seen.push(version.to_string());
        }
        save_seen(&seen)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_are_found_with_or_without_a_v_prefix() {
        assert_eq!(notes_for("0.2.2").map(|note| note.version), Some("0.2.2"));
        assert_eq!(
            notes_for(" v0.2.2 ").map(|note| note.version),
            Some("0.2.2")
        );
        assert!(notes_for("9.9.9").is_none());
        assert!(notes_for("").is_none());
        assert!(!RELEASES[0].items.is_empty());
    }

    #[test]
    fn notes_open_only_for_the_running_version_and_only_once() {
        assert_eq!(
            pending_version("0.2.2", "0.2.2", &[]),
            Some("0.2.2".to_string())
        );
        assert_eq!(
            pending_version("0.2.2", "0.2.2", &["0.2.2".to_string()]),
            None,
            "a dismissed version must stay closed"
        );
        assert_eq!(
            pending_version("0.2.2", "0.2.1", &[]),
            None,
            "notes must describe the build that is actually running"
        );
        assert_eq!(
            pending_version("9.9.9", "9.9.9", &[]),
            None,
            "a version without compiled notes has nothing to show"
        );
    }
}
