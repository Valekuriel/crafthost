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
        "This is a normal update, not a mandatory one.",
        "Web panel player lists now send live console commands to a running server: whitelist adds and removals, offline UUID edits with whitelist reload, and operator and ban changes.",
        "Saving server settings in the web panel applies the white-list toggle live and keeps the saved values after the server rewrites server.properties.",
        "Backups from the web panel pause autosaving, flush the world before archiving and resume saves; backups skip Minecraft's locked session.lock file.",
        "Web panel layout fixes keep sidebar server rows and node cards inside the rail, keep Modrinth result details on one line, align the settings name field and pack Your account forms into balanced columns.",
        "Rotating a node token keeps the one-time token box with Copy and Hide visible; account actions follow the server role rules and Back to servers buttons are available on Accounts and Audit.",
        "The web panel explains why a resource pack cannot be served, shows create and load errors inside their own views, explains that player and settings edits reach a running server live, and explains when the panel cannot be reached.",
        "The Windows release executable is a console program again, so PowerShell and cmd wait for CLI commands, guided create reads the terminal and the terminal UI receives keys.",
        "The terminal interface enforces view-only shares, adds Restart server, marks offline nodes and remote ports, refreshes remote servers and reads remote logs and backups from the node.",
        "CLI start, stop, restart and backup stop at once on an offline node; crafthost list and status show Node offline, read remote ports from the node, and tab completion lists all current commands and options.",
        "Desktop server cards show the node name and the library summary names offline nodes; remote server tabs point to the web panel or node data instead of the local folder, and Desktop Settings hides the local MOTD and icon editor for remote servers.",
        "The terminal interface no longer bypasses control access, and CLI and TUI starts write a Server start audit entry.",
        "This release ships Windows and Linux desktop builds only; no Android APK is included.",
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
            "Web panel player lists now send live console commands",
            "whitelist reload",
            "white-list toggle live",
            "resume saves",
            "session.lock",
            "inside the rail",
            "one-time token box with Copy and Hide",
            "shows create and load errors inside their own views",
            "Windows release executable is a console program",
            "terminal interface enforces view-only shares",
            "Restart server",
            "Node offline",
            "tab completion lists all current commands",
            "node name",
            "hides the local MOTD and icon editor for remote servers",
            "Server start audit entry",
            "no Android APK is included",
        ] {
            assert!(all.contains(expected), "the notes must name {expected:?}");
        }
    }
}
