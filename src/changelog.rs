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
        "The web panel now fits phone screens: a phone-first navigation bar with Dashboard, Servers, Nodes and Create, server cards, and tables, forms, console output and controls sized for 360-430 px displays.",
        "The web panel and remote nodes now support chunked file upload and download, backup restore with an undo copy and retention, server creation on a chosen node, and node CPU, memory and disk stats.",
        "The Dashboard shows a clearly marked Void Hosting partner card with plan facts and a View plans link; it makes no network call unless clicked.",
        "Installed resource packs are checked before serving, bad packs are marked Cannot serve, and modern pack.mcmeta min_format and max_format values are accepted and kept when packs are merged.",
        "Open CLI on Windows now opens a PowerShell console that waits for the terminal UI and exits with it, and the terminal UI reads its own keys without a blocked input lock.",
        "Accounts can rename themselves, and the owner or an admin can rename accounts they manage; the change uses the normal name rules and writes an audit entry.",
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
            "phone screens",
            "Dashboard, Servers, Nodes and Create",
            "360-430 px",
            "chunked file upload and download",
            "backup restore with an undo copy and retention",
            "server creation on a chosen node",
            "node CPU, memory and disk stats",
            "Void Hosting",
            "View plans",
            "min_format",
            "max_format",
            "Cannot serve",
            "Open CLI on Windows",
            "waits for the terminal UI",
            "rename themselves",
            "owner or an admin",
            "audit entry",
        ] {
            assert!(all.contains(expected), "the notes must name {expected:?}");
        }
    }
}
