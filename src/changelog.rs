//! Short release notes shown in Crafthost settings.
//!
//! The notes are compiled into the build, so showing them needs no network and
//! no HTML. They are not a one-time panel: About reads the notes for the running
//! version every time it is open.

pub struct ReleaseNote {
    pub version: &'static str,
    pub items: &'static [&'static str],
}

/// What changed in each release that ships these notes. One constant owns the
/// short list; the About card and tests read it from here.
pub const RELEASES: &[ReleaseNote] = &[ReleaseNote {
    version: env!("CARGO_PKG_VERSION"),
    items: &[
        "New Dashboard tab: current CPU and RAM for every server, RAM as a percent of the server's own memory limit, and the server folder size in MB and GB.",
        "The dashboard keeps the highest CPU and RAM since the app started, with the time of each peak. Samples run in the background with a timeout, so a slow server or a huge folder shows n/a and never freezes the app.",
        "Mods & Plugins: Installed now lists every category at once and shows the folder each file landed in. Browsing starts on the server's own category, so no file needs a category choice.",
        "The runtime line counts the build a server really uses once. Shared caches and extra copies no longer make one server look like three runtimes.",
        "The built-in resource-pack host listens on 127.0.0.1 only. Lan sharing is a checkbox with the firewall warning beside it, so Windows asks for network access only after that click, never at startup and never from a test.",
        "This is a normal feature update, not a mandatory one.",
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
    fn the_release_list_names_the_dashboard_and_the_two_fixes() {
        let note = notes_for(VERSION).expect("notes for the running version");
        assert!(note.items.iter().any(|item| item.contains("Dashboard")));
        assert!(note.items.iter().any(|item| item.contains("Installed")));
        assert!(note
            .items
            .iter()
            .any(|item| item.contains("runtime line counts")));
        assert!(note
            .items
            .iter()
            .any(|item| item.contains("not a mandatory")));
        assert!(note.items.iter().any(|item| item.contains("127.0.0.1")));
    }
}
