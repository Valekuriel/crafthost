use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::backup;
use crate::content_install::{self, InstallContentKind, InstallRecord};
use crate::content_source::{self, ContentKind, ProjectVersion, VersionChoice, VersionFile};
use crate::loader::{self, ServerFlavor};
use crate::minecraft::{self, Properties, VersionEntry};
use crate::model::ServerConfig;
use crate::world_import;

/// Progress fraction where the switch stops accepting Cancel. All backup,
/// lookup, download and installer work happens below this fraction; above it
/// only short local file moves remain.
pub const COMMIT_FRACTION: f32 = 0.86;

/// The six server targets the switch flow can install. Paper forks and proxies
/// are intentionally outside this list; an imported server with one of those
/// labels still needs the explicit loader acknowledgement.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Software {
    Vanilla,
    Paper,
    Fabric,
    Quilt,
    Forge,
    NeoForge,
}

impl Software {
    pub const ALL: [Self; 6] = [
        Self::Vanilla,
        Self::Paper,
        Self::Fabric,
        Self::Quilt,
        Self::Forge,
        Self::NeoForge,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Vanilla => "Vanilla",
            Self::Paper => "Paper",
            Self::Fabric => "Fabric",
            Self::Quilt => "Quilt",
            Self::Forge => "Forge",
            Self::NeoForge => "NeoForge",
        }
    }

    pub fn from_label(label: &str) -> Self {
        match label.trim().to_ascii_lowercase().as_str() {
            "paper" => Self::Paper,
            "fabric" => Self::Fabric,
            "quilt" => Self::Quilt,
            "forge" => Self::Forge,
            "neoforge" => Self::NeoForge,
            _ => Self::Vanilla,
        }
    }

    pub fn is_supported_software(label: &str) -> bool {
        Self::ALL
            .iter()
            .any(|software| software.label().eq_ignore_ascii_case(label.trim()))
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Vanilla => {
                "Official Mojang server. Plugin files stay in plugins/, but Vanilla does not load them."
            }
            Self::Paper => "Paper server with plugin support.",
            Self::Fabric => "Fabric loader with mod support.",
            Self::Quilt => "Quilt loader with mod support.",
            Self::Forge => "Forge loader with mod support.",
            Self::NeoForge => "NeoForge loader with mod support.",
        }
    }

    pub fn flavor(self) -> ServerFlavor {
        match self {
            Self::Vanilla => ServerFlavor::Vanilla,
            Self::Paper => ServerFlavor::Paper,
            Self::Fabric => ServerFlavor::Fabric,
            Self::Quilt => ServerFlavor::Quilt,
            Self::Forge => ServerFlavor::Forge,
            Self::NeoForge => ServerFlavor::NeoForge,
        }
    }

    /// The folder family this target loads. Vanilla is grouped with Paper
    /// because the owner asked for plugin files to stay in plugins/; the report
    /// says plainly that Vanilla does not load them.
    pub fn family(self) -> ContentFamily {
        match self {
            Self::Vanilla | Self::Paper => ContentFamily::Plugins,
            Self::Fabric | Self::Quilt | Self::Forge | Self::NeoForge => ContentFamily::Mods,
        }
    }

    /// The Modrinth loader tag used for an exact target build. Vanilla has no
    /// plugin loader, so no plugin build can honestly match it.
    pub fn target_loader(self) -> &'static str {
        match self {
            Self::Vanilla => "vanilla",
            Self::Paper => "paper",
            Self::Fabric => "fabric",
            Self::Quilt => "quilt",
            Self::Forge => "forge",
            Self::NeoForge => "neoforge",
        }
    }

    pub fn needs_java_installer(self) -> bool {
        matches!(self, Self::Quilt | Self::Forge | Self::NeoForge)
    }
}

/// The two content families a server can load. A plugin is never installed into
/// mods/, and a mod is never installed into plugins/.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContentFamily {
    Plugins,
    Mods,
}

impl ContentFamily {
    pub fn folder(self) -> &'static str {
        match self {
            Self::Plugins => "plugins",
            Self::Mods => "mods",
        }
    }

    pub fn disabled_folder(self) -> &'static str {
        match self {
            Self::Plugins => "plugins-disabled",
            Self::Mods => "mods-disabled",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Plugins => "plugin",
            Self::Mods => "mod",
        }
    }

    pub fn install_kind(self) -> InstallContentKind {
        match self {
            Self::Plugins => InstallContentKind::Plugins,
            Self::Mods => InstallContentKind::Mods,
        }
    }

    pub fn content_kind(self) -> ContentKind {
        match self {
            Self::Plugins => ContentKind::Plugins,
            Self::Mods => ContentKind::Mods,
        }
    }
}

/// What a switch will carry across. Everything is read from the server folder;
/// player data lives inside each world's playerdata folder.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Assets {
    pub worlds: Vec<String>,
    pub players: usize,
    pub plugins: usize,
    pub mods: usize,
    pub resource_packs: usize,
    pub config_files: usize,
}

/// One active plugin or mod file found in the server folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContentFile {
    pub family: ContentFamily,
    pub file_name: String,
    pub path: PathBuf,
}

/// What happened to one content file. The report keeps one row per file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ContentAction {
    Moved,
    Kept,
    Disabled,
    Skipped,
}

impl ContentAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::Moved => "changed",
            Self::Kept => "kept",
            Self::Disabled => "disabled",
            Self::Skipped => "skipped",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentOutcome {
    pub file: String,
    pub project: String,
    pub action: ContentAction,
    pub reason: String,
    /// The new active file name when a matching build was installed.
    pub new_file: Option<String>,
}

/// A complete, serializable switch report. It is saved next to the app data so
/// the owner can read it later, not only in the moment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub source_version: String,
    pub target_version: String,
    pub software: Software,
    /// Software the server used before the switch. Old reports without this
    /// field fall back to showing only the target software.
    #[serde(default)]
    pub source_software: Option<Software>,
    pub backup: PathBuf,
    pub previous_jar: Option<PathBuf>,
    pub assets: Assets,
    pub target_jar: String,
    pub target_launch_args: String,
    pub loader_build: Option<String>,
    pub world_version: Option<String>,
    pub downgrade_warning: Option<String>,
    pub content: Vec<ContentOutcome>,
    pub notes: Vec<String>,
    pub completed_at_unix: u64,
    /// Install records created or replaced by this switch. Desktop and CLI
    /// write them directly; the web panel receives them from the node and
    /// stores them in its own data folder.
    #[serde(default)]
    pub updated_records: Vec<InstallRecord>,
}

/// The network and installer boundaries used by a switch. Keeping them in one
/// struct makes the orchestration testable without a real server or UI.
pub struct SwitchContext<'a> {
    pub java: Option<String>,
    pub installer_runner: &'a loader::InstallerRunner,
    pub modrinth_base: &'a str,
    pub app_data: &'a Path,
    pub server_id: &'a str,
    /// Optional install records supplied by a caller that does not share the
    /// app data folder, for example a web panel server on a remote node.
    pub records: Option<&'a [InstallRecord]>,
}

#[derive(Clone, Debug)]
struct Target {
    software: Software,
}

/// The result of asking Modrinth for the same project on the target loader and
/// version. `Unavailable` is a real answer: the report says the check could not
/// be done instead of guessing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContentLookup {
    NotNeeded,
    Match {
        version: Box<ProjectVersion>,
        file: Box<VersionFile>,
        game_version: String,
    },
    NoMatch,
    Unavailable(String),
    UnknownProject,
}

/// The pure decision for one file. The UI and the worker both use this rule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContentDecision {
    Keep {
        reason: String,
    },
    Move {
        candidate: Box<VersionChoice>,
        reason: String,
    },
    Disable {
        reason: String,
    },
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

/// Scans a server folder for the things a version/software switch must keep.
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

/// Lists active plugin and mod jars. `.disabled` files are already inactive and
/// are left alone; the switch never deletes them.
pub fn scan_content(dir: &Path) -> Vec<ContentFile> {
    let mut files = Vec::new();
    for family in [ContentFamily::Plugins, ContentFamily::Mods] {
        let folder = dir.join(family.folder());
        let Ok(entries) = fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            let lower = name.to_ascii_lowercase();
            if !lower.ends_with(".jar") || lower.ends_with(".jar.disabled") {
                continue;
            }
            files.push(ContentFile {
                family,
                file_name: name,
                path,
            });
        }
    }
    files.sort_by(|a, b| {
        a.family
            .folder()
            .cmp(b.family.folder())
            .then_with(|| a.file_name.cmp(&b.file_name))
    });
    files
}

fn find_record<'a>(records: &'a [InstallRecord], file_name: &str) -> Option<&'a InstallRecord> {
    records
        .iter()
        .find(|record| record.file_name.eq_ignore_ascii_case(file_name))
}

/// True when the target loader runs files built for the source loader without
/// a separate build. Quilt loads Fabric mods; no other cross-loader pair is
/// assumed here, because Forge, NeoForge and Fabric mods are not compatible.
pub fn loader_accepts(source: Option<&Software>, target: &Software) -> bool {
    matches!((source, target), (Some(Software::Fabric), Software::Quilt))
}

fn same_loader(source: Option<&Software>, target: &Software) -> bool {
    source.is_some_and(|source| source.flavor() == target.flavor())
}

/// Moves the file to the matching disabled folder. The file is kept there and
/// never deleted, so the switch can be undone and the owner can inspect it.
fn disabled_note(family: ContentFamily) -> String {
    format!(
        "The old file was moved to {}/ and not deleted.",
        family.disabled_folder()
    )
}

/// The pure content rule. It is deliberately independent of the filesystem and
/// the network so the plugin/mod, same-family, loader-change, matching-build
/// and no-build cases can be tested without a server.
pub fn decide_content(
    file: &ContentFile,
    source: Option<&Software>,
    source_version: &str,
    target: &Software,
    target_version: &str,
    lookup: ContentLookup,
) -> ContentDecision {
    let same_family = file.family == target.family();
    let same_version = source_version.trim() == target_version.trim();
    let loader_kept = same_loader(source, target);
    let loader_compatible = loader_accepts(source, target);
    match lookup {
        ContentLookup::NotNeeded => ContentDecision::Keep {
            reason: format!(
                "Same {} family, loader and Minecraft version; the file still applies.",
                file.family.label()
            ),
        },
        ContentLookup::Match {
            version,
            file: candidate_file,
            game_version,
        } => ContentDecision::Move {
            candidate: Box::new(VersionChoice {
                version: *version,
                game_version,
                exact: true,
                relation: content_source::VersionRelation::Exact,
                file: *candidate_file,
            }),
            reason: format!(
                "A matching {} build for {} {} was found on Modrinth.",
                target.family().label(),
                target.label(),
                target_version
            ),
        },
        ContentLookup::NoMatch => {
            if same_family && same_version && loader_compatible {
                ContentDecision::Keep {
                    reason: format!(
                        "No separate {} build was found on Modrinth, but {} loads {} files; the existing file stays active.",
                        target.label(),
                        target.label(),
                        source.copied().map(Software::label).unwrap_or("the old loader")
                    ),
                }
            } else if same_family {
                ContentDecision::Disable {
                    reason: format!(
                        "No {} build for {} {} was found on Modrinth. {}",
                        target.family().label(),
                        target.label(),
                        target_version,
                        disabled_note(file.family)
                    ),
                }
            } else {
                ContentDecision::Disable {
                    reason: format!(
                        "No {} build for {} {} was found on Modrinth. A {} cannot load on {}. {}",
                        target.family().label(),
                        target.label(),
                        target_version,
                        file.family.label(),
                        target.label(),
                        disabled_note(file.family)
                    ),
                }
            }
        }
        ContentLookup::Unavailable(error) => ContentDecision::Disable {
            reason: format!(
                "Could not check Modrinth for a {} build: {error}. {} It was disabled to be safe.",
                target.family().label(),
                disabled_note(file.family)
            ),
        },
        ContentLookup::UnknownProject => {
            if same_family && same_version && loader_kept {
                ContentDecision::Keep {
                    reason: format!(
                        "Same {} family, loader and Minecraft version; no project record was needed.",
                        file.family.label()
                    ),
                }
            } else if same_family && same_version && loader_compatible {
                ContentDecision::Keep {
                    reason: format!(
                        "{} loads {} files; no project record was needed for the same Minecraft version.",
                        target.label(),
                        source.copied().map(Software::label).unwrap_or("the old loader")
                    ),
                }
            } else if same_family {
                ContentDecision::Disable {
                    reason: format!(
                        "The loader changed. No Modrinth project record was found, so a {} build could not be checked without guessing. {}",
                        target.label(),
                        disabled_note(file.family)
                    ),
                }
            } else {
                ContentDecision::Disable {
                    reason: format!(
                        "No Modrinth project record was found, so a {} build could not be checked without guessing. {}",
                        target.family().label(),
                        disabled_note(file.family)
                    ),
                }
            }
        }
    }
}

/// Reads the same project's versions and accepts only an exact target loader
/// and game-version match. A nearest older or newer build is not installed.
/// A loader change always queries Modrinth, even at the same Minecraft
/// version, so Forge mods are not left in a Fabric folder or the other way
/// round.
pub fn lookup_content(
    file: &ContentFile,
    record: Option<&InstallRecord>,
    source: Option<&Software>,
    source_version: &str,
    target: &Software,
    target_version: &str,
    modrinth_base: &str,
) -> ContentLookup {
    let Some(record) = record else {
        return ContentLookup::UnknownProject;
    };
    if record.slug.trim().is_empty() {
        return ContentLookup::UnknownProject;
    }
    if file.family == target.family()
        && source_version.trim() == target_version.trim()
        && same_loader(source, target)
    {
        return ContentLookup::NotNeeded;
    }
    let versions = match content_source::project_versions(modrinth_base, &record.slug) {
        Ok(versions) => versions,
        Err(error) => return ContentLookup::Unavailable(format!("{error:#}")),
    };
    let nearest = content_source::nearest_versions_for(
        file.family.content_kind(),
        &versions,
        target.target_loader(),
        target_version,
    );
    match nearest.chosen.filter(|choice| choice.exact) {
        Some(choice) => ContentLookup::Match {
            version: Box::new(choice.version),
            file: Box::new(choice.file),
            game_version: choice.game_version,
        },
        None => ContentLookup::NoMatch,
    }
}

/// A clear warning for a world saved by a newer Minecraft version. The caller
/// must ask for confirmation before switching.
pub fn downgrade_warning(world_version: Option<&str>, target_version: &str) -> Option<String> {
    let world = world_version?.trim();
    if world.is_empty() || !world_import::version_is_newer(world, target_version) {
        return None;
    }
    Some(format!(
        "This world was saved by Minecraft {world}, but the target is {target_version}. \
         An older server cannot read newer chunks: they are dropped and regenerated, and \
         the log says 'chunk data will be lost'. Crafthost does not regenerate the world; \
         keep a backup and cancel if that risk is not acceptable."
    ))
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
    let staging = dir.join(".crafthost-migration-download.jar");
    if !staging.is_file() {
        return Err(anyhow!("the migration download is missing"));
    }
    install_staged_jar_from(dir, jar_name, source_version, &staging)
}

fn install_staged_jar_from(
    dir: &Path,
    jar_name: &str,
    source_version: &str,
    staging: &Path,
) -> Result<Option<PathBuf>> {
    if !staging.is_file() {
        return Err(anyhow!("the migration download is missing"));
    }
    let target = dir.join(jar_name);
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

    if let Err(err) = fs::rename(staging, &target) {
        if let Some(previous) = &previous {
            let _ = fs::rename(previous, &target);
        }
        return Err(err).context("could not install the new server jar");
    }
    Ok(previous)
}

fn keep_previous_jar(dir: &Path, jar_name: &str, source_version: &str) -> Result<Option<PathBuf>> {
    let target = dir.join(jar_name);
    if !target.is_file() {
        return Ok(None);
    }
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
    Ok(Some(previous))
}

fn protected_top_level(name: &str, dir: &Path) -> bool {
    const PROTECTED: &[&str] = &[
        "server.properties",
        "eula.txt",
        "ops.json",
        "whitelist.json",
        "banned-players.json",
        "banned-ips.json",
        "usercache.json",
        "permissions.yml",
        "commands.yml",
        "bukkit.yml",
        "spigot.yml",
        "paper-global.yml",
        "paper-world-defaults.yml",
        "help.yml",
        "banned-players.txt",
        "banned-ips.txt",
        "plugins",
        "mods",
        "plugins-disabled",
        "mods-disabled",
        "resourcepacks",
        "backups",
        "logs",
        "crash-reports",
        "config",
        "defaultconfigs",
    ];
    PROTECTED
        .iter()
        .any(|protected| protected.eq_ignore_ascii_case(name))
        || name.to_ascii_lowercase().starts_with("world")
        || dir.join(name).join("level.dat").is_file()
}

/// Copies loader files into the existing server folder. Worlds, properties,
/// whitelist/ops, playit settings and content folders are never overwritten.
fn merge_tree(source: &Path, destination: &Path) -> Result<()> {
    for entry in
        fs::read_dir(source).with_context(|| format!("could not read {}", source.display()))?
    {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        if protected_top_level(&name, destination) {
            continue;
        }
        let from = entry.path();
        let to = destination.join(&name);
        if from.is_dir() {
            fs::create_dir_all(&to)
                .with_context(|| format!("could not create {}", to.display()))?;
            merge_tree(&from, &to)?;
        } else if from.is_file() {
            if to.is_dir() {
                bail!(
                    "the loader produced a file where a folder exists: {}",
                    to.display()
                );
            }
            fs::copy(&from, &to)
                .with_context(|| format!("could not copy {} into place", to.display()))?;
        }
    }
    Ok(())
}

struct InstalledTarget {
    jar: String,
    launch_args: String,
    previous_jar: Option<PathBuf>,
    loader_build: Option<String>,
}

struct TempTree {
    root: PathBuf,
}

impl TempTree {
    fn new(tag: &str) -> Result<Self> {
        static TREE_SERIAL: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "crafthost-switch-{tag}-{}-{}-{}",
            std::process::id(),
            now_unix(),
            TREE_SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root)
            .with_context(|| format!("could not create {}", root.display()))?;
        Ok(Self { root })
    }

    fn path(&self) -> &Path {
        &self.root
    }
}

impl Drop for TempTree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

struct PreparedJar {
    _cleanup: TempTree,
    staging: PathBuf,
    jar_name: String,
}

struct PreparedLoader {
    _cleanup: TempTree,
    prepared: loader::Prepared,
    target_jar: String,
    launch_args: String,
    loader_build: String,
}

enum PreparedTarget {
    Jar(PreparedJar),
    Loader(Box<PreparedLoader>),
}

/// Downloads and prepares the target software completely outside the server
/// folder. Nothing in the server folder changes here, so Cancel can still stop
/// the switch without damage until this returns and the commit signal is set.
fn prepare_target(
    entry: &VersionEntry,
    jar_name: &str,
    software: Software,
    context: &SwitchContext,
    cancel: &Arc<AtomicBool>,
    backup: &Path,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<PreparedTarget> {
    ensure_not_cancelled(cancel, Some(backup))?;
    match software {
        Software::Vanilla | Software::Paper => {
            let cleanup = TempTree::new("server")?;
            let staging = cleanup.path().join("download.jar");
            progress(
                0.40,
                &format!("Downloading the {} server", software.label()),
            );
            let mut download_progress = |fraction: f32, note: &str| {
                if !cancel.load(Ordering::SeqCst) {
                    progress(0.40 + fraction * 0.30, note);
                }
            };
            let result = match software {
                Software::Vanilla => minecraft::download_server_to_cancellable(
                    entry,
                    &staging,
                    Some(cancel.as_ref()),
                    &mut download_progress,
                ),
                Software::Paper => minecraft::download_paper_server_cancellable(
                    &staging,
                    &entry.id,
                    Some(cancel.as_ref()),
                    &mut download_progress,
                ),
                _ => unreachable!(),
            };
            if cancel.load(Ordering::SeqCst) {
                return Err(cancelled_error(Some(backup)));
            }
            if let Err(err) = result {
                return Err(err.context("could not download the target server software"));
            }
            Ok(PreparedTarget::Jar(PreparedJar {
                _cleanup: cleanup,
                staging,
                jar_name: jar_name.to_string(),
            }))
        }
        Software::Fabric | Software::Quilt | Software::Forge | Software::NeoForge => {
            let flavor = software.flavor();
            let sources = loader::Sources::default();
            progress(
                0.40,
                &format!("Reading the live {} build list", software.label()),
            );
            ensure_not_cancelled(cancel, Some(backup))?;
            let catalog = loader::fetch_catalog(flavor, &entry.id, &sources)
                .with_context(|| format!("could not read the {} build list", software.label()))?;
            ensure_not_cancelled(cancel, Some(backup))?;
            let loader_version = catalog.versions.first().cloned().ok_or_else(|| {
                anyhow!(
                    "{} has no build for Minecraft {}.",
                    software.label(),
                    entry.id
                )
            })?;
            let cleanup = TempTree::new("loader")?;
            let target = cleanup.path().join("target");
            fs::create_dir_all(&target)
                .with_context(|| format!("could not create {}", target.display()))?;
            let config = ServerConfig::new("switch", target.clone());
            let plan = loader::create_plan(
                flavor,
                &entry.id,
                &loader_version.id,
                &catalog,
                &sources,
                target,
                config,
                context.java.clone(),
                cancel.clone(),
            )?;
            let prepared =
                match loader::prepare(&plan, context.installer_runner, &mut |fraction, note| {
                    if !cancel.load(Ordering::SeqCst) {
                        progress(0.42 + fraction * 0.38, note);
                    }
                }) {
                    Ok(prepared) => prepared,
                    Err(error) => {
                        if cancel.load(Ordering::SeqCst) {
                            return Err(cancelled_error(Some(backup)));
                        }
                        return Err(error.context(format!(
                            "could not prepare the {} server",
                            software.label()
                        )));
                    }
                };
            ensure_not_cancelled(cancel, Some(backup))?;
            let prepared_config = prepared.prepared_config().clone();
            Ok(PreparedTarget::Loader(Box::new(PreparedLoader {
                _cleanup: cleanup,
                prepared,
                target_jar: prepared_config.jar,
                launch_args: prepared_config.launch_args,
                loader_build: loader_version.id,
            })))
        }
    }
}

/// Applies the completely prepared target to the server folder. This is the
/// short local commit step; it never downloads anything.
fn commit_target(
    dir: &Path,
    source_version: &str,
    prepared: PreparedTarget,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<InstalledTarget> {
    match prepared {
        PreparedTarget::Jar(prepared) => {
            progress(0.86, "Installing the new server jar");
            let previous_jar = install_staged_jar_from(
                dir,
                &prepared.jar_name,
                source_version,
                &prepared.staging,
            )?;
            Ok(InstalledTarget {
                jar: prepared.jar_name,
                launch_args: String::new(),
                previous_jar,
                loader_build: None,
            })
        }
        PreparedTarget::Loader(prepared) => {
            let staging = prepared.prepared.path().to_path_buf();
            let target_jar = prepared.target_jar.clone();
            let launch_args = prepared.launch_args.clone();
            let mut jar_names = Vec::new();
            if !target_jar.trim().is_empty() {
                jar_names.push(target_jar.clone());
            }
            if !jar_names.iter().any(|name| name == "server.jar") {
                jar_names.push("server.jar".to_string());
            }
            // Keep every top-level jar the loader merge could replace,
            // including Quilt's `server.jar` beside its launcher jar.
            let mut previous_jars = Vec::new();
            for name in jar_names {
                if let Some(path) = keep_previous_jar(dir, &name, source_version)? {
                    previous_jars.push((path, name));
                }
            }
            progress(0.86, "Copying loader files into the server folder");
            if let Err(error) = merge_tree(&staging, dir) {
                for (previous, name) in previous_jars {
                    let destination = dir.join(name);
                    let _ = fs::remove_file(&destination);
                    let _ = fs::rename(previous, destination);
                }
                return Err(error);
            }
            drop(prepared.prepared);
            progress(0.88, "Loader files installed");
            Ok(InstalledTarget {
                jar: target_jar,
                launch_args,
                previous_jar: previous_jars.into_iter().next().map(|(path, _)| path),
                loader_build: Some(prepared.loader_build),
            })
        }
    }
}

fn disable_file(dir: &Path, file: &ContentFile) -> Result<PathBuf> {
    let folder = dir.join(file.family.disabled_folder());
    fs::create_dir_all(&folder)
        .with_context(|| format!("could not create {}", folder.display()))?;
    let target = unique_path(folder.join(&file.file_name));
    fs::rename(&file.path, &target).with_context(|| {
        format!(
            "could not move {} into {}",
            file.file_name,
            file.family.disabled_folder()
        )
    })?;
    Ok(target)
}

fn disable_after_failure(dir: &Path, file: &ContentFile) -> String {
    match disable_file(dir, file) {
        Ok(path) => format!(
            "The old file was disabled at {}.",
            path.strip_prefix(dir)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/")
        ),
        Err(error) => format!("The old file could not be disabled: {error:#}."),
    }
}

fn restore_file(disabled: &Path, original: &Path) -> Result<()> {
    if original.exists() {
        bail!("{} already exists", original.display());
    }
    fs::rename(disabled, original)
        .with_context(|| format!("could not restore {}", original.display()))
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn cancelled_error(backup: Option<&Path>) -> anyhow::Error {
    match backup {
        Some(path) => anyhow!(
            "Switch cancelled. Nothing was changed; the safety backup is at {}.",
            path.display()
        ),
        None => anyhow!("Switch cancelled before any changes."),
    }
}

fn ensure_not_cancelled(cancel: &AtomicBool, backup: Option<&Path>) -> Result<()> {
    if cancel.load(Ordering::SeqCst) {
        Err(cancelled_error(backup))
    } else {
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_move(
    dir: &Path,
    file: &ContentFile,
    record: Option<&InstallRecord>,
    candidate: VersionChoice,
    target: &Target,
    records_path: Option<&Path>,
    updated_records: &mut Vec<InstallRecord>,
    reason: String,
    source: &Path,
) -> ContentOutcome {
    let mut reason = reason;
    let project = record
        .map(|record| record.title.clone())
        .filter(|title| !title.trim().is_empty())
        .unwrap_or_else(|| file.file_name.clone());
    let disabled = match disable_file(dir, file) {
        Ok(path) => path,
        Err(error) => {
            return ContentOutcome {
                file: file.file_name.clone(),
                project,
                action: ContentAction::Skipped,
                reason: format!("Could not move the file: {error:#}."),
                new_file: None,
            }
        }
    };
    let installed = match content_install::install_file(
        source,
        dir,
        target.software.family().install_kind(),
        "",
        &candidate.file.filename,
        false,
    ) {
        Ok(path) => path,
        Err(error) => {
            let restored = restore_file(&disabled, &file.path);
            let note = match restored {
                Ok(()) => "the old file was restored".to_string(),
                Err(restore_error) => format!(
                    "the old file is at {} because it could not be restored: {restore_error}",
                    disabled.display()
                ),
            };
            return ContentOutcome {
                file: file.file_name.clone(),
                project,
                action: ContentAction::Skipped,
                reason: format!("Could not install the matching build: {error}. {note}."),
                new_file: None,
            };
        }
    };
    let new_name = installed
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| candidate.file.filename.clone());
    if let Some(old) = record {
        let new_record = InstallRecord {
            project_id: old.project_id.clone(),
            slug: old.slug.clone(),
            title: old.title.clone(),
            version_id: candidate.version.id.clone(),
            version_number: candidate.version.version_number.clone(),
            game_version: candidate.game_version.clone(),
            loader: target.software.target_loader().to_string(),
            kind: target.software.family().install_kind(),
            file_name: new_name.clone(),
            installed_at_unix: now_unix(),
            required_dependencies: Vec::new(),
        };
        if let Some(path) = records_path {
            if let Err(error) = content_install::record_install(path, new_record.clone()) {
                reason = format!("{reason} The install record could not be updated: {error:#}.");
            }
        }
        updated_records.push(new_record);
    }
    ContentOutcome {
        file: file.file_name.clone(),
        project,
        action: ContentAction::Moved,
        reason: format!(
            "{reason} The old file is kept at {}.",
            disabled
                .strip_prefix(dir)
                .unwrap_or(&disabled)
                .to_string_lossy()
                .replace('\\', "/")
        ),
        new_file: Some(new_name),
    }
}

struct PreparedDownloads {
    _cleanup: Option<TempTree>,
    files: Vec<Option<Result<PathBuf, String>>>,
}

/// Downloads every matching replacement build before any server file changes.
/// A failed download stays a per-file failure (the old file is disabled later),
/// while Cancel discards the temporary files and leaves the server untouched.
fn prepare_content_downloads(
    plans: &[(ContentFile, Option<InstallRecord>, ContentDecision)],
    cancel: &Arc<AtomicBool>,
    backup: &Path,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<PreparedDownloads> {
    let moves = plans
        .iter()
        .filter(|(_, _, decision)| matches!(decision, ContentDecision::Move { .. }))
        .count();
    let mut cleanup: Option<TempTree> = None;
    let mut files = Vec::with_capacity(plans.len());
    let mut done = 0usize;
    for (index, (_, _, decision)) in plans.iter().enumerate() {
        let ContentDecision::Move { candidate, .. } = decision else {
            files.push(None);
            continue;
        };
        ensure_not_cancelled(cancel.as_ref(), Some(backup))?;
        if cleanup.is_none() {
            cleanup = Some(TempTree::new("content")?);
        }
        let filename = Path::new(&candidate.file.filename)
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| "download.jar".to_string());
        let destination = cleanup
            .as_ref()
            .expect("temp tree")
            .path()
            .join(format!("{index}-{filename}"));
        progress(
            0.24 + 0.14 * (done as f32 / moves.max(1) as f32),
            "Downloading matching plugins and mods",
        );
        let result = minecraft::download_to_limited_cancellable(
            &candidate.file.url,
            &destination,
            Some(content_install::MAX_INSTALL_BYTES),
            cancel.as_ref(),
            &mut |_, _| {},
        );
        if cancel.load(Ordering::SeqCst) {
            return Err(cancelled_error(Some(backup)));
        }
        match result {
            Ok(()) => files.push(Some(Ok(destination))),
            Err(error) => files.push(Some(Err(format!("{error:#}")))),
        }
        done += 1;
    }
    Ok(PreparedDownloads {
        _cleanup: cleanup,
        files,
    })
}

#[allow(clippy::too_many_arguments)]
fn apply_content(
    dir: &Path,
    target: &Target,
    plans: Vec<(ContentFile, Option<InstallRecord>, ContentDecision)>,
    prepared: &PreparedDownloads,
    records_path: Option<&Path>,
    updated_records: &mut Vec<InstallRecord>,
    progress: &mut dyn FnMut(f32, &str),
) -> Vec<ContentOutcome> {
    let total = plans.len().max(1);
    let mut outcomes = Vec::new();
    for (index, (file, record, decision)) in plans.into_iter().enumerate() {
        let project = record
            .as_ref()
            .map(|record| record.title.clone())
            .filter(|title| !title.trim().is_empty())
            .unwrap_or_else(|| file.file_name.clone());
        let outcome = match decision {
            ContentDecision::Keep { reason } => ContentOutcome {
                file: file.file_name.clone(),
                project,
                action: ContentAction::Kept,
                reason,
                new_file: None,
            },
            ContentDecision::Disable { reason } => match disable_file(dir, &file) {
                Ok(path) => ContentOutcome {
                    file: file.file_name.clone(),
                    project,
                    action: ContentAction::Disabled,
                    reason,
                    new_file: Some(
                        path.strip_prefix(dir)
                            .unwrap_or(&path)
                            .to_string_lossy()
                            .replace('\\', "/"),
                    ),
                },
                Err(error) => ContentOutcome {
                    file: file.file_name.clone(),
                    project,
                    action: ContentAction::Skipped,
                    reason: format!("{reason} Could not disable the file: {error:#}."),
                    new_file: None,
                },
            },
            ContentDecision::Move { candidate, reason } => match prepared.files.get(index) {
                Some(Some(Ok(source))) => apply_move(
                    dir,
                    &file,
                    record.as_ref(),
                    *candidate,
                    target,
                    records_path,
                    updated_records,
                    reason,
                    source,
                ),
                Some(Some(Err(error))) => {
                    let note = disable_after_failure(dir, &file);
                    ContentOutcome {
                        file: file.file_name.clone(),
                        project,
                        action: ContentAction::Skipped,
                        reason: format!("Could not download a matching build: {error}. {note}"),
                        new_file: None,
                    }
                }
                _ => {
                    let note = disable_after_failure(dir, &file);
                    ContentOutcome {
                        file: file.file_name.clone(),
                        project,
                        action: ContentAction::Skipped,
                        reason: format!("Could not prepare the matching download. {note}"),
                        new_file: None,
                    }
                }
            },
        };
        outcomes.push(outcome);
        progress(
            0.88 + 0.10 * ((index + 1) as f32 / total as f32),
            "Updating plugins and mods",
        );
    }
    outcomes
}

/// Backs up the complete data folder, installs the target software, and moves
/// or disables content according to the decision rules. Worlds, properties,
/// whitelist/ops and the playit setting are never rewritten.
#[allow(clippy::too_many_arguments)]
pub fn migrate(
    dir: &Path,
    jar_name: &str,
    source_version: &str,
    source_software: Option<Software>,
    entry: &VersionEntry,
    software: Software,
    context: &SwitchContext,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<Report> {
    let cancel = Arc::new(AtomicBool::new(false));
    migrate_cancellable(
        dir,
        jar_name,
        source_version,
        source_software,
        entry,
        software,
        context,
        cancel,
        progress,
    )
}

/// The cancellable switch. Cancel is checked during the backup, Modrinth
/// checks, replacement downloads and target preparation. All of those stages
/// leave the server folder untouched; only the short local commit after
/// `COMMIT_FRACTION` changes files and no longer accepts Cancel.
#[allow(clippy::too_many_arguments)]
pub fn migrate_cancellable(
    dir: &Path,
    jar_name: &str,
    source_version: &str,
    source_software: Option<Software>,
    entry: &VersionEntry,
    software: Software,
    context: &SwitchContext,
    cancel: Arc<AtomicBool>,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<Report> {
    ensure_not_cancelled(cancel.as_ref(), None)?;
    let before = inspect(dir);
    let world_version = world_import::world_version(dir);
    let downgrade = downgrade_warning(world_version.as_deref(), &entry.id);
    progress(
        0.02,
        "Backing up worlds, plugins, mods and player data (large servers can take a while)",
    );
    let backup = backup::create_migration(dir).context("switch backup failed")?;
    ensure_not_cancelled(cancel.as_ref(), Some(&backup))?;
    progress(
        0.10,
        &format!("Safety backup ready at {}", backup.display()),
    );

    let records_path = content_install::metadata_path(context.app_data, context.server_id);
    let (records, records_write_path) = match context.records {
        Some(records) => (records.to_vec(), None),
        None => (
            content_install::load_records(&records_path),
            Some(records_path.as_path()),
        ),
    };
    let content_files = scan_content(dir);
    let target = Target { software };
    let mut plans = Vec::new();
    for (index, file) in content_files.iter().enumerate() {
        ensure_not_cancelled(cancel.as_ref(), Some(&backup))?;
        let record = find_record(&records, &file.file_name).cloned();
        let lookup = lookup_content(
            file,
            record.as_ref(),
            source_software.as_ref(),
            source_version,
            &software,
            &entry.id,
            context.modrinth_base,
        );
        ensure_not_cancelled(cancel.as_ref(), Some(&backup))?;
        let decision = decide_content(
            file,
            source_software.as_ref(),
            source_version,
            &software,
            &entry.id,
            lookup,
        );
        plans.push((file.clone(), record, decision));
        progress(
            0.10 + 0.14 * ((index + 1) as f32 / content_files.len().max(1) as f32),
            "Checking plugins and mods against Modrinth",
        );
    }

    let prepared_content = prepare_content_downloads(&plans, &cancel, &backup, progress)?;
    let prepared_target = prepare_target(
        entry, jar_name, software, context, &cancel, &backup, progress,
    )?;
    ensure_not_cancelled(cancel.as_ref(), Some(&backup))?;
    progress(
        COMMIT_FRACTION,
        "Applying the new server software and content (final step)",
    );
    let installed = commit_target(dir, source_version, prepared_target, progress)?;
    let mut updated_records = Vec::new();
    let content = apply_content(
        dir,
        &target,
        plans,
        &prepared_content,
        records_write_path,
        &mut updated_records,
        progress,
    );

    let after = inspect(dir);
    if after.worlds != before.worlds
        || after.players != before.players
        || after.resource_packs != before.resource_packs
        || after.config_files != before.config_files
    {
        return Err(anyhow!(
            "the server software was installed, but the asset check changed unexpectedly \
             (worlds {:?} -> {:?}, players {} -> {}, resource packs {} -> {}, configs {} -> {}). \
             The safety backup is at {}.",
            before.worlds,
            after.worlds,
            before.players,
            after.players,
            before.resource_packs,
            after.resource_packs,
            before.config_files,
            after.config_files,
            backup.display()
        ));
    }

    let mut notes = Vec::new();
    if let Some(previous) = &installed.previous_jar {
        notes.push(format!(
            "The previous server jar is kept at {}.",
            previous.strip_prefix(dir).unwrap_or(previous).display()
        ));
    }
    if let Some(build) = &installed.loader_build {
        notes.push(format!("{} loader build {build}.", software.label()));
    }
    if software == Software::Vanilla && before.plugins > 0 {
        notes.push(
            "Vanilla does not load plugins. Plugin files stay in plugins/ or plugins-disabled/."
                .to_string(),
        );
    }
    if content_files.is_empty() {
        notes.push("No active plugins or mods were found.".to_string());
    }
    if let Some(source) = source_software {
        if source.flavor() != software.flavor() {
            notes.push(format!(
                "Loader changed from {} to {}; matching builds were checked for {} and incompatible files were moved to the disabled folder.",
                source.label(),
                software.label(),
                software.label()
            ));
        }
    }
    let disabled = content
        .iter()
        .filter(|outcome| outcome.action == ContentAction::Disabled)
        .count();
    if disabled > 0 {
        notes.push(format!(
            "{disabled} file(s) were disabled for the new loader and moved to plugins-disabled/ or mods-disabled/. Nothing was deleted; the safety backup is at {}.",
            backup.display()
        ));
    }
    if content.iter().any(|outcome| {
        outcome.action == ContentAction::Disabled
            && outcome.reason.contains("Could not check Modrinth")
    }) {
        notes.push(
            "Some content could not be checked because Modrinth was unreachable; those files were disabled, not guessed."
                .to_string(),
        );
    }

    progress(1.0, "Switch complete");
    Ok(Report {
        source_version: source_version.to_string(),
        target_version: entry.id.clone(),
        software,
        source_software,
        backup,
        previous_jar: installed.previous_jar,
        assets: after,
        target_jar: installed.jar,
        target_launch_args: installed.launch_args,
        loader_build: installed.loader_build,
        world_version,
        downgrade_warning: downgrade,
        content,
        notes,
        completed_at_unix: now_unix(),
        updated_records,
    })
}

/// Path for one server's saved switch report.
pub fn report_path(app_data: &Path, server_id: &str) -> PathBuf {
    app_data
        .join("switch-reports")
        .join(format!("{}.json", safe_component(server_id)))
}

/// Saves the report through a temporary file and a rename. A failed save is
/// returned so the caller can say the switch finished but the report did not.
pub fn save_report(path: &Path, report: &Report) -> Result<()> {
    let Some(parent) = path.parent() else {
        bail!("the switch report path has no folder");
    };
    fs::create_dir_all(parent).with_context(|| format!("could not create {}", parent.display()))?;
    let temp = parent.join(format!(
        ".crafthost-report-{}-{}.tmp",
        std::process::id(),
        now_unix()
    ));
    let text =
        serde_json::to_string_pretty(report).context("could not encode the switch report")?;
    fs::write(&temp, text).with_context(|| format!("could not write {}", temp.display()))?;
    if path.exists() {
        fs::remove_file(path).with_context(|| format!("could not replace {}", path.display()))?;
    }
    fs::rename(&temp, path).with_context(|| format!("could not finish {}", path.display()))?;
    Ok(())
}

/// Reads a saved report. A missing or unreadable file is `None`; the UI can say
/// no report exists instead of inventing one.
pub fn load_report(path: &Path) -> Option<Report> {
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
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

    fn content_file(family: ContentFamily, name: &str) -> ContentFile {
        ContentFile {
            family,
            file_name: name.to_string(),
            path: PathBuf::from(name),
        }
    }

    fn version(id: &str, game: &str, loader: &str) -> ProjectVersion {
        ProjectVersion {
            id: id.to_string(),
            name: id.to_string(),
            version_number: id.to_string(),
            version_type: "release".to_string(),
            game_versions: vec![game.to_string()],
            loaders: vec![loader.to_string()],
            date_published: "2026-01-01T00:00:00Z".to_string(),
            environment: "server_only".to_string(),
            files: vec![VersionFile {
                url: "https://example.test/file.jar".to_string(),
                filename: format!("{id}.jar"),
                primary: true,
                size: 10,
            }],
            dependencies: Vec::new(),
        }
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
    fn software_families_are_plugins_or_mods() {
        assert_eq!(Software::Paper.family(), ContentFamily::Plugins);
        assert_eq!(Software::Vanilla.family(), ContentFamily::Plugins);
        assert_eq!(
            Software::Paper.family().install_kind(),
            InstallContentKind::Plugins
        );
        for software in [
            Software::Fabric,
            Software::Quilt,
            Software::Forge,
            Software::NeoForge,
        ] {
            assert_eq!(software.family(), ContentFamily::Mods);
            assert_eq!(software.family().install_kind(), InstallContentKind::Mods);
        }
    }

    #[test]
    fn same_family_and_version_keeps_the_file() {
        let file = content_file(ContentFamily::Mods, "Example.jar");
        let decision = decide_content(
            &file,
            Some(&Software::Quilt),
            "1.21.4",
            &Software::Quilt,
            "1.21.4",
            ContentLookup::NotNeeded,
        );
        assert!(matches!(decision, ContentDecision::Keep { .. }));
    }

    #[test]
    fn a_loader_change_disables_unmatched_mods_at_the_same_version() {
        let file = content_file(ContentFamily::Mods, "FabricMod.jar");
        for target in [Software::Forge, Software::NeoForge] {
            let decision = decide_content(
                &file,
                Some(&Software::Fabric),
                "1.21.4",
                &target,
                "1.21.4",
                ContentLookup::UnknownProject,
            );
            match decision {
                ContentDecision::Disable { reason } => {
                    assert!(reason.contains("loader changed"), "{reason}");
                    assert!(reason.contains("mods-disabled/"), "{reason}");
                    assert!(reason.contains("not deleted"), "{reason}");
                }
                other => panic!("expected a disable, got {other:?}"),
            }
        }
    }

    #[test]
    fn quilt_keeps_a_fabric_mod_without_a_separate_quilt_build() {
        let file = content_file(ContentFamily::Mods, "FabricMod.jar");
        let decision = decide_content(
            &file,
            Some(&Software::Fabric),
            "1.21.4",
            &Software::Quilt,
            "1.21.4",
            ContentLookup::NoMatch,
        );
        match decision {
            ContentDecision::Keep { reason } => {
                assert!(reason.contains("Quilt loads Fabric files"), "{reason}");
            }
            other => panic!("expected a keep, got {other:?}"),
        }
        // A newer Minecraft version still needs a matching build; the loader
        // compatibility is not a free pass around the game version check.
        let decision = decide_content(
            &file,
            Some(&Software::Fabric),
            "1.21.3",
            &Software::Quilt,
            "1.21.4",
            ContentLookup::NoMatch,
        );
        assert!(matches!(decision, ContentDecision::Disable { .. }));
    }

    #[test]
    fn quilt_mods_do_not_stay_in_a_fabric_server() {
        let file = content_file(ContentFamily::Mods, "QuiltMod.jar");
        let decision = decide_content(
            &file,
            Some(&Software::Quilt),
            "1.21.4",
            &Software::Fabric,
            "1.21.4",
            ContentLookup::UnknownProject,
        );
        assert!(matches!(decision, ContentDecision::Disable { .. }));
    }

    #[test]
    fn same_loader_same_version_keeps_an_unrecorded_file() {
        let file = content_file(ContentFamily::Mods, "Mod.jar");
        let decision = decide_content(
            &file,
            Some(&Software::Fabric),
            "1.21.4",
            &Software::Fabric,
            "1.21.4",
            ContentLookup::UnknownProject,
        );
        assert!(matches!(decision, ContentDecision::Keep { .. }));
    }

    #[test]
    fn a_matching_target_build_moves_the_file() {
        let file = content_file(ContentFamily::Plugins, "Plugin.jar");
        let decision = decide_content(
            &file,
            Some(&Software::Fabric),
            "1.21.4",
            &Software::Fabric,
            "1.21.4",
            ContentLookup::Match {
                version: Box::new(version("v2", "1.21.4", "fabric")),
                file: Box::new(VersionFile {
                    url: "https://example.test/mod.jar".to_string(),
                    filename: "Mod.jar".to_string(),
                    primary: true,
                    size: 10,
                }),
                game_version: "1.21.4".to_string(),
            },
        );
        match decision {
            ContentDecision::Move { candidate, .. } => {
                assert_eq!(candidate.file.filename, "Mod.jar");
                assert_eq!(candidate.game_version, "1.21.4");
            }
            other => panic!("expected a move, got {other:?}"),
        }
    }

    #[test]
    fn no_target_build_disables_the_file() {
        let file = content_file(ContentFamily::Plugins, "Plugin.jar");
        let decision = decide_content(
            &file,
            Some(&Software::Paper),
            "1.21.4",
            &Software::Forge,
            "1.21.4",
            ContentLookup::NoMatch,
        );
        match decision {
            ContentDecision::Disable { reason } => {
                assert!(reason.contains("No mod build"));
                assert!(reason.contains("cannot load"));
            }
            other => panic!("expected a disable, got {other:?}"),
        }
    }

    #[test]
    fn an_unavailable_check_disables_instead_of_guessing() {
        let file = content_file(ContentFamily::Mods, "Example.jar");
        let decision = decide_content(
            &file,
            Some(&Software::Fabric),
            "1.21.4",
            &Software::Fabric,
            "1.21.4",
            ContentLookup::Unavailable("network down".to_string()),
        );
        match decision {
            ContentDecision::Disable { reason } => {
                assert!(reason.contains("Could not check Modrinth"));
                assert!(reason.contains("disabled"));
            }
            other => panic!("expected a disable, got {other:?}"),
        }
    }

    #[test]
    fn a_plugin_is_never_kept_for_a_mod_loader_without_a_build() {
        let file = content_file(ContentFamily::Plugins, "Plugin.jar");
        let decision = decide_content(
            &file,
            Some(&Software::Paper),
            "1.21.4",
            &Software::NeoForge,
            "1.21.4",
            ContentLookup::UnknownProject,
        );
        assert!(matches!(decision, ContentDecision::Disable { .. }));
    }

    #[test]
    fn downgrade_warning_only_appears_for_a_newer_world() {
        assert!(downgrade_warning(Some("1.21.5"), "1.21.4").is_some());
        assert!(downgrade_warning(Some("1.21.4"), "1.21.4").is_none());
        assert!(downgrade_warning(Some("1.21.3"), "1.21.4").is_none());
        assert!(downgrade_warning(None, "1.21.4").is_none());
    }

    #[test]
    fn report_round_trips_through_disk() {
        let dir = scratch("report");
        let path = report_path(&dir, "server/one");
        let report = Report {
            source_version: "1.21.4".to_string(),
            target_version: "1.21.5".to_string(),
            software: Software::Fabric,
            source_software: None,
            backup: dir.join("backup.zip"),
            previous_jar: None,
            assets: Assets::default(),
            target_jar: "fabric-server-launch.jar".to_string(),
            target_launch_args: String::new(),
            loader_build: Some("0.20.1".to_string()),
            world_version: Some("1.21.4".to_string()),
            downgrade_warning: None,
            content: vec![ContentOutcome {
                file: "Example.jar".to_string(),
                project: "Example".to_string(),
                action: ContentAction::Kept,
                reason: "same family".to_string(),
                new_file: None,
            }],
            notes: vec!["note".to_string()],
            completed_at_unix: 1,
            updated_records: Vec::new(),
        };
        save_report(&path, &report).unwrap();
        assert_eq!(load_report(&path), Some(report));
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
    /// complete switch path is exercised without Mojang or a 50 MB download.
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

    fn test_context<'a>(dir: &'a Path, runner: &'a loader::InstallerRunner) -> SwitchContext<'a> {
        SwitchContext {
            java: None,
            installer_runner: runner,
            modrinth_base: "http://127.0.0.1:9",
            app_data: dir,
            server_id: "test",
            records: None,
        }
    }

    #[test]
    fn migration_replaces_the_jar_and_keeps_worlds() {
        let dir = scratch("migrate");
        asset_fixture(&dir);
        let (url, server) = tiny_download_server();
        let entry = VersionEntry {
            id: "1.21.5".to_string(),
            kind: "release".to_string(),
            url,
        };
        let runner: loader::InstallerRunner = Arc::new(|_| Ok(()));
        let context = test_context(&dir, &runner);
        let mut notes = Vec::new();
        let report = migrate(
            &dir,
            "server.jar",
            "26.3",
            None,
            &entry,
            Software::Vanilla,
            &context,
            &mut |_, note| notes.push(note.to_string()),
        )
        .unwrap();
        server.join().unwrap();

        assert_eq!(report.target_version, "1.21.5");
        assert_eq!(report.assets, inspect(&dir));
        assert_eq!(report.assets.worlds, vec!["world", "world_nether"]);
        assert_eq!(report.assets.players, 2);
        assert_eq!(report.assets.plugins, 0);
        assert_eq!(report.assets.mods, 0);
        assert!(dir.join("plugins-disabled/TestPlugin.jar").is_file());
        assert!(dir.join("mods-disabled/ExampleMod.jar").is_file());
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
        let runner: loader::InstallerRunner = Arc::new(|_| Ok(()));
        let context = test_context(&dir, &runner);
        let mut steps = Vec::new();
        let report = migrate(
            &dir,
            "server.jar",
            "26.3",
            None,
            &entry,
            Software::Paper,
            &context,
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

    #[test]
    fn a_cancelled_switch_leaves_the_server_unchanged_and_keeps_the_backup() {
        let dir = scratch("cancel");
        asset_fixture(&dir);
        let entry = VersionEntry {
            id: "1.21.5".to_string(),
            kind: "release".to_string(),
            url: "http://127.0.0.1:9/unused".to_string(),
        };
        let runner: loader::InstallerRunner = Arc::new(|_| Ok(()));
        let context = test_context(&dir, &runner);
        let cancel = Arc::new(AtomicBool::new(false));
        let trigger = cancel.clone();
        let mut notes = Vec::new();
        let result = migrate_cancellable(
            &dir,
            "server.jar",
            "26.3",
            None,
            &entry,
            Software::Vanilla,
            &context,
            cancel,
            &mut |_, note| {
                notes.push(note.to_string());
                if note.starts_with("Downloading the Vanilla server") {
                    trigger.store(true, Ordering::SeqCst);
                }
            },
        );
        let error = result.expect_err("a cancelled switch must not finish");
        let text = format!("{error:#}");
        assert!(text.contains("Switch cancelled"), "{text}");
        assert!(text.contains("Nothing was changed"), "{text}");
        assert_eq!(fs::read(dir.join("server.jar")).unwrap(), b"old jar");
        assert!(dir.join("plugins/TestPlugin.jar").is_file());
        assert!(dir.join("mods/ExampleMod.jar").is_file());
        assert!(!dir.join("plugins-disabled").exists());
        assert!(!dir.join("mods-disabled").exists());
        assert!(dir.join("world/level.dat").is_file());
        let backups: Vec<PathBuf> = fs::read_dir(dir.join("backups"))
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .collect();
        assert_eq!(backups.len(), 1, "the safety backup stays usable");
        assert!(backups[0]
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("pre-migration-"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn matching_content_is_downloaded_replaced_and_recorded() {
        use std::io::Write as _;

        let dir = scratch("replace");
        let app_data = scratch("replace-app");
        fs::create_dir_all(dir.join("plugins")).unwrap();
        fs::write(dir.join("plugins/OldPlugin.jar"), b"old plugin").unwrap();
        let records_path = content_install::metadata_path(&app_data, "server-id");
        let old_record = InstallRecord {
            project_id: "proj".to_string(),
            slug: "example-plugin".to_string(),
            title: "Example Plugin".to_string(),
            version_id: "old".to_string(),
            version_number: "1.0".to_string(),
            game_version: "1.21.3".to_string(),
            loader: "paper".to_string(),
            kind: InstallContentKind::Plugins,
            file_name: "OldPlugin.jar".to_string(),
            installed_at_unix: 1,
            required_dependencies: Vec::new(),
        };
        content_install::record_install(&records_path, old_record.clone()).unwrap();

        let mut archive = Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut archive);
            writer
                .start_file(
                    "META-INF/MANIFEST.MF",
                    zip::write::SimpleFileOptions::default(),
                )
                .unwrap();
            writer.write_all(b"Manifest-Version: 1.0\n").unwrap();
            writer.finish().unwrap();
        }
        let expected_jar = archive.into_inner();
        let served_jar = expected_jar.clone();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            for stream in listener.incoming().take(1) {
                let mut stream = stream.unwrap();
                let mut request = [0u8; 2048];
                let _ = stream.read(&mut request);
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/java-archive\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    served_jar.len()
                )
                .unwrap();
                stream.write_all(&served_jar).unwrap();
            }
        });

        let mut candidate = version("v2", "1.21.4", "fabric");
        candidate.files[0].url = format!("http://{address}/ExampleMod-2.jar");
        candidate.files[0].filename = "ExampleMod-2.jar".to_string();
        let candidate = VersionChoice {
            version: candidate,
            game_version: "1.21.4".to_string(),
            exact: true,
            relation: content_source::VersionRelation::Exact,
            file: VersionFile {
                url: format!("http://{address}/ExampleMod-2.jar"),
                filename: "ExampleMod-2.jar".to_string(),
                primary: true,
                size: 14,
            },
        };
        let file = ContentFile {
            family: ContentFamily::Plugins,
            file_name: "OldPlugin.jar".to_string(),
            path: dir.join("plugins/OldPlugin.jar"),
        };
        let plans = vec![(
            file,
            Some(old_record),
            ContentDecision::Move {
                candidate: Box::new(candidate),
                reason: "A matching mod build was found on Modrinth.".to_string(),
            },
        )];
        let cancel = Arc::new(AtomicBool::new(false));
        let prepared =
            prepare_content_downloads(&plans, &cancel, &dir.join("safety.zip"), &mut |_, _| {})
                .unwrap();
        let target = Target {
            software: Software::Fabric,
        };
        let mut updated_records = Vec::new();
        let outcomes = apply_content(
            &dir,
            &target,
            plans,
            &prepared,
            Some(&records_path),
            &mut updated_records,
            &mut |_, _| {},
        );
        server.join().unwrap();
        assert_eq!(outcomes.len(), 1);
        assert_eq!(
            outcomes[0].action,
            ContentAction::Moved,
            "{}",
            outcomes[0].reason
        );
        assert_eq!(outcomes[0].new_file.as_deref(), Some("ExampleMod-2.jar"));
        assert!(!dir.join("plugins/OldPlugin.jar").exists());
        assert!(dir.join("plugins-disabled/OldPlugin.jar").is_file());
        assert_eq!(
            fs::read(dir.join("mods/ExampleMod-2.jar")).unwrap(),
            expected_jar
        );
        let records = content_install::load_records(&records_path);
        let updated = records
            .iter()
            .find(|record| record.file_name == "ExampleMod-2.jar")
            .expect("the replacement record was written");
        assert_eq!(updated.slug, "example-plugin");
        assert_eq!(updated.loader, "fabric");
        assert_eq!(updated.game_version, "1.21.4");
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&app_data);
    }
}
