use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{anyhow, Context, Result};
use serde::Deserialize;

use crate::minecraft;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorldEnvironment {
    Normal,
    Nether,
    End,
}

impl WorldEnvironment {
    pub const ALL: [Self; 3] = [Self::Normal, Self::Nether, Self::End];

    pub fn label(self) -> &'static str {
        match self {
            Self::Normal => "Overworld",
            Self::Nether => "Nether",
            Self::End => "The End",
        }
    }

    pub fn command_arg(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Nether => "nether",
            Self::End => "end",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorldSpec {
    pub name: String,
    pub environment: WorldEnvironment,
}

impl WorldSpec {
    pub fn new(name: &str, environment: WorldEnvironment) -> Option<Self> {
        normalize_name(name).map(|name| Self { name, environment })
    }
}

/// Multiverse accepts letters, numbers, `_` and `-`. Keep names predictable and
/// safe to paste into a console command.
pub fn normalize_name(input: &str) -> Option<String> {
    let name: String = input
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let name = name.trim_matches('_').to_string();
    (!name.is_empty() && name.len() <= 32).then_some(name)
}

pub fn commands(worlds: &[WorldSpec]) -> Vec<String> {
    worlds
        .iter()
        .filter(|world| !world.name.trim().is_empty())
        .map(|world| {
            format!(
                "mv create {} {}",
                world.name,
                world.environment.command_arg()
            )
        })
        .collect()
}

fn valid_plugin_jar(path: &Path) -> bool {
    fs::File::open(path)
        .ok()
        .and_then(|file| zip::ZipArchive::new(file).ok())
        .map(|archive| archive.len() > 0)
        .unwrap_or(false)
}

pub fn find_multiverse(dir: &Path) -> Option<PathBuf> {
    fs::read_dir(dir.join("plugins"))
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .find(|path| {
            path.is_file()
                && path
                    .file_name()
                    .map(|name| {
                        let name = name.to_string_lossy().to_ascii_lowercase();
                        // Multiverse addons (NetherPortals, Portals, ...) are
                        // also `*multiverse*.jar`; only Core creates worlds.
                        name.contains("multiverse-core") && name.ends_with(".jar")
                    })
                    .unwrap_or(false)
                && valid_plugin_jar(path)
        })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CreationOutcome {
    Created,
    AlreadyExists,
    Failed,
    /// The console rejected the exact `/mv` command we sent (usually because
    /// Multiverse-Core did not load).
    CommandMissing,
}

/// Reads Multiverse-Core's console reply for one world. The success string is
/// `World '<name>' created!`; failures are tied to the same world name so an
/// unrelated plugin error cannot fail the wrong queued world.
pub fn creation_outcome(line: &str, world: &str) -> Option<CreationOutcome> {
    let line = line.to_ascii_lowercase();
    let world = world.to_ascii_lowercase();
    let quoted = format!("world '{world}'");
    if line.contains(&format!("{quoted} created!")) {
        Some(CreationOutcome::Created)
    } else if line.contains(&format!("{quoted} already exists")) {
        Some(CreationOutcome::AlreadyExists)
    } else if line.contains(&format!("bukkit failed to create {quoted}"))
        || line.contains(&format!("{quoted} contains invalid characters"))
    {
        Some(CreationOutcome::Failed)
    } else {
        None
    }
}

pub fn existing_worlds(dir: &Path) -> Vec<String> {
    let mut worlds: Vec<String> = fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .filter(|entry| entry.path().join("level.dat").is_file())
                .map(|entry| entry.file_name().to_string_lossy().to_string())
                .collect()
        })
        .unwrap_or_default();
    worlds.sort();
    worlds
}

#[derive(Deserialize)]
struct ModrinthVersion {
    files: Vec<ModrinthFile>,
}

#[derive(Deserialize)]
struct ModrinthFile {
    url: String,
    filename: String,
    #[serde(default)]
    primary: bool,
}

fn modrinth_versions_url(version: &str) -> String {
    format!(
        "https://api.modrinth.com/v2/project/multiverse-core/version?game_versions=%5B%22{version}%22%5D&loaders=%5B%22paper%22,%22bukkit%22,%22spigot%22%5D"
    )
}

fn downloadable(files: &[ModrinthFile]) -> Option<&ModrinthFile> {
    let usable = |file: &&ModrinthFile| {
        let name = file.filename.to_ascii_lowercase();
        name.ends_with(".jar") && !name.ends_with("-sources.jar") && !name.ends_with("-javadoc.jar")
    };
    files
        .iter()
        .filter(usable)
        .find(|file| file.primary)
        .or_else(|| files.iter().filter(usable).next())
}

/// Ensures Multiverse-Core is present. Returns immediately when a plugin jar
/// with "multiverse" in its name is already installed.
pub fn install_multiverse(
    dir: &Path,
    version: &str,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<PathBuf> {
    if cancel.load(Ordering::SeqCst) {
        return Err(anyhow!("Multiverse-Core install was cancelled"));
    }
    if let Some(existing) = find_multiverse(dir) {
        progress(1.0, "Multiverse-Core is already installed");
        return Ok(existing);
    }
    let plugins = dir.join("plugins");
    fs::create_dir_all(&plugins)?;
    progress(0.05, "Looking up Multiverse-Core");
    let url = modrinth_versions_url(version);
    let mut response = ureq::get(&url)
        .header("User-Agent", crate::version::USER_AGENT)
        .call()
        .with_context(|| {
            format!("could not find a Multiverse-Core build for Minecraft {version}")
        })?;
    let versions: Vec<ModrinthVersion> = response
        .body_mut()
        .read_json()
        .context("unexpected Multiverse-Core version format")?;
    if cancel.load(Ordering::SeqCst) {
        return Err(anyhow!("Multiverse-Core install was cancelled"));
    }
    let file = versions
        .iter()
        .find_map(|version| downloadable(&version.files))
        .ok_or_else(|| {
            anyhow!("Multiverse-Core has no downloadable file for Minecraft {version}")
        })?;
    let filename = Path::new(&file.filename)
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .filter(|name| name.ends_with(".jar"))
        .unwrap_or_else(|| "Multiverse-Core.jar".to_string());
    let target = plugins.join(filename);
    let tmp = plugins.join(".crafthost-multiverse.download");
    let _ = fs::remove_file(&tmp);
    progress(0.12, "Downloading Multiverse-Core");
    if let Err(error) = minecraft::download_to_limited_cancellable(
        &file.url,
        &tmp,
        None,
        cancel,
        &mut |fraction, note| progress(0.12 + fraction * 0.84, note),
    ) {
        let _ = fs::remove_file(&tmp);
        return Err(error);
    }
    let valid_zip = fs::File::open(&tmp)
        .ok()
        .and_then(|file| zip::ZipArchive::new(file).ok())
        .is_some();
    if !valid_zip {
        let _ = fs::remove_file(&tmp);
        return Err(anyhow!(
            "the Multiverse-Core download is not a valid plugin jar"
        ));
    }
    if cancel.load(Ordering::SeqCst) {
        let _ = fs::remove_file(&tmp);
        return Err(anyhow!("Multiverse-Core install was cancelled"));
    }
    if target.exists() {
        if valid_plugin_jar(&target) {
            let _ = fs::remove_file(&tmp);
            progress(1.0, "Multiverse-Core is already installed");
            return Ok(target);
        }
        // A zero-byte/corrupt file with the right name must not prevent the
        // working download from being installed.
        let _ = fs::remove_file(&target);
    }
    fs::rename(&tmp, &target).context("could not install Multiverse-Core")?;
    progress(1.0, "Multiverse-Core installed");
    Ok(target)
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    fn write_jar(path: &Path) {
        let file = fs::File::create(path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        writer
            .start_file("plugin.yml", zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(b"name: Multiverse-Core").unwrap();
        writer.finish().unwrap();
    }

    #[test]
    fn names_are_safe_for_console_commands() {
        assert_eq!(normalize_name(" PvP Arena "), Some("pvp_arena".to_string()));
        assert_eq!(normalize_name("sky-block"), Some("sky-block".to_string()));
        assert_eq!(normalize_name("!!!"), None);
        assert_eq!(normalize_name(&"a".repeat(33)), None);
    }

    #[test]
    fn commands_create_each_requested_world() {
        let worlds = vec![
            WorldSpec::new("pvp", WorldEnvironment::Normal).unwrap(),
            WorldSpec::new("creative", WorldEnvironment::Nether).unwrap(),
        ];
        assert_eq!(
            commands(&worlds),
            vec!["mv create pvp normal", "mv create creative nether"]
        );
    }

    #[test]
    fn plugin_picker_skips_source_archives_and_prefers_the_primary_jar() {
        let files = vec![
            ModrinthFile {
                url: "sources".to_string(),
                filename: "multiverse-core-sources.jar".to_string(),
                primary: true,
            },
            ModrinthFile {
                url: "primary".to_string(),
                filename: "multiverse-core-5.8.2.jar".to_string(),
                primary: true,
            },
            ModrinthFile {
                url: "extra".to_string(),
                filename: "multiverse-extra.jar".to_string(),
                primary: false,
            },
        ];
        assert_eq!(downloadable(&files).unwrap().url, "primary");
        assert!(downloadable(&files[..1]).is_none());
    }

    #[test]
    fn creation_results_are_read_from_multiverse_console_lines() {
        assert_eq!(
            creation_outcome(
                "[12:00:00] [Server thread/INFO]: [Multiverse-Core] World 'pvp' created!",
                "pvp"
            ),
            Some(CreationOutcome::Created)
        );
        assert_eq!(
            creation_outcome("World 'PvP' created!", "pvp"),
            Some(CreationOutcome::Created),
            "world-name matching should not depend on case"
        );
        assert_eq!(
            creation_outcome("World 'pvp' already exists!", "pvp"),
            Some(CreationOutcome::AlreadyExists)
        );
        assert_eq!(
            creation_outcome("Bukkit failed to create world 'pvp': boom", "pvp"),
            Some(CreationOutcome::Failed)
        );
        assert_eq!(
            creation_outcome("World 'creative' created!", "pvp"),
            None,
            "another world's result must not settle this command"
        );
        assert_eq!(
            creation_outcome("Failed to create a world for an unrelated reason", "pvp"),
            None
        );
        assert_eq!(
            creation_outcome("Unknown or incomplete command, see below for error", "pvp"),
            None,
            "generic command errors need the command context handled by the app"
        );
    }

    #[test]
    #[ignore = "downloads Multiverse-Core from Modrinth"]
    fn live_multiverse_download_is_a_plugin_jar() {
        let dir =
            std::env::temp_dir().join(format!("crafthost-multiverse-live-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = install_multiverse(&dir, "26.3", &AtomicBool::new(false), &mut |_, _| {})
            .expect("download");
        assert!(path.is_file());
        assert!(path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .to_ascii_lowercase()
            .contains("multiverse"));
        let archive = zip::ZipArchive::new(fs::File::open(&path).unwrap()).unwrap();
        assert!(!archive.file_names().next().is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn multiverse_addons_do_not_suppress_the_core_download() {
        let dir =
            std::env::temp_dir().join(format!("crafthost-multiverse-core-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("plugins")).unwrap();
        fs::write(dir.join("plugins/Multiverse-NetherPortals.jar"), b"addon").unwrap();
        assert!(find_multiverse(&dir).is_none());
        fs::write(dir.join("plugins/Multiverse-Core-5.8.2.jar"), b"corrupt").unwrap();
        assert!(find_multiverse(&dir).is_none());
        write_jar(&dir.join("plugins/Multiverse-Core-5.8.2.jar"));
        assert!(find_multiverse(&dir).is_some());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn existing_worlds_only_lists_generated_folders() {
        let dir = std::env::temp_dir().join(format!("crafthost-multiworld-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("world")).unwrap();
        fs::create_dir_all(dir.join("pvp")).unwrap();
        fs::create_dir_all(dir.join("notes")).unwrap();
        fs::write(dir.join("world/level.dat"), b"world").unwrap();
        fs::write(dir.join("pvp/level.dat"), b"pvp").unwrap();
        assert_eq!(existing_worlds(&dir), vec!["pvp", "world"]);
        let _ = fs::remove_dir_all(&dir);
    }
}
