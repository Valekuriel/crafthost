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
        "Crafthost 0.5.0 is a stable release for Windows, Linux and Android. It includes all changes planned for 0.4.9.",
        "One-click mod loader setup: choose Vanilla, Paper, Fabric, Quilt, Forge or NeoForge when creating a server or switching software. Loader builds come from the official sources and unsupported Minecraft versions are not offered.",
        "Automatic Java setup: missing Java for Quilt, Forge or NeoForge is downloaded once to the shared cache and the installer runs automatically; legacy Forge and BuildTools get exactly Java 8. Errors name the next step, and the software switch has Retry.",
        "Mods and plugins in the app: Modrinth search filters by software, loader and game version. The installed list shows Update available with a direct Update button and backup, removal asks for confirmation, and an offline curated list with Retry Modrinth replaces an empty error page.",
        "Direct Rename in the Mods list: every installed mod or plugin row has a Rename button, also on remote nodes. It opens a name field with Confirm rename and Cancel rename, checks invalid or duplicate names inline, renames the file in the server folder, keeps .disabled and updates the install record and audit log.",
        "Modpack import reads .mrpack files, previews loader, version and server/client file counts, installs server files with SHA-1 checks and overrides, skips client-only files, writes a safety backup first and lists conflicting files before any change.",
        "Remote nodes: the Mods & Plugins tab installs, updates, disables, renames and removes mods and plugins through the node without local server files. Android uses the app folders for mods, plugins, downloads, picks and temp files; hidden Open folder buttons point to the Files tab.",
        "Themes and dashboard: automatic themes activate by local date for Pride Month (June), Halloween (31 October), Easter weekend, Valentine's Day (14 February) and April Fools' Day (1 April); each optional theme can be switched off or replaced with Amber or Classic, and Settings name the active theme and its period. Winter from 24 December to 5 January stays fixed and cannot be turned off. The Amber palette uses #1c1b19 and #232120 with #d9a441, and the server Dashboard shows live CPU, RAM, disk, players, peaks and a two-minute history; Android now uses the Linux system stats path.",
        "Node overview lists the local computer first and all remote nodes with status, server count, CPU, RAM, disk and last reply, expands server lists on click, shows n/a for offline nodes and uses cards on Android and narrow phones. Local CPU on Android stays n/a because Android 37 denies /proc/stat to apps.",
        "Notifications, server software update notices, one-click Paper build updates, moving a stopped server to another node, web panel crash restart and explanation, collision-safe panel saves and a separate Appearance button are included from the planned 0.4.9 work.",
        "Tests: headless live UI tests cover automatic Java creation and loader installation, the real FPS modpack to a running server, and the full desktop journey from Fabric creation through Modrinth install, rename, confirmed removal, Java 21 setup and reading the server log to Done.",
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
            "One-click mod loader setup",
            "Automatic Java setup",
            "Direct Rename in the Mods list",
            "Confirm rename",
            ".disabled",
            "Modpack import",
            "Remote nodes",
            "Node overview",
            "Local CPU on Android",
            "Notifications",
            "April Fools' Day",
            "fixed and cannot be turned off",
            "full desktop journey",
        ] {
            assert!(all.contains(expected), "the notes must name {expected:?}");
        }
    }
}
