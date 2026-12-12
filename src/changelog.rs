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
        "The firewall prompt now names Crafthost, not the package tagline.",
        "One amber icon appears in the exe, the window and the title bar.",
        "All text uses characters the bundled font can draw; no broken boxes remain.",
        "Whole buttons, sidebar rows and tabs now react from every edge.",
        "PlayIt email verification is a quiet hint and never blocks a tunnel.",
        "The invite-friends tick survives a server restart and an app restart.",
        "A Classic colour scheme with the old green accent is now available.",
        "The CLI works out of the box: the installed app adds its folder to PATH, and Open CLI opens a terminal. Open desktop returns from the CLI.",
        "This is a mandatory update. A failed download can be postponed for the current session only.",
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
    fn the_release_list_is_the_three_short_bullets() {
        let note = notes_for(VERSION).expect("notes for the running version");
        assert_eq!(
            note.items.first(),
            Some(&"The firewall prompt now names Crafthost, not the package tagline.")
        );
        assert!(note
            .items
            .iter()
            .any(|item| item.contains("mandatory update")));
        assert!(note.items.iter().any(|item| item.contains("Open CLI")));
    }
}
