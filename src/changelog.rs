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
        "This is a beta pre-release for testers, not a stable release. It includes all changes from 0.4.8-beta.1.",
        "Web panel: settings save on a real Minecraft server again. Escaped values such as level-type=minecraft:normal and colons in the MOTD are shown and accepted as plain text.",
        "Web panel: the server status stays current on every tab, server cards update the player count and resource values every few seconds, running phone cards show one Play button for the console, the settings explain the less obvious switches, and a failed settings load shows an error and disables the form instead of leaving older values. Saving settings while the server runs reminds you to restart, creating a server shows a short step list and clears the MOTD and auto-start choice for the next server, and the create and update flows explain errors and the chosen channel more clearly.",
        "Downloads: the Devices & downloads card in Crafthost settings and the About & updates card in the web panel list every system with a direct link to its newest file, this device first. With Beta selected, both open the beta files they name.",
        "Updates: desktop, Android and the web panel share one Stable or Beta choice, a channel switch in the web panel runs the update check at once, and a running beta on Stable says that no newer stable release is out yet.",
        "Move to installed now works in place when crafthost.exe already sits in the standard Crafthost folder with a portable marker, and the installation hint explains that in-place switch.",
        "A server that stops at once because its port is already in use now points to the port field in server Settings.",
        "Linux .deb and .rpm beta packages carry a beta version in their package metadata so the stable 0.4.8 package stays newer than its beta builds; the published file names stay unchanged.",
        "The website beta feed stays on the newest beta when GitHub cannot be reached, keeps long notes under the updater's 16 KiB limit and names the newest beta on the roadmap.",
        "Getting started: the desktop empty screen and the web panel empty lists give the first steps. The web panel create form prefills Paper, the latest stable Minecraft version, 4 GB memory, 20 players and Start after creation, explains what a node is, and shows a plain hint when a server or Java download is slow. A missing Java runtime points to Install Java in the server's Startup tab.",
        "Test join uses a detected Minecraft client automatically for online-mode servers, without changing settings; a manual choice is kept and offline-mode servers still use the Crafthost test client.",
        "Phones: the Send command button spans the row under the input and file names start at the left. Long server and world names wrap in the web panel and shorten with the full name on hover in the desktop sidebar and world picker.",
        "A full disk now shows a clear hint to free space and try again in file, upload, ZIP, install and backup errors, and a brief web panel network drop keeps the screen usable and shows one reconnect notice that clears by itself.",
        "The web panel top bar shows the running Crafthost version and an Update ready pill when a newer build is available. Saving settings, startup, names, sharing, members, tasks and account forms keeps keyboard focus on the control you used, rebuilt member, share, schedule and token lists keep focus in place, and the account creation and own-password forms use separate password fields. The offline create form says to type a version such as 1.21.4, and choosing a node updates its capacity hint and preflight check once.",
        "Web panel: searching Modrinth, loading versions and installing a modpack or file show a status line, with a slow hint after nine seconds while files and hashes are checked. The create form warns when the server folder is on a network drive and explains that a local folder is more reliable.",
        "The desktop Server Assistant, crafthost create and the web panel preflight show a non-blocking Folder warning when the server folder is on a network drive; creating the server still works.",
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
            "0.4.8-beta.1",
            "level-type=minecraft:normal",
            "server status stays current on every tab",
            "Devices & downloads",
            "Stable or Beta",
            "Move to installed",
            "in-place switch",
            "player count",
            "less obvious switches",
            "failed settings load",
            "port field in server Settings",
            "package metadata",
            "beta feed",
            "first steps",
            "explains what a node is",
            "download is slow",
            "Test join uses a detected",
            "Send command button",
            "full disk",
            "reconnect notice",
            "network drive",
            "slow hint",
            "loading versions",
            "non-blocking Folder warning",
        ] {
            assert!(all.contains(expected), "the notes must name {expected:?}");
        }
    }
}
