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
        "The Mods & Plugins tab is now a three-column Modrinth browser: server-type categories, live game-version, loader and category filters, endless scrolling, the closest matching build and resource packs served with their real SHA-1.",
        "playit.gg states are separate and the dashboard button is one click away; the same tunnel and last address survive Stop. The Players tab asks the server for a real count, and Import Minecraft world lists worlds from the real save folders with source and version.",
        "Import and version migration warn when the world is newer than the server. Terms and Privacy stay accepted until their text changes.",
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
            note.items,
            &[
                "The Mods & Plugins tab is now a three-column Modrinth browser: server-type categories, live game-version, loader and category filters, endless scrolling, the closest matching build and resource packs served with their real SHA-1.",
                "playit.gg states are separate and the dashboard button is one click away; the same tunnel and last address survive Stop. The Players tab asks the server for a real count, and Import Minecraft world lists worlds from the real save folders with source and version.",
                "Import and version migration warn when the world is newer than the server. Terms and Privacy stay accepted until their text changes.",
            ]
        );
    }
}
