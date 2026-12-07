use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context, Result};

use crate::backup;
use crate::minecraft::{self, Properties, VersionEntry};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Software {
    Vanilla,
    Paper,
}

impl Software {
    pub const ALL: [Self; 2] = [Self::Vanilla, Self::Paper];

    pub fn label(self) -> &'static str {
        match self {
            Self::Vanilla => "Vanilla",
            Self::Paper => "Paper",
        }
    }

    pub fn from_label(label: &str) -> Self {
        if label.eq_ignore_ascii_case("paper") {
            Self::Paper
        } else {
            Self::Vanilla
        }
    }

    pub fn is_supported_software(label: &str) -> bool {
        label.eq_ignore_ascii_case("vanilla") || label.eq_ignore_ascii_case("paper")
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Vanilla => "Official Mojang server. No plugin support; worlds and player data stay intact.",
            Self::Paper => {
                "Paper server with plugin support. Existing plugins in plugins/ are kept for the new version."
            }
        }
    }
}

/// What a migration will carry across. Everything is read from the server
/// folder; player data lives inside each world's playerdata folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Assets {
    pub worlds: Vec<String>,
    pub players: usize,
    pub plugins: usize,
    pub mods: usize,
    pub resource_packs: usize,
    pub config_files: usize,
}

pub struct Report {
    pub source_version: String,
    pub target_version: String,
    pub software: Software,
    pub backup: PathBuf,
    pub previous_jar: Option<PathBuf>,
    pub assets: Assets,
}

fn count_entries(path: &Path) -> usize {
    fs::read_dir(path)
        .map(|entries| entries.flatten().count())
        .unwrap_or(0)
}

fn count_files(path: &Path, suffix: &str) -> usize {
    fs::read_dir(path)
        .map(|entries| {
            entries
                .flatten()
                .filter(|entry| {
                    entry.path().is_file()
                        && entry
                            .file_name()
                            .to_string_lossy()
                            .to_ascii_lowercase()
                            .ends_with(suffix)
                })
                .count()
        })
        .unwrap_or(0)
}

/// Scans a server folder for the things a version/software migration must keep.
pub fn inspect(dir: &Path) -> Assets {
    let level = Properties::load(dir).level_name();
    let mut worlds = Vec::new();
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            if path.join("level.dat").is_file()
                || name == level
                || name == format!("{level}_nether")
                || name == format!("{level}_the_end")
            {
                worlds.push(name);
            }
        }
    }
    worlds.sort();

    let players = worlds
        .iter()
        .map(|world| count_files(&dir.join(world).join("playerdata"), ".dat"))
        .sum();

    let config_names = [
        "server.properties",
        "eula.txt",
        "ops.json",
        "whitelist.json",
        "banned-players.json",
        "banned-ips.json",
        "bukkit.yml",
        "spigot.yml",
        "commands.yml",
        "permissions.yml",
        "config",
        "paper-global.yml",
        "paper-world-defaults.yml",
    ];
    let config_files = config_names
        .iter()
        .filter(|name| dir.join(name).exists())
        .count();

    Assets {
        worlds,
        players,
        plugins: count_files(&dir.join("plugins"), ".jar"),
        mods: count_files(&dir.join("mods"), ".jar"),
        resource_packs: count_entries(&dir.join("resourcepacks")),
        config_files,
    }
}

fn safe_component(value: &str) -> String {
    let cleaned: String = value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '.' || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.trim_matches('_').is_empty() {
        "unknown".to_string()
    } else {
        cleaned
    }
}

fn unique_path(path: PathBuf) -> PathBuf {
    if !path.exists() {
        return path;
    }
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let stem = path
        .file_stem()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "previous".to_string());
    let ext = path
        .extension()
        .map(|ext| format!(".{}", ext.to_string_lossy()))
        .unwrap_or_default();
    for serial in 2..1000 {
        let candidate = parent.join(format!("{stem}-{serial}{ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    parent.join(format!("{stem}-{}", std::process::id()))
}

/// Replaces the live server jar with the staged download, keeping the old jar
/// beside it. Restores the old jar if the final rename fails.
pub fn install_staged_jar(
    dir: &Path,
    jar_name: &str,
    source_version: &str,
) -> Result<Option<PathBuf>> {
    let target = dir.join(jar_name);
    let staging = dir.join(".crafthost-migration-download.jar");
    if !staging.is_file() {
        return Err(anyhow!("the migration download is missing"));
    }
    let previous = if target.is_file() {
        let name = format!(
            "{}.previous-{}",
            target
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_else(|| "server.jar".to_string()),
            safe_component(source_version)
        );
        let previous = unique_path(dir.join(name));
        fs::rename(&target, &previous).context("could not set the old server jar aside")?;
        Some(previous)
    } else {
        None
    };

    if let Err(err) = fs::rename(&staging, &target) {
        if let Some(previous) = &previous {
            let _ = fs::rename(previous, &target);
        }
        let _ = fs::remove_file(&staging);
        return Err(err).context("could not install the new server jar");
    }
    Ok(previous)
}

/// Backs up the complete data folder, downloads the target software, and swaps
/// the server jar in place. Worlds, player data, plugins, mods, resource packs
/// and configuration are deliberately left in place and are reported back.
pub fn migrate(
    dir: &Path,
    jar_name: &str,
    source_version: &str,
    entry: &VersionEntry,
    software: Software,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<Report> {
    let before = inspect(dir);
    progress(
        0.02,
        "Backing up worlds, plugins and player data (large servers can take a while)",
    );
    let backup = backup::create_migration(dir).context("migration backup failed")?;
    progress(0.10, "Safety backup ready");

    let staging = dir.join(".crafthost-migration-download.jar");
    let _ = fs::remove_file(&staging);
    let download_result = {
        let mut download_progress = |fraction: f32, note: &str| {
            progress(0.10 + fraction * 0.78, note);
        };
        match software {
            Software::Vanilla => {
                minecraft::download_server_to(entry, &staging, &mut download_progress)
            }
            Software::Paper => {
                minecraft::download_paper_server(&staging, &entry.id, &mut download_progress)
            }
        }
    };
    if let Err(err) = download_result {
        let _ = fs::remove_file(&staging);
        let _ = fs::remove_file(dir.join(".crafthost-migration-download.jar.download"));
        let _ = fs::remove_file(dir.join(".crafthost-paper.download"));
        return Err(err).context("could not download the target server software");
    }

    progress(0.91, "Installing the new server jar");
    let previous_jar = install_staged_jar(dir, jar_name, source_version)?;
    let after = inspect(dir);
    if after.worlds != before.worlds
        || after.players != before.players
        || after.plugins != before.plugins
        || after.mods != before.mods
        || after.resource_packs != before.resource_packs
    {
        // The jar is the only thing this migration changes, so a changed asset
        // count means something external broke. Put the old jar back rather
        // than leaving a server that claims a successful migration.
        let target = dir.join(jar_name);
        let rollback = (|| -> Result<()> {
            fs::remove_file(&target).context("could not remove the new server jar")?;
            if let Some(previous) = &previous_jar {
                fs::rename(previous, &target)
                    .context("could not put the previous server jar back")?;
            }
            Ok(())
        })();
        let rollback_note = match rollback {
            Ok(()) => "the previous server jar was restored".to_string(),
            Err(err) => format!(
                "rollback also failed ({err:#}); the previous jar is at {}",
                previous_jar
                    .as_ref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|| "(none)".to_string())
            ),
        };
        return Err(anyhow!(
            "the server jar was replaced, but the asset check changed unexpectedly \
             (worlds {:?} -> {:?}, players {} -> {}, plugins {} -> {}, mods {} -> {}, \
             resource packs {} -> {}); {rollback_note}",
            before.worlds,
            after.worlds,
            before.players,
            after.players,
            before.plugins,
            after.plugins,
            before.mods,
            after.mods,
            before.resource_packs,
            after.resource_packs
        ));
    }
    progress(1.0, "Migration complete");
    Ok(Report {
        source_version: source_version.to_string(),
        target_version: entry.id.clone(),
        software,
        backup,
        previous_jar,
        assets: after,
    })
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Read, Write};
    use std::net::TcpListener;

    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("crafthost-migration-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn asset_fixture(dir: &Path) {
        fs::create_dir_all(dir.join("world/playerdata")).unwrap();
        fs::write(dir.join("world/level.dat"), b"level").unwrap();
        fs::write(dir.join("world/playerdata/one.dat"), b"player").unwrap();
        fs::write(dir.join("world/playerdata/two.dat"), b"player").unwrap();
        fs::create_dir_all(dir.join("world_nether")).unwrap();
        fs::write(dir.join("world_nether/level.dat"), b"nether").unwrap();
        fs::create_dir_all(dir.join("plugins")).unwrap();
        fs::write(dir.join("plugins/TestPlugin.jar"), b"plugin").unwrap();
        fs::create_dir_all(dir.join("mods")).unwrap();
        fs::write(dir.join("mods/ExampleMod.jar"), b"mod").unwrap();
        fs::create_dir_all(dir.join("resourcepacks")).unwrap();
        fs::write(dir.join("resourcepacks/pack.zip"), b"pack").unwrap();
        fs::write(dir.join("server.properties"), "level-name=world\n").unwrap();
        fs::write(dir.join("server.jar"), b"old jar").unwrap();
    }

    #[test]
    fn inspect_counts_worlds_players_plugins_and_packs() {
        let dir = scratch("inspect");
        asset_fixture(&dir);
        let assets = inspect(&dir);
        assert_eq!(assets.worlds, vec!["world", "world_nether"]);
        assert_eq!(assets.players, 2);
        assert_eq!(assets.plugins, 1);
        assert_eq!(assets.mods, 1);
        assert_eq!(assets.resource_packs, 1);
        assert!(assets.config_files >= 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn staged_jar_keeps_the_previous_software() {
        let dir = scratch("swap");
        fs::write(dir.join("server.jar"), b"old").unwrap();
        fs::write(dir.join(".crafthost-migration-download.jar"), b"new").unwrap();
        let previous = install_staged_jar(&dir, "server.jar", "26.3")
            .unwrap()
            .unwrap();
        assert_eq!(fs::read(previous).unwrap(), b"old");
        assert_eq!(fs::read(dir.join("server.jar")).unwrap(), b"new");
        let _ = fs::remove_dir_all(&dir);
    }

    fn server_zip() -> Vec<u8> {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut cursor);
            writer
                .start_file(
                    "META-INF/MANIFEST.MF",
                    zip::write::SimpleFileOptions::default()
                        .compression_method(zip::CompressionMethod::Stored),
                )
                .unwrap();
            writer.write_all(&vec![b'x'; 4096]).unwrap();
            writer.finish().unwrap();
        }
        cursor.into_inner()
    }

    /// Serves one version metadata document and one jar over loopback, so the
    /// complete migration path is exercised without Mojang or a 50 MB download.
    fn tiny_download_server() -> (String, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let jar_url = format!("http://{address}/server.jar");
        let metadata = format!("{{\"downloads\":{{\"server\":{{\"url\":\"{jar_url}\"}}}}}}");
        let jar = server_zip();
        let handle = std::thread::spawn(move || {
            for stream in listener.incoming().take(2) {
                let mut stream = stream.unwrap();
                let mut request = [0u8; 4096];
                let read = stream.read(&mut request).unwrap_or(0);
                let request = String::from_utf8_lossy(&request[..read]);
                let (content_type, body) = if request.starts_with("GET /meta ") {
                    ("application/json", metadata.as_bytes())
                } else {
                    ("application/java-archive", jar.as_slice())
                };
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .unwrap();
                stream.write_all(body).unwrap();
            }
        });
        (format!("http://{address}/meta"), handle)
    }

    #[test]
    fn migration_replaces_the_jar_and_keeps_every_asset() {
        let dir = scratch("migrate");
        asset_fixture(&dir);
        let (url, server) = tiny_download_server();
        let entry = VersionEntry {
            id: "1.21.5".to_string(),
            kind: "release".to_string(),
            url,
        };
        let mut notes = Vec::new();
        let report = migrate(
            &dir,
            "server.jar",
            "26.3",
            &entry,
            Software::Vanilla,
            &mut |_, note| notes.push(note.to_string()),
        )
        .unwrap();
        server.join().unwrap();

        assert_eq!(report.target_version, "1.21.5");
        assert_eq!(report.assets, inspect(&dir));
        let installed = fs::read(dir.join("server.jar")).unwrap();
        assert!(installed.len() > 4096);
        assert!(zip::ZipArchive::new(Cursor::new(installed)).is_ok());
        let previous = report.previous_jar.expect("old jar is kept");
        assert!(previous.to_string_lossy().contains(".previous-26.3"));
        assert_eq!(fs::read(previous).unwrap(), b"old jar");
        assert!(report.backup.is_file());
        assert!(report.backup.to_string_lossy().contains("pre-migration"));
        assert!(notes
            .iter()
            .any(|note| note.contains("Safety backup ready")));
        assert!(!dir.join(".crafthost-migration-download.jar").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "downloads the real Paper jar for 1.21.5 from PaperMC"]
    fn live_migration_to_paper_keeps_assets() {
        let versions = minecraft::fetch_versions().expect("Mojang version list");
        let entry = versions
            .into_iter()
            .find(|entry| entry.id == "1.21.5")
            .expect("1.21.5 in Mojang's list");
        let dir = scratch("live-paper");
        asset_fixture(&dir);
        let mut steps = Vec::new();
        let report = migrate(
            &dir,
            "server.jar",
            "26.3",
            &entry,
            Software::Paper,
            &mut |_, note| steps.push(note.to_string()),
        )
        .expect("Paper migration");
        assert_eq!(report.software, Software::Paper);
        assert_eq!(report.assets, inspect(&dir));
        assert!(fs::metadata(dir.join("server.jar")).unwrap().len() > 1_000_000);
        assert!(report.previous_jar.unwrap().is_file());
        assert!(steps
            .iter()
            .any(|step| step.contains("Safety backup ready")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn migration_backup_contains_plugins_worlds_and_packs() {
        let dir = scratch("backup");
        asset_fixture(&dir);
        let backup = backup::create_migration(&dir).unwrap();
        let file = fs::File::open(&backup).unwrap();
        let archive = zip::ZipArchive::new(file).unwrap();
        let names: Vec<String> = archive.file_names().map(str::to_string).collect();
        for expected in [
            "world/level.dat",
            "world/playerdata/one.dat",
            "plugins/TestPlugin.jar",
            "mods/ExampleMod.jar",
            "resourcepacks/pack.zip",
            "server.jar",
        ] {
            assert!(
                names.iter().any(|name| name == expected),
                "missing {expected}"
            );
        }
        assert!(!names.iter().any(|name| name.starts_with("backups/")));
        let _ = fs::remove_dir_all(&dir);
    }
}
