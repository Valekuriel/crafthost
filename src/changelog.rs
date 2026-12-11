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
        "The Pro mode block in the server settings is now its own section and no longer sits between the Java settings and the action buttons.",
        "The top bar keeps the same height and the same even spacing on every tab again.",
        "The Players tab now shows each player's real Minecraft head, with cached faces and initials as a fallback.",
        "Scroll bars now match the app style instead of the default bright ones.",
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
    fn the_release_list_is_the_four_short_bullets() {
        let note = notes_for(VERSION).expect("notes for the running version");
        assert_eq!(
            note.items,
            &[
                "The Pro mode block in the server settings is now its own section and no longer sits between the Java settings and the action buttons.",
                "The top bar keeps the same height and the same even spacing on every tab again.",
                "The Players tab now shows each player's real Minecraft head, with cached faces and initials as a fallback.",
                "Scroll bars now match the app style instead of the default bright ones.",
            ]
        );
    }
}
