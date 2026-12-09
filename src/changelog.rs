//! Short notes shown once after the app starts a newer version.
//!
//! The notes are compiled into the build, so showing them needs no network and
//! no HTML. The previous version the user ran is one field in `config.json`; a
//! new version writes it once at startup. An empty value is normally a fresh
//! install, which has no previous version and must not see the notes; the
//! update helper's notice covers the first build that adds this field.

use crate::model::AppConfig;
use crate::version::VERSION;

pub struct ReleaseNote {
    pub version: &'static str,
    pub items: &'static [&'static str],
}

/// What changed in each release that ships these notes. One constant owns the
/// short list; the changelog window and tests read it from here.
pub const RELEASES: &[ReleaseNote] = &[ReleaseNote {
    version: "0.2.2",
    items: &[
        "Mods & Plugins searches Modrinth and installs a mod or plugin with its required dependencies, all or nothing.",
        "Updates install under their version name.",
        "The Java native-access warning is gone.",
        "Test Join opens the correct client.",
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

/// True when the stored version is older than the running build and the
/// running build has notes. An empty value is a fresh install, and an equal
/// value means this version already ran, so neither shows the notes.
fn show_after_update(previous: &str, running: &str) -> bool {
    let previous = previous.trim();
    if previous.is_empty() || previous == running || notes_for(running).is_none() {
        return false;
    }
    crate::update::compare_versions(previous, running).unwrap_or(false)
}

/// The startup decision. `updated_now` is true only when the update helper
/// relaunched this build. It covers the first update from a build that did not
/// store `last_version` yet; a fresh install never has that notice.
fn show_on_start(previous: &str, running: &str, updated_now: bool) -> bool {
    show_after_update(previous, running)
        || (updated_now && previous.trim().is_empty() && notes_for(running).is_some())
}

/// The one-time notes window. `open` holds the version whose notes are shown.
#[derive(Default)]
pub struct Changelog {
    pub open: Option<String>,
}

impl Changelog {
    /// Reads the previous version from the app settings, records the running
    /// version once, and returns the notes to show. Closing the window needs no
    /// second write: the version is already current.
    pub fn start(cfg: &mut AppConfig, updated_now: bool) -> Self {
        let previous = cfg.last_version.trim().to_string();
        let open = show_on_start(&previous, VERSION, updated_now);
        if previous != VERSION {
            cfg.last_version = VERSION.to_string();
            cfg.save();
        }
        Self {
            open: open.then(|| VERSION.to_string()),
        }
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
    }

    #[test]
    fn notes_open_only_after_a_move_to_a_newer_release() {
        assert!(show_after_update("0.2.1", "0.2.2"));
        assert!(show_after_update("v0.2.1", "0.2.2"));
        assert!(!show_after_update("0.2.2", "0.2.2"));
        assert!(!show_after_update("", "0.2.2"));
        assert!(
            !show_after_update("0.2.3", "0.2.2"),
            "a downgrade has no newer notes"
        );
        assert!(
            !show_after_update("0.2.1", "9.9.9"),
            "a version without compiled notes has nothing to show"
        );
    }

    #[test]
    fn an_update_notice_covers_the_first_build_without_a_stored_version() {
        assert!(show_on_start("", "0.2.2", true));
        assert!(
            !show_on_start("", "0.2.2", false),
            "a fresh install has no previous version"
        );
        assert!(
            !show_on_start("0.2.2", "0.2.2", true),
            "the same version must not show its notes again"
        );
        assert!(show_on_start("0.2.1", "0.2.2", false));
    }

    #[test]
    fn the_release_list_is_the_four_short_bullets() {
        let note = notes_for("0.2.2").expect("0.2.2 notes");
        assert_eq!(note.items.len(), 4);
        assert!(note.items[0].contains("Modrinth"));
        assert!(note.items[0].contains("all or nothing"));
        assert!(note.items[1].contains("version name"));
        assert!(note.items[2].contains("native-access"));
        assert!(note.items[3].contains("Test Join"));
    }
}
