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
        "Server settings has a MOTD editor now. It previews the two lines as players see them in the server list, with every colour and format code, ready-made examples, and a warning when a line passes 59 visible characters.",
        "Save MOTD writes only the MOTD to that server's server.properties. A running server reads it after a restart; /reload does not reread server.properties, and the card says so.",
        "Server settings can set the icon too: choose PNG, JPEG or WebP, crop the centre square to 64×64, preview it, save it as server-icon.png, or remove the current one. Other formats are refused with a clear message.",
        "The icon is always written as a fresh PNG in one atomic step. A running server shows it after its next restart.",
        "Both cards keep the flat amber design. The app and its tests still listen on loopback only, so no firewall prompt appears.",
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
    fn the_release_list_names_the_motd_editor_and_the_server_icon() {
        let note = notes_for(VERSION).expect("notes for the running version");
        assert!(note.items.iter().any(|item| item.contains("MOTD editor")));
        assert!(note
            .items
            .iter()
            .any(|item| item.contains("server-icon.png")));
        assert!(note
            .items
            .iter()
            .any(|item| item.contains("/reload does not reread")));
        assert!(note
            .items
            .iter()
            .any(|item| item.contains("not a mandatory")));
        assert!(note.items.iter().any(|item| item.contains("loopback")));
    }
}
