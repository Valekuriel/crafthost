//! Short release notes shown in Crafthost settings.
//!
//! The notes are compiled into the build, so showing them needs no network and
//! no HTML. They are not a one-time panel: About reads the notes for the running
//! version every time it is open.

pub struct ReleaseNote {
    pub version: &'static str,
    pub items: &'static [&'static str],
}

/// What changed in each release that ships these notes. One constant owns the
/// short list; the About card and tests read it from here.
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
