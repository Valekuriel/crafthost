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
    version: crate::version::VERSION,
    items: &[
        "Crafthost 0.5.1 is a Beta pre-release for Windows, Linux and Android. The app shows version 0.5.1 and Android versionCode is 500190; stable stays on 0.5.0.",
        "Player peaks with date and time: the Dashboard and history keep an all-time record plus the highest player count per 15-minute window for 24 hours and per daily window for 30 days, each with its local timestamp. Peaks show count, weekday, date and local time; old player-peaks.json files are migrated and the bounded file compacts old windows.",
        "Dashboard timestamps now include the date and time for every stored peak, also in the web panel.",
        "Signed feature flags from the Crafthost server enable Beta features and fail closed without a valid signature; a valid answer is cached for offline use.",
        "Signed content packages with ES256 deliver themes, guides, translations, loader lists and flag definitions, with admin upload, verification and per-channel activation.",
        "Pinggy tunnels run through an embedded SSH client on Windows, Linux and Android without system ssh or an account; Android offers Pinggy only and the public address answered a real Minecraft status ping.",
        "Android Play Protect documentation covers the targetSdk 28 warning, the file-manager flow with More details and Install anyway, and emulator limits.",
        "The website roadmap separates Here now (current release) from Coming next (planned work) using /api/roadmap data only.",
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
            "Beta pre-release",
            "all-time record",
            "15-minute window",
            "30 days",
            "migrated",
            "date and time",
            "Signed feature flags",
            "ES256",
            "Pinggy",
            "Play Protect",
            "Here now",
            "Coming next",
        ] {
            assert!(all.contains(expected), "the notes must name {expected:?}");
        }
    }
}
