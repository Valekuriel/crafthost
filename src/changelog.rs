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
        "The window now has its own title bar with the Crafthost mark and the exact version. The Linux packages also carry the Crafthost icon in every desktop size, so the dock, the taskbar and About show the real mark.",
        "After an update, a short What's new window shows these notes once. The What's new link in About opens them again at any time.",
        "The desktop app sends one anonymous instance heartbeat at start and then once a minute. It carries only a random install ID, the version and the operating system, and the website counter uses it. The setting is on by default and can be turned off.",
        "The terminal UI keeps every hint on the last row and stays inside a small window. Its server view has a MOTD editor: two lines, a live preview, the same section-sign codes, and Enter saves while Esc cancels.",
        "Linux updates work: the check runs at start, a newer version appears in Crafthost settings, an AppImage replaces itself and restarts, and a .deb or .rpm is downloaded, SHA-256 checked and handed to the system installer. Crafthost never asks for root, and it now says plainly when the installer does not open.",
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
            "title bar",
            "icon in every desktop size",
            "heartbeat",
            "website counter",
            "last row",
            "MOTD editor",
            "AppImage replaces itself",
            "system installer",
            "not a mandatory",
        ] {
            assert!(all.contains(expected), "the notes must name {expected:?}");
        }
    }
}
