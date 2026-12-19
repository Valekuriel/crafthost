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
        "Windows: the Defender exclusion fix works again.",
        "Remote nodes: HTTPS node agent with enrollment and pairing, remote Modrinth install, remote server delete with files, and --bind for reachable addresses.",
        "Node health polling shows the status, agent version and last response in the node list. Reconnect uses backoff, an offline notice appears once per status change, and a restart reconciles running servers as running (untracked) without a double start.",
        "Web panel security: CSRF protection, a new session id after login, brute-force limits, path traversal and symlink checks, request and upload size limits, certificate pinning without a release switch, and private secret files.",
        "Audit log: filters by user, action and time range plus CSV and JSON export in the desktop app and web panel. The newest 500 entries load, and the full log is kept.",
        "Admin controls: password reset with forced change, deactivate and reactivate accounts, API keys with expiry and revoke, and optional two-factor login with a QR code and recovery codes.",
        "Linux: systemd unit templates for the panel and node, reverse proxy examples, and upgrade and rollback docs.",
        "Performance: the audit table, mods view and sidebar no longer rebuild their data every frame.",
        "Android test launcher: no dependency on window focus, timeouts per step, a log file, and crash-free emulator flags.",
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
            "Defender exclusion",
            "HTTPS node agent with enrollment and pairing",
            "remote Modrinth install",
            "remote server delete with files",
            "--bind",
            "Node health polling",
            "agent version and last response",
            "Reconnect uses backoff",
            "offline notice appears once",
            "running (untracked)",
            "without a double start",
            "CSRF protection",
            "new session id after login",
            "brute-force limits",
            "path traversal and symlink checks",
            "request and upload size limits",
            "certificate pinning",
            "private secret files",
            "filters by user, action and time range",
            "CSV and JSON export",
            "newest 500 entries",
            "password reset with forced change",
            "deactivate and reactivate accounts",
            "API keys with expiry and revoke",
            "two-factor login with a QR code and recovery codes",
            "systemd unit templates for the panel and node",
            "reverse proxy examples",
            "upgrade and rollback docs",
            "audit table, mods view and sidebar",
            "Android test launcher",
            "no dependency on window focus",
            "timeouts per step",
            "log file",
            "crash-free emulator flags",
        ] {
            assert!(all.contains(expected), "the notes must name {expected:?}");
        }
    }
}
