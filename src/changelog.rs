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
        "Crafthost 0.5.2 is a Beta pre-release for Windows, Linux and Android. The app shows version 0.5.2 and Android versionCode is 500290; stable stays on 0.5.0.",
        "The Discord bot ships as an optional data/discord_bot.json manifest in the signed content package. The app reads commands and features from the verified package and falls back to the built-in list; packages with token fields are rejected and bot tokens stay out of packages, config and logs.",
        "An optional application_id in the manifest adds an Invite button for the exact Discord bot and commands invite link. Without a valid id the button stays hidden and the card explains why.",
        "The Discord token is stored per platform: DPAPI on Windows, a 0600 file on Linux and AES-GCM with the Android Keystore on Android. The UI shows only a masked hint and can replace or remove the token.",
        "Pinggy is Android-only now and runs through the embedded SSH client. Windows and Linux use playit.gg as the standard tunnel and migrate older Pinggy settings.",
        "The playit.gg setup shows the claim link, opens it in the browser, polls the setup status, exchanges the approval for the agent secret and offers a Copy claim link button.",
        "On hosts without a global IPv6 route Crafthost asks playit.gg for IPv4-only routing before the agent starts.",
        "Content packages are loaded and verified per update channel (Stable, Beta and Dev); the website seeds default packages for Beta and Dev and admins can upload and activate a Stable package.",
        "Not tested yet: a real Discord server with a real bot token, and a real application_id in the published content package; playit.gg remote reachability also still needs an external end-to-end test.",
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
            "Beta pre-release",
            "500290",
            "Discord bot",
            "discord_bot.json",
            "application_id",
            "Invite button",
            "DPAPI",
            "0600",
            "Android Keystore",
            "Android-only",
            "playit.gg",
            "claim link",
            "IPv4-only",
            "Content packages",
            "Stable, Beta and Dev",
            "Not tested yet",
        ] {
            assert!(all.contains(expected), "the notes must name {expected:?}");
        }
    }
}
