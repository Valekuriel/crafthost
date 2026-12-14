//! Short release notes shown after an update and in Crafthost settings.
//!
//! The notes are compiled into the build, so showing them needs no network and
//! no HTML. The start after an update shows them once; the small What's new
//! link in About opens the same notes again at any time.

pub struct ReleaseNote {
    pub version: &'static str,
    pub items: &'static [&'static str],
}

/// What changed in each release that ships these notes. One constant owns the
/// short list; the notes panel, the About link and tests read it from here.
pub const RELEASES: &[ReleaseNote] = &[ReleaseNote {
    version: env!("CARGO_PKG_VERSION"),
    items: &[
        "A server created or removed with the CLI now appears in an open desktop window within a second, without a restart. The desktop watches the shared config file and shows both directions.",
        "The terminal UI now moves with the arrow keys in GNOME Terminal, xterm, tmux and SSH. Both the `ESC [ A` and `ESC O A` cursor sequences are accepted. Enter opens the selected server, q quits and Esc goes back.",
        "The desktop's New server form now picks a free default name and folder, so Create works after the first server exists instead of refusing a duplicate. A failed creation shows a plain message and writes the reason to `crafthost.log` at INFO level.",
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
    fn the_release_list_names_every_change_in_this_release() {
        let note = notes_for(VERSION).expect("notes for the running version");
        let all = note.items.join("\n");
        for expected in [
            "appears in an open desktop window",
            "without a restart",
            "GNOME Terminal",
            "ESC O A",
            "Enter opens the selected server",
            "free default name and folder",
            "crafthost.log",
            "not a mandatory",
        ] {
            assert!(all.contains(expected), "the notes must name {expected:?}");
        }
    }
}
