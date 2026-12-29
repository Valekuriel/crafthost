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
        "Crafthost 0.4.9 is a stable release for Windows, Linux and Android.",
        "Notifications: a Notifications bell in the desktop app and the web panel opens one shared list of the newest 100 events, such as crashes, automatic restarts, failed tasks, automatic backups and nodes going online or offline. The same event is not repeated within 24 hours and an entry is hidden only after reading or clearing.",
        "Notification settings are shared by desktop and web panel; in-app notifications are on by default and the prepared Discord webhook and e-mail fields check and save input but send nothing yet.",
        "Crash restart and explanation in the web panel: a crashed server with automatic restart restarts once even when only the web panel runs, with crash and restart notifications and an audit entry; the Overview explains what happened and what to do next.",
        "Software update notice: Crafthost checks Vanilla and Paper servers for a newer Minecraft release or Paper build, in the desktop Dashboard, the web panel Overview and as a notification. Remote nodes are checked through their node, offline nodes are skipped and Pro mode servers stay untouched.",
        "Choosing the same Paper software and version again installs the latest Paper build with a safety backup and keeps plugins and worlds.",
        "Move a stopped server to another node from desktop Settings or the web panel Settings > Node; every file except session.lock is copied, Java is chosen on the target node, backups and the old folder stay, and the move is audited.",
        "Manual node enrollment keeps the typed name as the node label, and the node guide now describes Android phones as nodes that open no port and connect out to the panel.",
        "The web panel schedule hint says that the web panel runs due backups, tasks and crash restarts while it is open, header toasts stay visible beside the notification bell, panel saves are collision-safe, and a separate Appearance button opens the theme choice directly.",
        "Clearer hints and Java install: the new-server dialog no longer shows a wrong Java hint while the version list loads, a failed Java folder move retries and then names the target folder and next steps, the Java runtime label says reused from shared cache, a stale cleanup report disappears after a successful Java install, and the device list names the running device and version.",
        "Tests and guide: tests work in their own temporary data folders instead of the real app configuration, an end-to-end test connects two Crafthost instances over the real LAN IPv4 address, and docs/node-agent.md has a short manual test guide.",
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
            "stable release",
            "Notifications",
            "newest 100",
            "24 hours",
            "Discord webhook",
            "web panel",
            "newer Minecraft release or Paper build",
            "latest Paper build",
            "Move a stopped server to another node",
            "Android phones as nodes",
            "Appearance",
            "reused from shared cache",
            "LAN IPv4",
        ] {
            assert!(all.contains(expected), "the notes must name {expected:?}");
        }
    }
}
