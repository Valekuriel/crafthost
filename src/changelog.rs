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
        "Server-side Modrinth modpack install: .mrpack packs install their server files, verify every SHA-1 hash, apply overrides/ and server-overrides/ (never client-overrides/), skip client-only files with a report, and stage files before moving them into the server folder. Desktop, web panel and nodes share the same installer.",
        "The Modrinth browser offers server installation for modpacks with a server part and keeps client-only modpacks and shaders out of installs.",
        "Outbound node agent: crafthost node registers and sends heartbeats with a node token and opens no local port. The panel adds token nodes, shows server count and load, rotates tokens and handles offline reports. The agent retries with backoff and explains expired, disabled or unreachable panel errors clearly.",
        "Pairing codes work without an open node port: crafthost node pair stores the derived node token in node_token; the Nodes dialog adds a token node from a 10-minute code or pairing link without contacting a listener. The same-device path works, and a missing panel service shows a clear message instead of a raw socket error.",
        "Web panel server operations reach desktop parity: start, stop, restart and kill with pending states and double-click locks; live console and commands; players and whitelist; installed mods and plugins with Modrinth install, update and uninstall; server settings; backups with restore, delete and retention; node token rotation and removal. Roles, permissions and audit entries stay enforced.",
        "The server header draws a neutral Crafthost motif instead of enlarging a server-icon.png file from the server folder as a backdrop. Server icons remain available in Settings.",
        "Loopback-bound servers skip the Windows Firewall prompt and rule check.",
        "Node and panel docs cover the token agent, pairing without a port and systemd setup.",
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
            "Server-side Modrinth modpack install",
            ".mrpack",
            "SHA-1 hash",
            "overrides/",
            "server-overrides/",
            "client-overrides/",
            "modpacks with a server part",
            "Outbound node agent",
            "opens no local port",
            "rotates tokens",
            "Pairing codes work without an open node port",
            "node_token",
            "pairing link",
            "same-device path",
            "missing panel service",
            "Web panel server operations reach desktop parity",
            "double-click locks",
            "Modrinth install, update and uninstall",
            "node token rotation and removal",
            "neutral Crafthost motif",
            "server-icon.png",
            "Loopback-bound servers skip the Windows Firewall prompt",
            "no Android APK is included",
        ] {
            assert!(all.contains(expected), "the notes must name {expected:?}");
        }
    }
}
