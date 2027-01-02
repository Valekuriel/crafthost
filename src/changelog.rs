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
        "New server types: SpongeVanilla downloads the official runnable server JAR from the Sponge API and runs with Java like the other Java servers. Pumpkin runs as its own native binary without Java, with generated pumpkin.toml, logs/latest.log and console start, stop and restart.",
        "Crafthost 0.5.1 is a normal stable update for Windows, Linux and Android. The app shows version 0.5.1 and Android versionCode is 500190.",
        "Player peaks with weekday, date and local time now sit at the player numbers on the library server card, in the Players tab and beside the Dashboard PLAYERS value. Local servers record their peaks too, not only remote nodes. The saved all-time high keeps its timestamp in player-peaks.json across restarts, and later lower readings do not replace it.",
        "The signed feature flag player_peaks_history is enabled for stable 0.5.1.",
        "Android in-app updates accept larger APKs: the Android APK limit is 160 MiB while desktop packages keep 64 MiB. The update dialog shows the APK size and the Android limit before the download, and an oversized APK points to a manual install from the Crafthost site without blocking desktop updates. The limit applies to builds from 0.5.1 on.",
        "On Linux the Discord bot token and the playit.gg secret now use the freedesktop Secret Service keyring. If no keyring is available, Crafthost falls back to an owner-only 0600 file and shows a one-time notice that explains the fallback.",
        "Discord webhooks now post new notifications (server crashes, restarts, failed tasks, node changes, server updates and high RAM or disk use) while Crafthost or the web panel is open. The notifications card and the web panel can send a test message to the saved webhook and show a clear error for an invalid URL. Mentions are disabled, failed sends go to the app log, and e-mail remains a prepared switch.",
        "Resource alerts record an in-app and Discord notification when a server reaches 85% of its RAM or disk limit on the desktop Dashboard or the web panel overview; the same warning is recorded once per day per server.",
        "The mod permission check reads Fabric mod metadata before a server starts and lists client-only mods in the web panel Start warnings with a clear hint to remove them from the mods folder.",
        "The Discord bot card now has an Application ID field with Save application ID and a step-by-step setup guide (Developer Portal, token, intents, invite link, /status, webhook test, common errors). The invite button uses the saved or package Application ID; Gateway and HTTP errors name 401 Unauthorized and the intents to turn off. The website Guides page has the same guide.",
        "Discord bot live check: the real Crafthost Test bot reached Gateway status Online as Crafthost Test, registered four slash commands and posted a test message in a real server on 2 January 2027. In the channel, /status answered Test server: Offline, /address answered that no public invite address is active, and /status with an unknown server answered with a clear error. A real Discord webhook posted the Crafthost test notification and was deleted again. Not tested live yet: real rate limits and playit.gg remote reachability.",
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
            "normal stable update",
            "0.5.1",
            "500190",
            "SpongeVanilla",
            "Pumpkin",
            "Player peaks",
            "player-peaks.json",
            "player_peaks_history",
            "160 MiB",
            "64 MiB",
            "Secret Service",
            "keyring",
            "0600 file",
            "Not tested live yet",
            "playit.gg",
            "Discord",
            "mod permission check",
            "client-only",
        ] {
            assert!(all.contains(expected), "the notes must name {expected:?}");
        }
    }
}
