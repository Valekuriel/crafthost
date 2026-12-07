use std::path::Path;

use anyhow::Result;

use crate::minecraft::Properties;

/// Common starting points for a server. Presets only write gameplay keys; the
/// port, MOTD, world name/seed and whitelist are deliberately preserved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerPreset {
    Smp,
    Pvp,
    Creative,
    Hardcore,
}

impl ServerPreset {
    pub const ALL: [Self; 4] = [Self::Smp, Self::Pvp, Self::Creative, Self::Hardcore];

    pub fn label(self) -> &'static str {
        match self {
            Self::Smp => "SMP",
            Self::Pvp => "PvP",
            Self::Creative => "Creative",
            Self::Hardcore => "Hardcore",
        }
    }

    pub fn tagline(self) -> &'static str {
        match self {
            Self::Smp => "Balanced survival with normal difficulty",
            Self::Pvp => "Hard survival, no spawn protection, command blocks",
            Self::Creative => "Creative building, flight and no mob damage",
            Self::Hardcore => "One life, hard difficulty, no spawn protection",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Smp => {
                "Survival / normal, PvP on, online mode on, 20 players, spawn protection 16. \
                 A familiar vanilla-style community server."
            }
            Self::Pvp => {
                "Survival / hard, PvP on, spawn protection 0, 32 players and command blocks. \
                 Good for arenas and minigames; pair it with a dedicated world."
            }
            Self::Creative => {
                "Creative / peaceful, flight allowed, PvP and spawn protection off. \
                 Useful for builders and a separate creative plot world."
            }
            Self::Hardcore => {
                "Hardcore survival, hard difficulty, 10 players and no spawn protection. \
                 Death is final for the world; keep a backup."
            }
        }
    }

    /// Writes the preset into `server.properties` and returns the keys it set.
    pub fn apply(self, props: &mut Properties) -> Vec<&'static str> {
        let mut keys = Vec::new();
        let mut set = |props: &mut Properties, key: &'static str, value: &str| {
            props.set(key, value);
            keys.push(key);
        };
        match self {
            Self::Smp => {
                set(props, "gamemode", "survival");
                set(props, "difficulty", "normal");
                set(props, "pvp", "true");
                set(props, "online-mode", "true");
                set(props, "max-players", "20");
                set(props, "view-distance", "10");
                set(props, "simulation-distance", "10");
                set(props, "spawn-protection", "16");
                set(props, "hardcore", "false");
                set(props, "allow-flight", "false");
                set(props, "force-gamemode", "true");
                set(props, "enable-command-block", "false");
            }
            Self::Pvp => {
                set(props, "gamemode", "survival");
                set(props, "difficulty", "hard");
                set(props, "pvp", "true");
                set(props, "online-mode", "true");
                set(props, "max-players", "32");
                set(props, "view-distance", "8");
                set(props, "simulation-distance", "8");
                set(props, "spawn-protection", "0");
                set(props, "hardcore", "false");
                set(props, "allow-flight", "false");
                set(props, "force-gamemode", "true");
                set(props, "enable-command-block", "true");
            }
            Self::Creative => {
                set(props, "gamemode", "creative");
                set(props, "difficulty", "peaceful");
                set(props, "pvp", "false");
                set(props, "online-mode", "true");
                set(props, "max-players", "20");
                set(props, "view-distance", "10");
                set(props, "simulation-distance", "10");
                set(props, "spawn-protection", "0");
                set(props, "hardcore", "false");
                set(props, "allow-flight", "true");
                set(props, "force-gamemode", "true");
                set(props, "enable-command-block", "true");
            }
            Self::Hardcore => {
                set(props, "gamemode", "survival");
                set(props, "difficulty", "hard");
                set(props, "pvp", "true");
                set(props, "online-mode", "true");
                set(props, "max-players", "10");
                set(props, "view-distance", "10");
                set(props, "simulation-distance", "10");
                set(props, "spawn-protection", "0");
                set(props, "hardcore", "true");
                set(props, "allow-flight", "false");
                set(props, "force-gamemode", "true");
                set(props, "enable-command-block", "false");
            }
        }
        keys
    }
}

/// Applies a preset to the on-disk `server.properties`, preserving every key it
/// does not own.
pub fn apply_to_dir(dir: &Path, preset: ServerPreset) -> Result<Vec<&'static str>> {
    let mut props = Properties::load(dir);
    let keys = preset.apply(&mut props);
    props.save(dir)?;
    Ok(keys)
}

/// Recommended heap for a player count. The steps are deliberately generous:
/// plugins, world size and view distance matter more than the number alone, so
/// the dialog always lets the user override this.
pub fn recommended_ram_mb(players: u32) -> u32 {
    match players {
        0..=10 => 2048,
        11..=20 => 4096,
        21..=40 => 6144,
        _ => 8192,
    }
}

pub fn recommended_players(preset: Option<ServerPreset>) -> u32 {
    match preset {
        Some(ServerPreset::Pvp) => 32,
        Some(ServerPreset::Hardcore) => 10,
        _ => 20,
    }
}

/// A folder-safe world name derived from the display name. Spaces are allowed
/// by Minecraft but make command-line and backup work harder, so use a simple
/// lowercase slug and fall back to `world`.
pub fn suggested_world(name: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = false;
    for ch in name.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !slug.is_empty() {
            slug.push('-');
            last_dash = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        "world".to_string()
    } else {
        slug
    }
}

pub fn suggested_motd(name: &str) -> String {
    let name = name.trim();
    if name.is_empty() {
        "A Crafthost Minecraft server".to_string()
    } else {
        format!("{name} · hosted by Crafthost")
    }
}

/// Writes the identity keys a new server needs. It runs after the gameplay
/// preset so the user's explicit player count/port/MOTD/world always win.
pub fn apply_identity(dir: &Path, port: u16, players: u32, motd: &str, world: &str) -> Result<()> {
    let mut props = Properties::load(dir);
    props.set("server-port", &port.to_string());
    props.set("max-players", &players.to_string());
    props.set("motd", motd);
    props.set("level-name", world);
    props.save(dir)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("crafthost-preset-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn presets_change_gameplay_but_preserve_identity() {
        let dir = scratch("identity");
        fs::write(
            dir.join("server.properties"),
            "server-port=25666\nmotd=Keep me\nlevel-name=myworld\nlevel-seed=42\nwhite-list=true\n",
        )
        .unwrap();

        for preset in ServerPreset::ALL {
            apply_to_dir(&dir, preset).unwrap();
            let props = Properties::load(&dir);
            assert_eq!(props.port(), 25666);
            assert_eq!(props.get_or("motd", ""), "Keep me");
            assert_eq!(props.get_or("level-name", ""), "myworld");
            assert_eq!(props.get_or("level-seed", ""), "42");
            assert!(props.get_bool("white-list", false));
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn defaults_derive_identity_and_keep_recommended_ram_steps() {
        assert_eq!(recommended_ram_mb(10), 2048);
        assert_eq!(recommended_ram_mb(20), 4096);
        assert_eq!(recommended_ram_mb(32), 6144);
        assert_eq!(recommended_ram_mb(100), 8192);
        assert_eq!(recommended_players(Some(ServerPreset::Pvp)), 32);
        assert_eq!(recommended_players(Some(ServerPreset::Hardcore)), 10);
        assert_eq!(
            suggested_world("My Minecraft server"),
            "my-minecraft-server"
        );
        assert_eq!(suggested_world("!!"), "world");
        assert!(suggested_motd("SMP night").contains("SMP night"));

        let dir = scratch("defaults");
        fs::write(
            dir.join("server.properties"),
            "level-seed=42\nwhite-list=true\nserver-port=1\n",
        )
        .unwrap();
        apply_identity(&dir, 25599, 32, "Night server", "night-world").unwrap();
        let props = Properties::load(&dir);
        assert_eq!(props.port(), 25599);
        assert_eq!(props.get("max-players"), Some("32"));
        assert_eq!(props.get("motd"), Some("Night server"));
        assert_eq!(props.get("level-name"), Some("night-world"));
        assert_eq!(props.get("level-seed"), Some("42"));
        assert_eq!(props.get("white-list"), Some("true"));
    }

    #[test]
    fn every_preset_sets_a_complete_gameplay_profile() {
        for preset in ServerPreset::ALL {
            let mut props = Properties::default();
            let keys = preset.apply(&mut props);
            for required in [
                "gamemode",
                "difficulty",
                "pvp",
                "online-mode",
                "max-players",
                "spawn-protection",
                "hardcore",
                "allow-flight",
                "enable-command-block",
            ] {
                assert!(
                    keys.contains(&required),
                    "{} should set {required}",
                    preset.label()
                );
            }
            if preset == ServerPreset::Pvp {
                assert_eq!(props.get_or("spawn-protection", ""), "0");
                assert_eq!(props.get_or("difficulty", ""), "hard");
                assert!(props.get_bool("enable-command-block", false));
            }
            if preset == ServerPreset::Creative {
                assert_eq!(props.get_or("gamemode", ""), "creative");
                assert!(props.get_bool("allow-flight", false));
            }
            if preset == ServerPreset::Hardcore {
                assert!(props.get_bool("hardcore", false));
                assert_eq!(props.get_or("difficulty", ""), "hard");
                assert!(!props.get_bool("enable-command-block", true));
            }
            if preset == ServerPreset::Smp {
                assert!(!props.get_bool("enable-command-block", true));
            }
        }
    }
}
