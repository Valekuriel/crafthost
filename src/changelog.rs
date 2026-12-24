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
        "This is a beta pre-release for testers, not a stable release.",
        "New optional update channel in Crafthost settings for desktop, Android and the web panel: Stable (default) or Beta. Stable users only get normal releases and never see beta builds, so the stable release stays unchanged.",
        "Beta builds get the next beta update through the normal update flow, including a mandatory flag when the feed sets one. Version comparison orders beta.2 above beta.1 and a stable release above its beta builds, so a stable release replaces the beta automatically while the channel stays on Beta for later betas.",
        "Beta builds show a Beta badge beside the version in the app, Android app and web panel so test builds are easy to recognise.",
        "Android version codes now use a shared base per version, so beta builds and the stable release that follows each other always install in the right order.",
        "Automatic seasonal themes in desktop, Android and web panel: Pride Month in June and Halloween on 31 October turn on by date and can be turned off or switched to Amber or Classic; Winter from 24 December to 5 January is fixed and cannot be turned off. The saved normal theme returns after each period, and reduced motion turns the snow off.",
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
            "beta pre-release",
            "update channel",
            "Stable (default) or Beta",
            "never see beta builds",
            "beta.2 above beta.1",
            "stable release replaces the beta automatically",
            "Beta badge",
            "Android version codes",
            "Automatic seasonal themes",
            "Pride Month",
            "Halloween",
            "Winter",
            "cannot be turned off",
        ] {
            assert!(all.contains(expected), "the notes must name {expected:?}");
        }
    }
}
