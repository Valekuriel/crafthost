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
        "This is a normal update, not a mandatory one.",
        "The server library is back to two-column hero cards with a banner image, status badge, loader, version and port chips, a stats row and card actions. The web panel Dashboard shows the same server cards.",
        "The web panel has a Feedback button and form for bugs, ideas and praise. It sends through a validated, rate-limited proxy to the same feedback form as the desktop app.",
        "The desktop app sends one stopped heartbeat on a clean exit, so the website drops its count at once. The heartbeat now reports how many Minecraft servers are Running, and the website counter adds up those running servers instead of counting open apps.",
        "A new start chooser asks for Desktop servers, Web panel or CLI and can remember the choice. The top-bar Hub is always reachable and switches between Desktop servers, Web panel, CLI, Settings and Accounts, with panel status and Open again and Stop panel controls.",
        "Choosing Web panel starts the local panel when needed and signs the local account in with a short-lived single-use token. The Hub shows the panel status.",
        "The web panel has an Accounts view for owners and admins and a Your account view for every signed-in user, with display name and password changes.",
        "The Void Hosting partner card now shows on the landing screen, server list and per-server Dashboard with the short Partner label. It makes no network call unless clicked.",
        "Every settings screen now has a short plain help line under each option that explains what it does and what changes when it is on or off.",
        "This release ships Windows and Linux desktop builds only; no Android app or APK is included.",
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
            "normal update, not a mandatory",
            "two-column hero cards",
            "web panel Dashboard shows the same server cards",
            "Feedback button and form",
            "validated, rate-limited proxy",
            "stopped heartbeat",
            "how many Minecraft servers are Running",
            "running servers instead of counting open apps",
            "start chooser",
            "Desktop servers, Web panel, CLI, Settings and Accounts",
            "Open again and Stop panel",
            "single-use token",
            "Accounts view",
            "Your account",
            "display name and password changes",
            "Void Hosting partner card",
            "landing screen, server list and per-server Dashboard",
            "short Partner label",
            "plain help line",
            "Windows and Linux desktop builds only",
            "no Android app or APK",
        ] {
            assert!(all.contains(expected), "the notes must name {expected:?}");
        }
    }
}
