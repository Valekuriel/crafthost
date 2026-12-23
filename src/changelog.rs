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
        "Android: creating a server no longer fails with a read-only file system error. New servers go into the app's own storage folder, and old relative or unwritable server folders in an existing config are moved there at startup. An unwritable folder now shows a clear message with the path and next step.",
        "Every server now has a file manager in the web panel: browse, view and edit small text files, upload, download, create folders, rename, delete files or folders after a confirmation, and upload or extract ZIP archives with path protection. Viewer is read-only, Operator can change and upload, and Admin or Owner can also delete; every change writes an audit entry.",
        "Nodes can now be created, edited, tested and removed in the web panel and desktop app, with status, utilization and free capacity. Nodes with too little free capacity are not offered for new servers, and Operators cannot manage nodes.",
        "Every server now has resource limits for RAM, CPU cores and disk space, with usage warnings on the server and node overview. Operators cannot change limits; Admins and Owners can.",
        "Every server now supports Owner, Admin, Operator and Viewer roles with one-time expiring invites, role changes after confirmation, audit entries and last-owner protection.",
        "Every server now has timed tasks for a console command, restart or backup, with last and next run, a short result list and audit entries.",
        "Mods and plugins from Modrinth can be browsed and installed with exact loader and version checks, required dependencies, an automatic before-install backup and an installed list with update hints.",
        "Automatic backups run on schedule in the web panel, and restoring a backup stops the server, saves a before-restore copy and reports the result.",
        "The web panel player lists send live console commands, saving settings applies the white-list toggle live, and backups pause autosaving and skip the locked session.lock file.",
        "The Windows release executable is a console program again, so PowerShell and cmd wait for CLI commands, guided create reads the terminal and the terminal interface receives keys.",
        "The terminal interface enforces view-only shares, adds Restart server, marks offline nodes and remote ports, refreshes remote servers and reads remote logs and backups from the node.",
        "CLI start, stop, restart and backup stop at once on an offline node; crafthost list and status show Node offline, read remote ports from the node, and tab completion lists all current commands and options.",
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
            "read-only file system error",
            "moved there at startup",
            "file manager in the web panel",
            "Nodes can now be created",
            "resource limits for RAM, CPU cores and disk space",
            "Owner, Admin, Operator and Viewer roles",
            "timed tasks",
            "Modrinth",
            "restoring a backup stops the server",
            "white-list toggle live",
            "Windows release executable is a console program",
            "terminal interface enforces view-only shares",
            "Restart server",
            "Node offline",
            "tab completion lists all current commands",
        ] {
            assert!(all.contains(expected), "the notes must name {expected:?}");
        }
    }
}
