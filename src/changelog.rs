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
        "Crafthost 0.4.8 is a stable release for Windows, Linux and Android. It includes every change from 0.4.8-beta.1 and 0.4.8-beta.2.",
        "Automatic seasonal themes have a master switch and one switch per theme; Winter from 24 December to 5 January stays forced, Easter weekend and Valentine's Day are new themes shared by desktop, terminal, Android and web panel, and reduced motion turns the snow off.",
        "An open desktop window takes over an appearance change made in the web panel without a restart.",
        "The optional Stable or Beta update channel is shared by desktop, Android and web panel, beta builds carry a Beta badge, and the next stable release replaces a beta automatically while the channel stays on Beta.",
        "Android: the managed Java runtime finds libc++_shared.so again, so Paper and Vanilla servers start on Java 25 after an in-app update.",
        "The web panel console gains Clear, Copy and Load latest.log, Players shows player heads, Op and Kick actions and refused joins with one-click whitelist, and Test join shows the LAN address, port and protocol version.",
        "The web panel Files tab can install a jar, zip, mrpack or plugin from the node and refuses stale server.properties saves, Settings edits the MOTD with a preview and the server icon, and Startup adds Pro mode with a custom launch command and Reset launch.",
        "The web panel Nodes section offers Pair a node, Connect as node, Stop node agent and Disable, Enable and Reconnect, and the wide layout keeps server cards visible with global CPU and memory peaks.",
        "The web panel sign-in and all views load again after a script escape fix; the create form uses safe defaults, warns about network drives, resets the MOTD and start checkbox, and shows slow hints, while settings, file, backup and network-drop messages are clearer and keep keyboard focus.",
        "Downloads and updates: the Devices & downloads card and the web panel About card list every system with a direct link to its newest file, Download update links the package for the running computer, the top bar shows the version and Update ready pill, and choosing Stable or Beta runs the check at once.",
        "Move to installed works in place for a portable copy in the standard Crafthost folder, empty screens give first steps, long names shorten with the full name on hover, Test join uses a detected Minecraft client for online-mode servers, and a port-in-use error points to the free port in Settings.",
        "The website serves /updates.json for Stable and Beta, lists beta pre-releases on the roadmap and keeps the beta feed on the newest beta when GitHub cannot be reached.",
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
            "0.4.8-beta.2",
            "Automatic seasonal themes",
            "libc++_shared.so",
            "Load latest.log",
            "Pair a node",
            "script escape fix",
            "Devices & downloads",
            "Stable or Beta",
            "Move to installed",
            "first steps",
            "port-in-use",
            "/updates.json",
        ] {
            assert!(all.contains(expected), "the notes must name {expected:?}");
        }
    }
}
