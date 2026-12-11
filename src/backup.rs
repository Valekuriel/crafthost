use std::collections::BTreeSet;
use std::fs::{self, File};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use zip::write::SimpleFileOptions;

/// Prefix used for archives created by the automatic backup schedule. Manual
/// backups deliberately use a different prefix so retention cannot delete them.
pub const AUTO_BACKUP_PREFIX: &str = "auto-backup-";
const AUTO_BACKUP_STEM: &str = "auto-backup";

/// Sort key for automatic archive names: timestamp first, then the collision
/// serial. Plain filename order would put `...-2.zip` before `....zip` even
/// though the serialized archive is newer.
fn automatic_key(name: &str) -> (String, u32) {
    let stem = name
        .strip_prefix(AUTO_BACKUP_PREFIX)
        .unwrap_or(name)
        .strip_suffix(".zip")
        .unwrap_or(name);
    let mut parts = stem.split('-');
    let timestamp = match (parts.next(), parts.next()) {
        (Some(date), Some(time)) => format!("{date}-{time}"),
        _ => stem.to_string(),
    };
    let serial = parts.next().and_then(|part| part.parse().ok()).unwrap_or(1);
    (timestamp, serial)
}

pub struct BackupInfo {
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
    pub created: String,
    /// Created by the automatic schedule, and therefore eligible for retention.
    pub automatic: bool,
}

/// Structured result of one automatic backup job. The cleanup failure is a
/// field, not a string that the app has to recognize later.
#[derive(Clone, Debug, Default)]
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
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RestoreReport {
    pub worlds: Vec<String>,
}

pub fn backups_dir(server_dir: &Path) -> PathBuf {
    server_dir.join("backups")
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
        let mut f = File::open(&full)?;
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
                add_tree(zip, base, &rel.join(name), opts)?;
            }
        }
    }
    Ok(())
}

/// Zips the world folders and configuration files into `backups/`.
pub fn create(server_dir: &Path, level_name: &str, world_only: bool) -> Result<PathBuf> {
    create_with_prefix(server_dir, level_name, world_only, "backup")
}

/// A scheduled backup. Its distinct prefix keeps it out of reach of manual
/// cleanup and lets retention identify exactly the archives it owns.
pub fn create_auto(server_dir: &Path, level_name: &str, world_only: bool) -> Result<PathBuf> {
    create_with_prefix(server_dir, level_name, world_only, AUTO_BACKUP_STEM)
}

fn create_with_prefix(
    server_dir: &Path,
    level_name: &str,
    world_only: bool,
    prefix: &str,
) -> Result<PathBuf> {
    let dir = backups_dir(server_dir);
    fs::create_dir_all(&dir).context("could not create backups folder")?;

    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let mut path = dir.join(format!("{prefix}-{stamp}.zip"));
    let mut serial = 2;
    while path.exists() {
        path = dir.join(format!("{prefix}-{stamp}-{serial}.zip"));
        serial += 1;
    }

    let level = if level_name.trim().is_empty() {
        "world"
    } else {
        level_name.trim()
    };
    if !server_dir.join(level).is_dir() {
        return Err(anyhow::anyhow!(
            "the world folder \"{level}\" does not exist yet — start the server once first"
        ));
    }
    let mut roots: Vec<String> = Vec::new();
    roots.push(level.to_string());
    for sibling in [format!("{level}_nether"), format!("{level}_the_end")] {
        if server_dir.join(&sibling).is_dir() {
            roots.push(sibling);
        }
    }

    let result = (|| -> Result<()> {
        let file = File::create(&path).context("could not create backup file")?;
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
        zip.finish().context("could not finish backup")?;
        Ok(())
    })();
    if let Err(err) = result {
        // A half-written zip must never be offered as a restorable backup.
        let _ = fs::remove_file(&path);
        return Err(err);
    }
    Ok(path)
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
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let mut path = backups.join(format!("pre-migration-{stamp}.zip"));
    let mut serial = 2;
    while path.exists() {
        path = backups.join(format!("pre-migration-{stamp}-{serial}.zip"));
        serial += 1;
    }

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
        return Err(err);
    }
    Ok(path)
}

pub fn list(server_dir: &Path) -> Vec<BackupInfo> {
    let dir = backups_dir(server_dir);
    let mut out = Vec::new();
    let Ok(read) = fs::read_dir(&dir) else {
        return out;
    };
    for entry in read.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("zip") {
            continue;
        }
        let meta = entry.metadata().ok();
        let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
        let created = meta
            .and_then(|m| m.modified().ok())
            .map(|t| {
                let dt: chrono::DateTime<chrono::Local> = t.into();
                dt.format("%Y-%m-%d %H:%M").to_string()
            })
            .unwrap_or_else(|| "-".to_string());
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        out.push(BackupInfo {
            automatic: name.starts_with(AUTO_BACKUP_PREFIX),
            name,
            path,
            size,
            created,
        });
    }
    out.sort_by(|a, b| {
        if a.automatic && b.automatic {
            automatic_key(&b.name).cmp(&automatic_key(&a.name))
        } else {
            // Automatic names sort before manual/pre-migration names, which is
            // also how retention groups them.
            b.name.cmp(&a.name)
        }
    });
    out
}

/// Deletes the oldest automatic archives beyond `keep`. Manual backups and
/// pre-migration archives cannot match the automatic prefix and are preserved.
pub fn prune_auto(
    server_dir: &Path,
    keep: usize,
) -> std::result::Result<Vec<PathBuf>, PruneFailure> {
    let keep = keep.max(1);
    let mut automatic: Vec<BackupInfo> = list(server_dir)
        .into_iter()
        .filter(|backup| backup.automatic)
        .collect();
    automatic.sort_by_key(|backup| std::cmp::Reverse(automatic_key(&backup.name)));
    let mut removed = Vec::new();
    for backup in automatic.into_iter().skip(keep) {
        fs::remove_file(&backup.path).map_err(|error| PruneFailure {
            detail: format!("could not remove old backup {}: {error}", backup.name),
        })?;
        removed.push(backup.path);
    }
    Ok(removed)
}

/// Runs retention for a freshly created automatic archive and keeps the
/// cleanup failure typed for the job result.
pub fn finish_auto_backup(dir: &Path, keep: usize) -> BackupRunOutcome {
    match prune_auto(dir, keep) {
        Ok(removed) => BackupRunOutcome {
            removed: removed.len(),
            cleanup_error: None,
        },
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
        return Err(err.context(format!(
            "worlds were restored, but configuration files could not be copied; the previous world is kept in {}",
            old_root.display()
        )));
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
        return Err(err.context("the previous world was restored"));
    }
    Err(anyhow::anyhow!(
        "{err:#}; rollback also failed ({}); the previous world is in {}",
        rollback_errors.join("; "),
        old_root.display()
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

pub fn delete(path: &Path) -> Result<()> {
    fs::remove_file(path)?;
    Ok(())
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

    #[test]
    fn backup_and_restore_world() {
        let dir = scratch("backup");
        fs::create_dir_all(dir.join("world/region")).unwrap();
        fs::write(dir.join("world/level.dat"), b"old world").unwrap();
        fs::write(dir.join("world/region/r.0.0.mca"), b"region").unwrap();
        fs::write(dir.join("server.properties"), b"server-port=25565\n").unwrap();

        let archive = create(&dir, "world", false).unwrap();
        assert!(archive.is_file());
        assert_eq!(list(&dir).len(), 1);

        fs::write(dir.join("world/level.dat"), b"new world").unwrap();
        fs::remove_file(dir.join("world/region/r.0.0.mca")).unwrap();
        fs::write(dir.join("world/region/r.9.9.mca"), b"new chunk").unwrap();

        let mut stages: Vec<(f32, String)> = Vec::new();
        let report = restore_with_progress(&dir, &archive, &mut |fraction, message| {
            stages.push((fraction, message.to_string()));
        })
        .unwrap();
        assert_eq!(report.worlds, vec!["world"]);
        assert!(
            stages
                .iter()
                .any(|(_, message)| message == "Swapping world folders"),
            "restore should report its stages: {stages:?}"
        );
        assert!(
            stages
                .last()
                .map(|(fraction, _)| *fraction > 0.9)
                .unwrap_or(false),
            "restore should finish near 100%: {stages:?}"
        );
        assert_eq!(fs::read(dir.join("world/level.dat")).unwrap(), b"old world");
        assert!(
            !dir.join("world/region/r.9.9.mca").exists(),
            "a restore should replace the world folder, not leave newer chunks behind"
        );
        assert_eq!(
            fs::read(dir.join("world/region/r.0.0.mca")).unwrap(),
            b"region"
        );

        delete(&archive).unwrap();
        assert!(list(&dir).is_empty());
    }

    #[test]
    fn automatic_backups_get_the_auto_prefix_and_prune_only_auto_archives() {
        let dir = scratch("automatic-backup-prune");
        fs::create_dir_all(dir.join("world/region")).unwrap();
        fs::write(dir.join("world/level.dat"), b"world").unwrap();

        let automatic = create_auto(&dir, "world", true).unwrap();
        assert!(
            automatic
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(AUTO_BACKUP_PREFIX),
            "automatic backups need their own prefix: {}",
            automatic.display()
        );
        let manual = create(&dir, "world", true).unwrap();
        let migration = dir.join("backups/pre-migration-20200101-000000.zip");
        fs::write(&migration, b"not parsed by retention").unwrap();

        // Add older automatic archives directly; retention only reads names.
        for stamp in ["20200101-000000", "20200102-000000", "20200103-000000"] {
            fs::write(
                backups_dir(&dir).join(format!("auto-backup-{stamp}.zip")),
                b"old",
            )
            .unwrap();
        }

        let removed = prune_auto(&dir, 2).unwrap();
        assert_eq!(removed.len(), 2, "the newest two automatic archives stay");
        assert!(
            automatic.is_file(),
            "retention must keep the newest archive"
        );
        assert!(
            manual.is_file(),
            "retention must never delete a manual backup"
        );
        assert!(
            migration.is_file(),
            "retention must never delete a pre-migration backup"
        );
        let automatic_left: Vec<String> = list(&dir)
            .into_iter()
            .filter(|backup| backup.automatic)
            .map(|backup| backup.name)
            .collect();
        assert_eq!(
            automatic_left.len(),
            2,
            "keep exactly the newest two: {automatic_left:?}"
        );

        // A zero value is clamped instead of deleting every archive.
        prune_auto(&dir, 0).unwrap();
        assert_eq!(
            list(&dir)
                .into_iter()
                .filter(|backup| backup.automatic)
                .count(),
            1,
            "retention always keeps at least the newest automatic backup"
        );
    }

    #[test]
    fn list_orders_same_second_archives_like_retention() {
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
        let names: Vec<String> = list(&dir)
            .into_iter()
            .filter(|backup| backup.automatic)
            .map(|backup| backup.name)
            .collect();
        assert_eq!(
            names,
            vec![
                "auto-backup-20200101-000000-3.zip",
                "auto-backup-20200101-000000-2.zip",
                "auto-backup-20200101-000000.zip",
            ],
            "list order must agree with retention's newest-first serial order"
        );

        let removed = prune_auto(&dir, 1).unwrap();
        assert_eq!(removed.len(), 2, "retention removes the same two oldest");
        assert!(
            backups.join("auto-backup-20200101-000000-3.zip").is_file(),
            "retention must keep the archive list's first row"
        );
        assert!(!backups.join("auto-backup-20200101-000000-2.zip").exists());
        assert!(!backups.join("auto-backup-20200101-000000.zip").exists());
    }

    #[test]
    fn prune_failure_is_reported_as_a_typed_outcome() {
        let dir = scratch("prune-failure");
        fs::create_dir_all(dir.join("world")).unwrap();
        fs::write(dir.join("world/level.dat"), b"world").unwrap();
        let backups = backups_dir(&dir);
        fs::create_dir_all(&backups).unwrap();

        // A directory with an automatic archive name cannot be removed as a
        // file. It is old enough to be pruned after the fresh archive exists.
        let stuck = backups.join("auto-backup-20200101-000000.zip");
        fs::create_dir_all(&stuck).unwrap();
        create_auto(&dir, "world", true).unwrap();
        let outcome = finish_auto_backup(&dir, 1);
        assert_eq!(outcome.removed, 0);
        assert!(
            outcome.cleanup_error.is_some(),
            "cleanup failure must be a typed field, not a presentation string"
        );
        assert!(stuck.is_dir(), "the failed deletion should leave the path");

        let direct = prune_auto(&dir, 1).unwrap_err();
        assert!(
            direct.detail.contains("could not remove old backup"),
            "retention exposes its own typed failure: {direct}"
        );
    }

    #[test]
    fn failed_restore_keeps_the_current_world() {
        use std::io::Write;

        let dir = scratch("restore-failure");
        fs::create_dir_all(dir.join("world/region")).unwrap();
        fs::write(dir.join("world/level.dat"), b"current world").unwrap();
        fs::write(dir.join("world/region/r.0.0.mca"), b"current chunk").unwrap();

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
            b"current world",
            "a failed restore must not destroy the current world"
        );
        assert_eq!(
            fs::read(dir.join("world/region/r.0.0.mca")).unwrap(),
            b"current chunk"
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
        fs::create_dir_all(dir.join("world/region")).unwrap();
        fs::write(dir.join("world/level.dat"), b"current world").unwrap();
        fs::write(dir.join("world/region/r.0.0.mca"), b"current chunk").unwrap();
        // A directory where a config file should go makes the copy after the
        // swap fail, so the kept old world must be reported for recovery.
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
            b"current world"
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
