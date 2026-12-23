use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use zip::write::SimpleFileOptions;

/// Prefix used for archives created by the automatic schedule. Retention
/// identifies its own archives by the manifest reason, with this prefix as the
/// fallback for archives written by older builds.
pub const AUTO_BACKUP_PREFIX: &str = "auto-backup-";
const MANUAL_BACKUP_PREFIX: &str = "backup-";
const BEFORE_RESTORE_PREFIX: &str = "before-restore-";
pub const BEFORE_INSTALL_PREFIX: &str = "before-install-";
pub const WORLD_DOWNLOAD_PREFIX: &str = "world-download-";
const MANIFEST_SUFFIX: &str = ".zip.json";
const SHA_BUFFER: usize = 64 * 1024;

/// Why an archive exists. The reason is stored in the manifest and in the
/// file name, so a backup stays explainable even if one of the two is removed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Reason {
    Manual,
    Scheduled,
    BeforeRestore,
    /// Content folders and the world saved before a mod or plugin install.
    BeforeInstall,
    /// A temporary world snapshot prepared for a direct download. It is hidden
    /// from the normal backup list and removed after the transfer.
    Download,
}

impl Reason {
    pub fn label(self) -> &'static str {
        match self {
            Reason::Manual => "Manual",
            Reason::Scheduled => "Scheduled",
            Reason::BeforeRestore => "Before restore",
            Reason::BeforeInstall => "Before install",
            Reason::Download => "World download",
        }
    }

    fn prefix(self) -> &'static str {
        match self {
            Reason::Manual => MANUAL_BACKUP_PREFIX,
            Reason::Scheduled => AUTO_BACKUP_PREFIX,
            Reason::BeforeRestore => BEFORE_RESTORE_PREFIX,
            Reason::BeforeInstall => BEFORE_INSTALL_PREFIX,
            Reason::Download => WORLD_DOWNLOAD_PREFIX,
        }
    }

    fn from_name(name: &str) -> Self {
        if name.starts_with(AUTO_BACKUP_PREFIX) {
            Reason::Scheduled
        } else if name.starts_with(BEFORE_RESTORE_PREFIX) {
            Reason::BeforeRestore
        } else if name.starts_with(BEFORE_INSTALL_PREFIX) {
            Reason::BeforeInstall
        } else if name.starts_with(WORLD_DOWNLOAD_PREFIX) {
            Reason::Download
        } else {
            Reason::Manual
        }
    }
}

/// Server details copied into every manifest. They are captured when the
/// backup starts, so a later version switch cannot rewrite history.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ArchiveContext {
    pub server_id: String,
    pub server_name: String,
    pub minecraft_version: String,
    pub loader: String,
}

/// The small JSON file written beside an archive.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub server_id: String,
    pub server_name: String,
    pub minecraft_version: String,
    pub loader: String,
    /// Local time with its UTC offset, for example `2026-12-14T18:05:00+01:00`.
    pub created: String,
    /// Size of the archive in bytes.
    pub size: u64,
    /// SHA-256 of the archive.
    pub sha256: String,
    pub reason: Reason,
}

/// One archive and the manifest written with it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Created {
    pub path: PathBuf,
    pub manifest: Manifest,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BackupInfo {
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
    pub created: String,
    pub reason: Reason,
    /// Empty for archives written before manifests existed.
    pub sha256: String,
}

/// One archive that retention removed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Removal {
    pub path: PathBuf,
}

/// Structured result of one automatic backup job. The cleanup failure is a
/// field, not a string that the app has to recognize later.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct BackupRunOutcome {
    pub removed: usize,
    pub cleanup_error: Option<String>,
}

/// Why retention could not remove an old archive. This is intentionally
/// distinct from a backup creation failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PruneFailure {
    pub detail: String,
}

impl std::fmt::Display for PruneFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.detail)
    }
}

impl std::error::Error for PruneFailure {}

/// Worlds restored from an archive, used for the completion message.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreReport {
    pub worlds: Vec<String>,
}

/// A finished restore and the before-restore archive made just before it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RestoreOutcome {
    pub report: RestoreReport,
    pub before: Option<Created>,
}

/// How many scheduled archives retention keeps. `days` keeps every archive
/// younger than that many days even when it is beyond `keep`; zero turns the
/// day window off. Manual and before-restore archives are never removed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Retention {
    pub keep: u32,
    pub days: u32,
}

impl Default for Retention {
    fn default() -> Self {
        Self { keep: 5, days: 0 }
    }
}

pub fn backups_dir(server_dir: &Path) -> PathBuf {
    server_dir.join("backups")
}

fn manifest_path(archive: &Path) -> PathBuf {
    let name = archive
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default();
    archive.with_file_name(format!("{name}{MANIFEST_SUFFIX}"))
}

/// Optional backup location outside a server folder, keyed by the stable
/// server id. Current builds keep archives inside `server_dir/backups`; this
/// helper covers archives written there by older builds or future external
/// storage. The id is restricted to a single safe path component so a hand-
/// edited config can never point deletion at an unrelated folder.
pub fn external_backups_dir(server_id: &str) -> Option<PathBuf> {
    if server_id.is_empty()
        || !server_id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
    {
        return None;
    }
    Some(crate::model::data_dir().join("backups").join(server_id))
}

fn extra_files() -> [&'static str; 6] {
    [
        "server.properties",
        "ops.json",
        "whitelist.json",
        "banned-players.json",
        "banned-ips.json",
        "eula.txt",
    ]
}

fn add_tree(
    zip: &mut zip::ZipWriter<File>,
    base: &Path,
    rel: &Path,
    opts: SimpleFileOptions,
) -> Result<()> {
    let full = base.join(rel);
    if full.is_file() {
        zip.start_file(rel.to_string_lossy().replace('\\', "/"), opts)?;
        let mut f =
            File::open(&full).with_context(|| format!("could not open {}", rel.display()))?;
        // Stream the file instead of loading a whole region file into memory.
        std::io::copy(&mut f, zip)?;
        return Ok(());
    }
    if full.is_dir() {
        let mut entries: Vec<_> = fs::read_dir(&full)?
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .collect();
        entries.sort();
        for entry in entries {
            if let Some(name) = entry.file_name() {
                // Minecraft keeps a byte-range lock on session.lock while it
                // runs. Windows rejects reads of that locked range, and the
                // file is only a session marker that the server recreates.
                if name == "session.lock" {
                    continue;
                }
                add_tree(zip, base, &rel.join(name), opts)?;
            }
        }
    }
    Ok(())
}

/// A short sentence for the failures the owner can act on. It is appended to
/// the error the archive writer produced.
fn io_advice(err: &anyhow::Error) -> &'static str {
    for cause in err.chain() {
        let Some(io) = cause.downcast_ref::<std::io::Error>() else {
            continue;
        };
        match io.raw_os_error() {
            // ENOSPC on Linux, ERROR_DISK_FULL on Windows.
            Some(28) | Some(112) => {
                return "There is no space left on the disk. Free some space and try again."
            }
            // ERROR_SHARING_VIOLATION and ERROR_LOCK_VIOLATION on Windows.
            Some(32) | Some(33) => {
                return "A file is in use by another program. Stop the server and try again."
            }
            _ if io.kind() == std::io::ErrorKind::PermissionDenied => {
                return "A file could not be read or written because the folder is locked or \
                        not writable. Stop the server and check the folder permissions."
            }
            _ => {}
        }
    }
    ""
}

fn archive_stamp() -> String {
    chrono::Local::now().format("%Y%m%d-%H%M%S").to_string()
}

fn unique_archive_path(dir: &Path, prefix: &str) -> PathBuf {
    let stamp = archive_stamp();
    let mut path = dir.join(format!("{prefix}{stamp}.zip"));
    let mut serial = 2;
    while path.exists() {
        path = dir.join(format!("{prefix}{stamp}-{serial}.zip"));
        serial += 1;
    }
    path
}

/// Zips the world folders and configuration files into `backups/` and writes
/// the manifest beside the archive.
pub fn create(
    server_dir: &Path,
    context: &ArchiveContext,
    level_name: &str,
    world_only: bool,
    reason: Reason,
) -> Result<Created> {
    let dir = backups_dir(server_dir);
    fs::create_dir_all(&dir).context("could not create backups folder")?;
    if reason == Reason::Download {
        // A previous download may have been cancelled before the browser sent
        // its finish request. Clear those temporary archives before making a
        // new snapshot so they never pile up or look like real backups.
        cleanup_world_downloads(server_dir);
    }

    let level = if level_name.trim().is_empty() {
        "world"
    } else {
        level_name.trim()
    };
    let before_install = reason == Reason::BeforeInstall;
    if !server_dir.join(level).is_dir() && !before_install {
        return Err(anyhow::anyhow!(
            "the world folder \"{level}\" does not exist yet - start the server once first"
        ));
    }
    let path = unique_archive_path(&dir, reason.prefix());
    let mut roots: Vec<String> = Vec::new();
    if server_dir.join(level).is_dir() {
        roots.push(level.to_string());
        for sibling in [format!("{level}_nether"), format!("{level}_the_end")] {
            if server_dir.join(&sibling).is_dir() {
                roots.push(sibling);
            }
        }
    }
    if before_install {
        for content in ["mods", "plugins", "config", "resourcepacks"] {
            if server_dir.join(content).is_dir() && !roots.iter().any(|root| root == content) {
                roots.push(content.to_string());
            }
        }
    }

    let result = (|| -> Result<()> {
        let file = File::create(&path).context("could not create the backup file")?;
        let mut zip = zip::ZipWriter::new(file);
        let opts =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        for root in &roots {
            add_tree(&mut zip, server_dir, Path::new(root), opts)?;
        }
        if !world_only {
            for name in extra_files() {
                if server_dir.join(name).is_file() {
                    add_tree(&mut zip, server_dir, Path::new(name), opts)?;
                }
            }
        }
        zip.finish().context("could not finish the backup")?;
        Ok(())
    })();
    if let Err(err) = result {
        // A half-written zip must never be offered as a restorable backup.
        let _ = fs::remove_file(&path);
        return Err(with_advice(err, "the archive could not be written"));
    }

    let size = fs::metadata(&path)
        .with_context(|| format!("could not read the size of {}", path.display()))?
        .len();
    let sha256 = sha256_file(&path)
        .with_context(|| format!("could not read {} to hash it", path.display()))?;
    let manifest = Manifest {
        server_id: context.server_id.clone(),
        server_name: context.server_name.clone(),
        minecraft_version: context.minecraft_version.clone(),
        loader: context.loader.clone(),
        created: chrono::Local::now().to_rfc3339(),
        size,
        sha256,
        reason,
    };
    if let Err(err) = write_manifest(&path, &manifest) {
        let _ = fs::remove_file(&path);
        return Err(err.context("the manifest could not be written, so the archive was removed"));
    }
    Ok(Created { path, manifest })
}

fn with_advice(err: anyhow::Error, what: &str) -> anyhow::Error {
    let advice = io_advice(&err);
    if advice.is_empty() {
        err.context(what.to_string())
    } else {
        err.context(format!("{what}. {advice}"))
    }
}

fn write_manifest(archive: &Path, manifest: &Manifest) -> Result<()> {
    let path = manifest_path(archive);
    let text = serde_json::to_string_pretty(manifest).context("could not encode the manifest")?;
    fs::write(&path, text).with_context(|| format!("could not write {}", path.display()))
}

fn sha256_file(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut digest = crate::minecraft::Sha256::new();
    let mut buffer = vec![0u8; SHA_BUFFER];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    Ok(digest.finish_hex())
}

/// Reads the manifest beside an archive. Older archives return `None`; the
/// caller then derives the reason and time from the file itself.
pub fn read_manifest(archive: &Path) -> Option<Manifest> {
    let text = fs::read_to_string(manifest_path(archive)).ok()?;
    serde_json::from_str(&text).ok()
}

fn display_time(manifest: Option<&Manifest>, path: &Path) -> String {
    if let Some(manifest) = manifest {
        if let Ok(time) = chrono::DateTime::parse_from_rfc3339(&manifest.created) {
            return time
                .with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M")
                .to_string();
        }
    }
    fs::metadata(path)
        .and_then(|meta| meta.modified())
        .map(|time| {
            let local: chrono::DateTime<chrono::Local> = time.into();
            local.format("%Y-%m-%d %H:%M").to_string()
        })
        .unwrap_or_else(|_| "-".to_string())
}

fn modified_unix(path: &Path) -> i64 {
    fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

/// The timestamp and same-second serial used for ordering and retention.
/// Plain filename order would put `...-2.zip` before `....zip` even though the
/// second archive is newer.
fn archive_key(name: &str) -> (String, u32) {
    let stem = name.strip_suffix(".zip").unwrap_or(name);
    let parts: Vec<&str> = stem.split('-').collect();
    for (index, pair) in parts.windows(2).enumerate() {
        let [date, time] = pair else {
            continue;
        };
        if date.len() == 8
            && date.chars().all(|ch| ch.is_ascii_digit())
            && time.len() == 6
            && time.chars().all(|ch| ch.is_ascii_digit())
        {
            let serial = parts
                .get(index + 2)
                .and_then(|part| part.parse().ok())
                .unwrap_or(1);
            return (format!("{date}-{time}"), serial);
        }
    }
    (stem.to_string(), 0)
}

fn migration_excluded(name: &str) -> bool {
    matches!(
        name,
        "backups"
            | "logs"
            | "cache"
            | "crash-reports"
            | "libraries"
            | "versions"
            | "server.jar.download"
    ) || name.starts_with(".crafthost")
        || name.ends_with(".download")
}

/// Full safety archive before changing a server's version or software. It
/// keeps worlds, plugins, mods, player data, resource packs and configuration
/// (including the old server jar) and excludes only disposable runtime caches.
pub fn create_migration(server_dir: &Path) -> Result<PathBuf> {
    let backups = backups_dir(server_dir);
    fs::create_dir_all(&backups).context("could not create backups folder")?;
    let path = unique_archive_path(&backups, "pre-migration-");

    let result = (|| -> Result<()> {
        let file = File::create(&path).context("could not create migration backup")?;
        let mut zip = zip::ZipWriter::new(file);
        let opts =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        let mut entries: Vec<_> = fs::read_dir(server_dir)
            .context("could not read the server folder")?
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .collect();
        entries.sort();
        for entry in entries {
            let Some(name) = entry.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if migration_excluded(name) {
                continue;
            }
            add_tree(&mut zip, server_dir, Path::new(name), opts)?;
        }
        zip.finish().context("could not finish migration backup")?;
        Ok(())
    })();
    if let Err(err) = result {
        let _ = fs::remove_file(&path);
        return Err(with_advice(err, "the safety archive could not be written"));
    }
    Ok(path)
}

/// Lists every archive in `backups/`, newest first, with its manifest details.
pub fn list(server_dir: &Path) -> Vec<BackupInfo> {
    list_archives(&backups_dir(server_dir))
}

/// Lists archives in one directory that already holds `.zip` backup files.
pub(crate) fn list_archives(dir: &Path) -> Vec<BackupInfo> {
    let mut out = Vec::new();
    let Ok(read) = fs::read_dir(dir) else {
        return out;
    };
    for entry in read.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("zip") {
            continue;
        }
        let meta = entry.metadata().ok();
        let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let manifest = read_manifest(&path);
        let reason = manifest
            .as_ref()
            .map(|manifest| manifest.reason)
            .unwrap_or_else(|| Reason::from_name(&name));
        if reason == Reason::Download {
            continue;
        }
        let sha256 = manifest
            .as_ref()
            .map(|manifest| manifest.sha256.clone())
            .unwrap_or_default();
        out.push(BackupInfo {
            created: display_time(manifest.as_ref(), &path),
            reason,
            name,
            path,
            size,
            sha256,
        });
    }
    out.sort_by_key(|backup| std::cmp::Reverse(archive_key(&backup.name)));
    out
}

/// Removes temporary world-download snapshots left behind by a cancelled
/// request. Real backups are never touched.
pub fn cleanup_world_downloads(server_dir: &Path) {
    let dir = backups_dir(server_dir);
    let Ok(read) = fs::read_dir(&dir) else {
        return;
    };
    for entry in read.flatten() {
        let path = entry.path();
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default();
        if name.starts_with(WORLD_DOWNLOAD_PREFIX) && name.ends_with(".zip") {
            let _ = delete(&path);
        }
    }
}

/// Deletes the archives the retention rule allows. Scheduled archives younger
/// than `days` (when set) and the newest `keep` are preserved. Manual,
/// pre-migration and before-restore archives are never candidates.
pub fn apply_retention(
    server_dir: &Path,
    rule: Retention,
    now: i64,
) -> std::result::Result<Vec<Removal>, PruneFailure> {
    let keep = rule.keep.max(1) as usize;
    let cutoff = (rule.days > 0).then(|| now - i64::from(rule.days) * 86_400);
    let scheduled: Vec<BackupInfo> = list(server_dir)
        .into_iter()
        .filter(|backup| backup.reason == Reason::Scheduled)
        .collect();
    let mut removed = Vec::new();
    for (index, backup) in scheduled.iter().enumerate() {
        if index < keep {
            continue;
        }
        if let Some(cutoff) = cutoff {
            if modified_unix(&backup.path) >= cutoff {
                continue;
            }
        }
        delete(&backup.path).map_err(|error| PruneFailure {
            detail: format!("could not remove old backup {}: {error:#}", backup.name),
        })?;
        removed.push(Removal {
            path: backup.path.clone(),
        });
    }
    Ok(removed)
}

/// Runs retention and writes one INFO line per removed archive to the app log.
pub fn apply_retention_logged(server_dir: &Path, rule: Retention, now: i64) -> BackupRunOutcome {
    match apply_retention(server_dir, rule, now) {
        Ok(removed) => {
            for removal in &removed {
                crate::applog::info(&format!(
                    "Backup retention: removed {}",
                    removal.path.display()
                ));
            }
            BackupRunOutcome {
                removed: removed.len(),
                cleanup_error: None,
            }
        }
        Err(error) => BackupRunOutcome {
            removed: 0,
            cleanup_error: Some(error.detail),
        },
    }
}

/// The top-level folder of an entry that marks a Minecraft world.
fn world_root(rel: &Path) -> Option<PathBuf> {
    let mut parts = rel.components();
    let std::path::Component::Normal(root) = parts.next()? else {
        return None;
    };
    let inside = parts.as_path();
    if inside == Path::new("level.dat")
        || inside.starts_with("region")
        || inside.starts_with("DIM-1")
        || inside.starts_with("DIM1")
    {
        Some(PathBuf::from(root))
    } else {
        None
    }
}

/// Restores a backup without progress reporting.
pub fn restore(server_dir: &Path, archive_path: &Path) -> Result<RestoreReport> {
    restore_with_progress(server_dir, archive_path, &mut |_, _| {})
}

/// Saves the current world as a before-restore archive, then restores the
/// chosen one. If the snapshot cannot be written, nothing is replaced.
pub fn restore_with_snapshot(
    server_dir: &Path,
    archive_path: &Path,
    context: &ArchiveContext,
    level_name: &str,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<RestoreOutcome> {
    let level = if level_name.trim().is_empty() {
        "world"
    } else {
        level_name.trim()
    };
    let before = if server_dir.join(level).is_dir() {
        progress(0.01, "Saving the current world");
        Some(
            create(server_dir, context, level, false, Reason::BeforeRestore).context(
                "restore stopped before any change: the current world could not be saved first",
            )?,
        )
    } else {
        None
    };
    progress(0.08, "Restoring the chosen backup");
    let report = {
        let mut mapped = |fraction: f32, message: &str| {
            progress(0.08 + 0.92 * fraction, message);
        };
        restore_with_progress(server_dir, archive_path, &mut mapped)?
    };
    Ok(RestoreOutcome { report, before })
}

/// Extracts a backup into the server folder, replacing the world files it contains.
///
/// The archive is unpacked into a staging folder first and its world folders are
/// swapped into place, so a corrupt archive leaves the current world untouched.
pub fn restore_with_progress(
    server_dir: &Path,
    archive_path: &Path,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<RestoreReport> {
    progress(0.02, "Reading archive");
    let file = File::open(archive_path).context("backup file could not be opened")?;
    let mut zip = zip::ZipArchive::new(file).context("backup is not a valid zip")?;

    // Replace the world folders, not only the files the archive contains: chunks
    // written after the backup must not survive a restore. Roots are collected
    // while unpacking, so the archive is read only once.
    let mut world_roots = BTreeSet::new();

    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let staging = server_dir.join(format!(".crafthost-restore-{stamp}"));
    let _staging_cleanup = RemoveDirOnDrop(staging.clone());
    fs::create_dir_all(&staging).context("could not create the restore staging folder")?;

    // Unpack everything first. Nothing in the server folder is touched until the
    // whole archive has been read.
    let total = zip.len().max(1);
    for i in 0..zip.len() {
        progress(
            0.04 + 0.58 * (i as f32 / total as f32),
            "Unpacking world files",
        );
        let mut entry = zip.by_index(i)?;
        let Some(rel) = entry.enclosed_name() else {
            continue;
        };
        if let Some(root) = world_root(&rel) {
            world_roots.insert(root);
        }
        let target = staging.join(&rel);
        if entry.is_dir() {
            fs::create_dir_all(&target)?;
        } else {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut out = File::create(&target)?;
            std::io::copy(&mut entry, &mut out)?;
        }
    }

    progress(0.64, "Swapping world folders");
    // Swap each world folder, keeping the previous copy until every swap worked.
    let old_root = server_dir.join(format!(".crafthost-restore-old-{stamp}"));
    let mut rename = |from: &Path, to: &Path| fs::rename(from, to);
    install_worlds(server_dir, &staging, &old_root, &world_roots, &mut rename)?;

    progress(0.86, "Copying configuration files");
    // Configuration files are copied only after the world is in place. If that
    // fails, the previous world is still in `old_root` for recovery.
    if let Err(err) = copy_extras(server_dir, &staging, &world_roots) {
        return Err(with_advice(
            err.context(format!(
                "the world folders were replaced, but configuration files could not be copied; \
                 the previous world is kept in {}",
                old_root.display()
            )),
            "the restore stopped halfway",
        ));
    }
    progress(0.98, "Finishing restore");
    let _ = fs::remove_dir_all(&old_root);
    let worlds = world_roots
        .iter()
        .map(|root| root.to_string_lossy().to_string())
        .collect();
    Ok(RestoreReport { worlds })
}

/// Puts the staged world folders in place. On failure every completed swap is
/// undone; a rollback failure is reported with where the old world remains.
fn install_worlds(
    server_dir: &Path,
    staging: &Path,
    old_root: &Path,
    world_roots: &BTreeSet<PathBuf>,
    rename: &mut dyn FnMut(&Path, &Path) -> std::io::Result<()>,
) -> Result<()> {
    let mut moved_old: Vec<PathBuf> = Vec::new();
    let mut installed: Vec<PathBuf> = Vec::new();
    let result = (|| -> Result<()> {
        for root in world_roots {
            let staged = staging.join(root);
            if !staged.is_dir() {
                continue;
            }
            let target = server_dir.join(root);
            if target.exists() {
                fs::create_dir_all(old_root)?;
                rename(&target, &old_root.join(root))
                    .with_context(|| format!("could not move {} aside", target.display()))?;
                moved_old.push(root.clone());
            }
            rename(&staged, &target)
                .with_context(|| format!("could not put {} in place", target.display()))?;
            installed.push(root.clone());
        }
        Ok(())
    })();
    let Err(err) = result else {
        return Ok(());
    };

    let mut rollback_errors: Vec<String> = Vec::new();
    for root in installed.iter().rev() {
        let target = server_dir.join(root);
        match fs::remove_dir_all(&target) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => rollback_errors.push(format!("could not remove {}: {e}", target.display())),
        }
    }
    for root in moved_old.iter().rev() {
        let from = old_root.join(root);
        let to = server_dir.join(root);
        if let Err(e) = fs::rename(&from, &to) {
            rollback_errors.push(format!("could not restore {}: {e}", to.display()));
        }
    }
    if rollback_errors.is_empty() {
        let _ = fs::remove_dir_all(old_root);
        // Say that the rollback succeeded: the caller otherwise only sees the
        // swap failure and cannot tell whether the previous world is still there.
        return Err(with_advice(
            err.context("the previous world was restored"),
            "the restore stopped halfway",
        ));
    }
    Err(with_advice(
        anyhow::anyhow!(
            "{err:#}; rollback also failed ({}); the previous world is in {}",
            rollback_errors.join("; "),
            old_root.display()
        ),
        "the restore stopped halfway",
    ))
}

fn copy_extras(server_dir: &Path, staging: &Path, world_roots: &BTreeSet<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(staging)? {
        let entry = entry?;
        let name = entry.file_name();
        if world_roots
            .iter()
            .any(|root| root.as_os_str() == name.as_os_str())
        {
            continue;
        }
        copy_tree(&entry.path(), &server_dir.join(name))?;
    }
    Ok(())
}

struct RemoveDirOnDrop(PathBuf);

impl Drop for RemoveDirOnDrop {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn copy_tree(src: &Path, dst: &Path) -> Result<()> {
    if src.is_file() {
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(src, dst)?;
    } else if src.is_dir() {
        fs::create_dir_all(dst)?;
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            copy_tree(&entry.path(), &dst.join(entry.file_name()))?;
        }
    }
    Ok(())
}

/// Deletes one archive and the manifest written beside it. Only a real `.zip`
/// file directly inside a `backups` folder (or an external `backups/<id>`
/// folder) is accepted, so a crafted RPC path cannot remove unrelated files.
pub fn delete(path: &Path) -> Result<()> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| anyhow::anyhow!("that backup path has no file name"))?;
    if !name.to_ascii_lowercase().ends_with(".zip") {
        return Err(anyhow::anyhow!(
            "{} is not a backup archive",
            path.display()
        ));
    }
    let parent = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("that backup path has no folder"))?;
    let canonical_parent = fs::canonicalize(parent)
        .with_context(|| format!("could not resolve the backup folder {}", parent.display()))?;
    let parent_name = canonical_parent
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let external_parent = canonical_parent
        .parent()
        .and_then(|grand| grand.file_name())
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case("backups"));
    if !parent_name.eq_ignore_ascii_case("backups") && !external_parent {
        return Err(anyhow::anyhow!(
            "That backup path is outside the backups folder."
        ));
    }
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("could not read the backup {}", path.display()))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(anyhow::anyhow!("{} is not a backup file", path.display()));
    }
    fs::remove_file(path)?;
    let manifest = manifest_path(path);
    match fs::remove_file(&manifest) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| {
            format!(
                "the archive was deleted, but {} remains",
                manifest.display()
            )
        }),
    }
}

pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// Writes a small file into a zip, used by tests.
#[cfg(test)]
fn zip_entry_bytes(archive: &Path, name: &str) -> Vec<u8> {
    let file = File::open(archive).unwrap();
    let mut zip = zip::ZipArchive::new(file).unwrap();
    let mut entry = zip.by_name(name).unwrap();
    let mut out = Vec::new();
    entry.read_to_end(&mut out).unwrap();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);

    impl std::ops::Deref for Scratch {
        type Target = std::path::Path;
        fn deref(&self) -> &Self::Target {
            &self.0
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn scratch(name: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("crafthost-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    fn context(id: &str) -> ArchiveContext {
        ArchiveContext {
            server_id: id.to_string(),
            server_name: "Backup Server".to_string(),
            minecraft_version: "1.21.8".to_string(),
            loader: "Paper".to_string(),
        }
    }

    fn sample_world(dir: &Path) {
        fs::create_dir_all(dir.join("world/region")).unwrap();
        fs::write(dir.join("world/level.dat"), b"original level").unwrap();
        fs::write(dir.join("world/region/r.0.0.mca"), b"region").unwrap();
        fs::write(dir.join("server.properties"), b"server-port=25565\n").unwrap();
    }

    #[test]
    fn backup_writes_an_archive_and_a_manifest_with_the_server_details() {
        let dir = scratch("backup-manifest");
        sample_world(&dir);

        let created = create(&dir, &context("server-a"), "world", true, Reason::Manual).unwrap();
        assert!(created.path.is_file());
        assert!(created
            .path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("backup-"));
        assert_eq!(
            zip_entry_bytes(&created.path, "world/level.dat"),
            b"original level"
        );
        assert_eq!(
            zip_entry_bytes(&created.path, "world/region/r.0.0.mca"),
            b"region"
        );

        let manifest = read_manifest(&created.path).expect("a manifest beside the archive");
        assert_eq!(manifest.server_id, "server-a");
        assert_eq!(manifest.server_name, "Backup Server");
        assert_eq!(manifest.minecraft_version, "1.21.8");
        assert_eq!(manifest.loader, "Paper");
        assert_eq!(manifest.reason, Reason::Manual);
        assert_eq!(manifest.size, fs::metadata(&created.path).unwrap().len());
        assert_eq!(manifest.sha256, sha256_file(&created.path).unwrap());
        assert_eq!(
            manifest_path(&created.path),
            created.path.with_file_name(format!(
                "{}{}",
                created.path.file_name().unwrap().to_string_lossy(),
                MANIFEST_SUFFIX
            ))
        );
        assert!(manifest.created.contains('T'), "{}", manifest.created);
        let text = fs::read_to_string(manifest_path(&created.path)).unwrap();
        assert!(
            text.contains("\"reason\": \"manual\""),
            "the manifest stores a stable reason: {text}"
        );

        let listed = list(&dir);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].reason, Reason::Manual);
        assert_eq!(listed[0].sha256, manifest.sha256);
        assert!(!listed[0].created.is_empty());
    }

    #[test]
    fn backup_skips_session_lock_so_a_running_world_can_be_read() {
        let dir = scratch("backup-session-lock");
        sample_world(&dir);
        fs::write(dir.join("world/session.lock"), b"locked").unwrap();
        let created = create(&dir, &context("server-a"), "world", true, Reason::Manual).unwrap();
        assert_eq!(
            zip_entry_bytes(&created.path, "world/level.dat"),
            b"original level"
        );
        let file = File::open(&created.path).unwrap();
        let mut zip = zip::ZipArchive::new(file).unwrap();
        assert!(
            zip.by_name("world/session.lock").is_err(),
            "session.lock must not be archived"
        );
    }

    #[test]
    fn retention_keeps_the_newest_and_the_day_window() {
        let dir = scratch("retention");
        sample_world(&dir);
        for _ in 0..3 {
            create(
                &dir,
                &context("retention"),
                "world",
                true,
                Reason::Scheduled,
            )
            .unwrap();
        }
        let manual = create(&dir, &context("retention"), "world", true, Reason::Manual).unwrap();
        let before = create(
            &dir,
            &context("retention"),
            "world",
            true,
            Reason::BeforeRestore,
        )
        .unwrap();
        let migration = backups_dir(&dir).join("pre-migration-20200101-000000.zip");
        fs::write(&migration, b"not parsed by retention").unwrap();

        // The day window protects the recent scheduled archives.
        let kept = apply_retention(
            &dir,
            Retention { keep: 1, days: 30 },
            chrono::Local::now().timestamp(),
        )
        .unwrap();
        assert!(kept.is_empty(), "recent archives are inside the day window");

        let removed = apply_retention(
            &dir,
            Retention { keep: 1, days: 0 },
            chrono::Local::now().timestamp(),
        )
        .unwrap();
        assert_eq!(removed.len(), 2, "only the newest scheduled archive stays");
        for removal in &removed {
            assert!(
                !removal.path.exists() && !manifest_path(&removal.path).exists(),
                "retention removes the archive and its manifest together"
            );
        }
        assert!(manual.path.is_file(), "a manual archive is never removed");
        assert!(
            before.path.is_file(),
            "a before-restore archive is never removed"
        );
        assert!(migration.is_file(), "a pre-migration archive is preserved");
        assert_eq!(
            list(&dir)
                .into_iter()
                .filter(|backup| backup.reason == Reason::Scheduled)
                .count(),
            1
        );

        // A zero keep count is clamped, never a mass deletion.
        apply_retention(&dir, Retention { keep: 0, days: 0 }, 0).unwrap();
        assert_eq!(
            list(&dir)
                .into_iter()
                .filter(|backup| backup.reason == Reason::Scheduled)
                .count(),
            1
        );
    }

    #[test]
    fn a_running_second_create_gets_its_own_name_and_manifest() {
        let dir = scratch("same-second");
        sample_world(&dir);
        let first = create(&dir, &context("same"), "world", true, Reason::Manual).unwrap();
        let second = create(&dir, &context("same"), "world", true, Reason::Manual).unwrap();
        assert_ne!(first.path, second.path);
        assert!(read_manifest(&second.path).is_some());
        assert_eq!(list(&dir).len(), 2);
    }

    #[test]
    fn list_orders_same_second_archives_newest_first() {
        let dir = scratch("same-second-order");
        let backups = backups_dir(&dir);
        fs::create_dir_all(&backups).unwrap();
        for name in [
            "auto-backup-20200101-000000.zip",
            "auto-backup-20200101-000000-2.zip",
            "auto-backup-20200101-000000-3.zip",
        ] {
            fs::write(backups.join(name), b"archive").unwrap();
        }
        let names: Vec<String> = list(&dir).into_iter().map(|backup| backup.name).collect();
        assert_eq!(
            names,
            vec![
                "auto-backup-20200101-000000-3.zip",
                "auto-backup-20200101-000000-2.zip",
                "auto-backup-20200101-000000.zip",
            ],
            "list order must agree with retention's newest-first serial order"
        );

        let removed = apply_retention(
            &dir,
            Retention { keep: 1, days: 0 },
            chrono::Local::now().timestamp(),
        )
        .unwrap();
        assert_eq!(removed.len(), 2);
        assert!(backups.join("auto-backup-20200101-000000-3.zip").is_file());
        assert!(!backups.join("auto-backup-20200101-000000-2.zip").exists());
    }

    #[test]
    fn prune_failure_is_reported_as_a_typed_outcome() {
        let dir = scratch("prune-failure");
        sample_world(&dir);
        let backups = backups_dir(&dir);
        fs::create_dir_all(&backups).unwrap();

        // A directory with an automatic archive name cannot be removed as a
        // file. It is old enough to be pruned after the fresh archive exists.
        let stuck = backups.join("auto-backup-20200101-000000.zip");
        fs::create_dir_all(&stuck).unwrap();
        create(&dir, &context("stuck"), "world", true, Reason::Scheduled).unwrap();
        let outcome = apply_retention_logged(
            &dir,
            Retention { keep: 1, days: 0 },
            chrono::Local::now().timestamp(),
        );
        assert_eq!(outcome.removed, 0);
        assert!(
            outcome.cleanup_error.is_some(),
            "cleanup failure must be a typed field, not a presentation string"
        );
        assert!(stuck.is_dir(), "the failed deletion should leave the path");

        let direct = apply_retention(&dir, Retention { keep: 1, days: 0 }, 0).unwrap_err();
        assert!(
            direct.detail.contains("could not remove old backup"),
            "retention exposes its own typed failure: {direct}"
        );
    }

    #[test]
    fn restore_keeps_a_before_restore_copy_to_undo() {
        let dir = scratch("restore-snapshot");
        sample_world(&dir);
        let archive = create(&dir, &context("undo"), "world", true, Reason::Manual).unwrap();
        fs::write(dir.join("world/level.dat"), b"new world").unwrap();
        fs::write(dir.join("world/region/r.9.9.mca"), b"new chunk").unwrap();

        let mut stages: Vec<(f32, String)> = Vec::new();
        let outcome = restore_with_snapshot(
            &dir,
            &archive.path,
            &context("undo"),
            "world",
            &mut |fraction, message| stages.push((fraction, message.to_string())),
        )
        .unwrap();
        assert_eq!(outcome.report.worlds, vec!["world"]);
        assert_eq!(
            fs::read(dir.join("world/level.dat")).unwrap(),
            b"original level"
        );
        assert!(
            !dir.join("world/region/r.9.9.mca").exists(),
            "a restore should replace the whole world folder"
        );
        let before = outcome.before.expect("the previous world is kept");
        assert_eq!(before.manifest.reason, Reason::BeforeRestore);
        assert!(before
            .path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("before-restore-"));
        assert!(
            stages
                .iter()
                .any(|(_, message)| message == "Saving the current world"),
            "the snapshot stage must be reported: {stages:?}"
        );

        // Undo once: the before-restore archive still holds the replaced world.
        let undone = restore_with_snapshot(
            &dir,
            &before.path,
            &context("undo"),
            "world",
            &mut |_, _| {},
        )
        .unwrap();
        assert_eq!(
            fs::read(dir.join("world/level.dat")).unwrap(),
            b"new world",
            "restoring the before-restore archive undoes the restore"
        );
        assert!(undone.before.is_some());
    }

    #[test]
    fn failed_restore_keeps_the_current_world() {
        use std::io::Write;

        let dir = scratch("restore-failure");
        sample_world(&dir);

        // Structurally valid, but `world/region` is a file while another entry
        // needs it to be a folder: extraction fails after the world was scanned.
        let archive = dir.join("broken.zip");
        {
            let file = File::create(&archive).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let opts = SimpleFileOptions::default();
            zip.start_file("world/level.dat", opts).unwrap();
            zip.write_all(b"backup world").unwrap();
            zip.start_file("world/region", opts).unwrap();
            zip.write_all(b"not a folder").unwrap();
            zip.start_file("world/region/r.9.9.mca", opts).unwrap();
            zip.write_all(b"cannot extract").unwrap();
            zip.finish().unwrap();
        }

        assert!(restore(&dir, &archive).is_err());
        assert_eq!(
            fs::read(dir.join("world/level.dat")).unwrap(),
            b"original level",
            "a failed restore must not destroy the current world"
        );
        assert_eq!(
            fs::read(dir.join("world/region/r.0.0.mca")).unwrap(),
            b"region"
        );
        assert!(
            fs::read_dir(&*dir).unwrap().all(|entry| !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".crafthost-restore")),
            "a failed restore must clean up its staging folders"
        );
    }

    #[test]
    fn config_copy_failure_keeps_the_old_world_for_recovery() {
        use std::io::Write;

        let dir = scratch("restore-config-failure");
        sample_world(&dir);
        // A directory where a config file should go makes the copy after the
        // swap fail, so the kept old world must be reported for recovery.
        fs::remove_file(dir.join("server.properties")).unwrap();
        fs::create_dir_all(dir.join("server.properties")).unwrap();

        let archive = dir.join("backup.zip");
        {
            let file = File::create(&archive).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let opts = SimpleFileOptions::default();
            zip.start_file("world/level.dat", opts).unwrap();
            zip.write_all(b"backup world").unwrap();
            zip.start_file("server.properties", opts).unwrap();
            zip.write_all(b"server-port=25566\n").unwrap();
            zip.finish().unwrap();
        }

        let err = restore(&dir, &archive).unwrap_err();
        let text = format!("{err:#}");
        assert!(
            text.contains("configuration files could not be copied"),
            "{text}"
        );
        assert!(text.contains("previous world is kept in"), "{text}");
        assert_eq!(
            fs::read(dir.join("world/level.dat")).unwrap(),
            b"backup world",
            "the worlds are already swapped when the config copy fails"
        );

        let old_root = fs::read_dir(&*dir)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .find(|path| {
                path.file_name()
                    .map(|name| {
                        name.to_string_lossy()
                            .starts_with(".crafthost-restore-old-")
                    })
                    .unwrap_or(false)
            })
            .expect("the previous world must be kept for recovery");
        assert_eq!(
            fs::read(old_root.join("world/level.dat")).unwrap(),
            b"original level"
        );
        assert!(
            text.contains(&old_root.display().to_string()),
            "the error must name the recovery folder: {text}"
        );
        assert!(
            fs::read_dir(&*dir).unwrap().all(|entry| {
                let name = entry.unwrap().file_name().to_string_lossy().to_string();
                !name.starts_with(".crafthost-restore-")
                    || name.starts_with(".crafthost-restore-old-")
            }),
            "the staging folder must be cleaned up"
        );
    }

    #[test]
    fn failed_rollback_reports_the_recovery_folder() {
        let dir = scratch("restore-rollback-failure");
        for world in ["world", "world_nether"] {
            fs::create_dir_all(dir.join(world).join("region")).unwrap();
            fs::write(dir.join(world).join("level.dat"), format!("old {world}")).unwrap();
        }
        let staging = dir.join("staging");
        for world in ["world", "world_nether"] {
            fs::create_dir_all(staging.join(world).join("region")).unwrap();
            fs::write(
                staging.join(world).join("level.dat"),
                format!("new {world}"),
            )
            .unwrap();
        }
        let old_root = dir.join("old");
        let roots: BTreeSet<PathBuf> = ["world", "world_nether"]
            .into_iter()
            .map(PathBuf::from)
            .collect();
        let mut calls = 0;
        let mut rename = |from: &Path, to: &Path| {
            calls += 1;
            if calls == 4 {
                // Destroy the kept old copy before rollback, so putting the
                // installed world back must fail and be reported.
                fs::remove_dir_all(old_root.join("world")).unwrap();
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "injected swap failure",
                ))
            } else {
                fs::rename(from, to)
            }
        };

        let err = install_worlds(&dir, &staging, &old_root, &roots, &mut rename).unwrap_err();
        let text = format!("{err:#}");
        assert!(text.contains("rollback also failed"), "{text}");
        assert!(text.contains("could not restore"), "{text}");
        assert!(
            text.contains(&old_root.display().to_string()),
            "the error must name the recovery folder: {text}"
        );
    }

    #[test]
    fn failed_world_swap_rolls_back() {
        let dir = scratch("restore-swap-failure");
        for world in ["world", "world_nether"] {
            fs::create_dir_all(dir.join(world).join("region")).unwrap();
            fs::write(dir.join(world).join("level.dat"), format!("old {world}")).unwrap();
        }
        let staging = dir.join("staging");
        for world in ["world", "world_nether"] {
            fs::create_dir_all(staging.join(world).join("region")).unwrap();
            fs::write(
                staging.join(world).join("level.dat"),
                format!("new {world}"),
            )
            .unwrap();
        }
        let old_root = dir.join("old");
        let roots: BTreeSet<PathBuf> = ["world", "world_nether"]
            .into_iter()
            .map(PathBuf::from)
            .collect();
        let mut calls = 0;
        let mut rename = |from: &Path, to: &Path| {
            calls += 1;
            // Fail while putting the second world in place, after the first one
            // was already swapped in.
            if calls == 4 {
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "injected swap failure",
                ))
            } else {
                fs::rename(from, to)
            }
        };

        let err = install_worlds(&dir, &staging, &old_root, &roots, &mut rename).unwrap_err();
        let text = format!("{err:#}");
        assert!(text.contains("could not put"), "{text}");
        assert!(
            text.contains("the previous world was restored"),
            "a successful rollback must be reported: {text}"
        );
        for world in ["world", "world_nether"] {
            let text = fs::read_to_string(dir.join(world).join("level.dat")).unwrap();
            assert!(
                text.starts_with("old "),
                "{world} should hold its previous contents after rollback, got {text:?}"
            );
        }
        assert!(
            !old_root.exists(),
            "a successful rollback should remove the old-copy folder"
        );
    }
}
