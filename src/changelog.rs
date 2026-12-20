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
        "Secrets are masked in logs, audit entries and exports, CLI errors, desktop dialogs and toasts, the web panel, node messages and startup errors on stderr. Home folder names are masked too.",
        "crafthost.log rotates at 512 KiB and keeps one previous file as crafthost.log.1.",
        "CI verifies the systemd unit templates in a dedicated systemd-units job with packaging/systemd/verify-units.sh, and docs/linux-operations.md explains how to run the same check locally.",
        "The Modrinth browser marks client-only modpacks and shaders clearly: they are not installed on the server, and every player must install them in their own client. Modpacks with a server part are recognized separately, and client-only items show no install button.",
        "Desktop dialogs support Escape to close, Enter to confirm and return focus to the previous control. Web panel rows show a visible focus outline.",
        "CLI: --help works after commands, and busy ports and missing arguments give clearer error messages.",
        "Hardened parsing and error paths: bounds-checked reads in archive, HTTP, URL and status parsing, no panic on long Unicode mod file names, and risky production index accesses now return errors.",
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
            "Secrets are masked in logs",
            "audit entries and exports",
            "desktop dialogs and toasts",
            "web panel",
            "node messages",
            "stderr",
            "Home folder names",
            "rotates at 512 KiB",
            "crafthost.log.1",
            "systemd-units job",
            "packaging/systemd/verify-units.sh",
            "docs/linux-operations.md",
            "client-only modpacks and shaders",
            "not installed on the server",
            "every player must install them in their own client",
            "Modpacks with a server part",
            "no install button",
            "Escape to close",
            "Enter to confirm",
            "return focus",
            "visible focus outline",
            "--help works after commands",
            "busy ports",
            "missing arguments",
            "bounds-checked reads",
            "long Unicode mod file names",
            "index accesses now return errors",
        ] {
            assert!(all.contains(expected), "the notes must name {expected:?}");
        }
    }
}
