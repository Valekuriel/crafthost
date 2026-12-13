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
        "Fix PATH now proves the command again. The windowed program no longer attaches a shell console over redirected output, so the version check reads the real answer.",
        "When the check fails, it names the exact command, what came back or that nothing came back, and the exit code.",
        "This is a mandatory update. It fixes the PATH repair check.",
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
    fn the_release_list_names_the_path_check_fix() {
        let note = notes_for(VERSION).expect("notes for the running version");
        assert!(note.items.iter().any(|item| item.contains("Fix PATH")));
        assert!(note.items.iter().any(|item| item.contains("exact command")));
        assert!(note.items.iter().any(|item| item.contains("exit code")));
        assert!(note
            .items
            .iter()
            .any(|item| item.contains("mandatory update")));
    }
}
