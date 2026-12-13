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
    version: env!("CARGO_PKG_VERSION"),
    items: &[
        "crafthost create makes a server from flags, or asks the same questions as the Server Assistant with a default in brackets for every answer.",
        "Create reuses the Assistant rules for the first free port, recommended memory, name and folder checks and the Java version. It can import a world, enable Pro Mode and accept the EULA.",
        "crafthost with no arguments now prints the short help. crafthost cli is an alias for the terminal interface, gui opens the desktop app, and --help lists every command and alias.",
        "The terminal interface reacts to arrow keys at once and repaints only the rows that changed. Ports, logs and backups load on a background thread instead of in the draw path.",
        "This is a normal update, not a mandatory one.",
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
    use crate::version::VERSION;

    #[test]
    fn notes_are_found_with_or_without_a_v_prefix() {
        assert_eq!(notes_for(VERSION).map(|note| note.version), Some(VERSION));
        assert_eq!(
            notes_for(&format!(" v{VERSION} ")).map(|note| note.version),
            Some(VERSION)
        );
        assert!(notes_for("9.9.9").is_none());
        assert!(notes_for("").is_none());
    }

    #[test]
    fn the_release_list_names_create_the_aliases_and_the_tui_speed_fix() {
        let note = notes_for(VERSION).expect("notes for the running version");
        assert!(note
            .items
            .iter()
            .any(|item| item.contains("crafthost create")));
        assert!(note.items.iter().any(|item| item.contains("crafthost cli")));
        assert!(note.items.iter().any(|item| item.contains("arrow keys")));
        assert!(note.items.iter().any(|item| item.contains("normal update")));
        assert!(!note
            .items
            .iter()
            .any(|item| item.to_lowercase().contains("mandatory update")));
    }
}
