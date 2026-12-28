//! Cleanup of Crafthost's own Java copies.
//!
//! The app deliberately keeps Java in two places: a shared download cache and
//! one runtime inside each server folder. Over time a cache entry can become
//! redundant and a server folder can keep a runtime its config no longer uses.
//! This module decides what is safe to remove. It never touches anything except
//! a verified `temurin-*` cache folder and a server's own `.crafthost-java`
//! folder.
//!
//! The safety rule is intentionally conservative: a copy is kept whenever a
//! server could use it. A copy is removed only when it is an unused shared
//! cache entry (except the one needed by the next new server) or a server
//! runtime that is both below the server's required Java major and explicitly
//! not the Java path its config uses.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::{java_runtime, loader, model};

const REPORT_FILE: &str = "java-cleanup.json";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CopyKind {
    ServerFolder,
    SharedCache,
}

impl CopyKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::ServerFolder => "server folder",
            Self::SharedCache => "shared cache",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CopyAction {
    Removed,
    Kept,
    Skipped,
}

impl CopyAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::Removed => "Removed",
            Self::Kept => "Kept",
            Self::Skipped => "Skipped",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CopyEntry {
    pub kind: CopyKind,
    pub path: PathBuf,
    pub major: Option<u32>,
    pub release: String,
    pub bytes: u64,
    /// Server names that own this copy. Empty for the shared cache.
    pub owners: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CopyResult {
    pub copy: CopyEntry,
    pub action: CopyAction,
    pub reason: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CleanupReport {
    pub app_version: String,
    pub ran_at: u64,
    pub automatic: bool,
    pub next_minecraft: Option<String>,
    pub next_java: Option<u32>,
    pub entries: Vec<CopyResult>,
    pub freed_bytes: u64,
    pub notes: Vec<String>,
}

impl CleanupReport {
    pub fn removed_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|entry| entry.action == CopyAction::Removed)
            .count()
    }

    pub fn kept_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|entry| entry.action == CopyAction::Kept)
            .count()
    }

    pub fn skipped_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|entry| entry.action == CopyAction::Skipped)
            .count()
    }

    pub fn total_bytes(&self) -> u64 {
        self.entries.iter().map(|entry| entry.copy.bytes).sum()
    }

    pub fn removed(&self) -> impl Iterator<Item = &CopyResult> {
        self.entries
            .iter()
            .filter(|entry| entry.action == CopyAction::Removed)
    }

    pub fn kept(&self) -> impl Iterator<Item = &CopyResult> {
        self.entries
            .iter()
            .filter(|entry| entry.action == CopyAction::Kept)
    }

    pub fn skipped(&self) -> impl Iterator<Item = &CopyResult> {
        self.entries
            .iter()
            .filter(|entry| entry.action == CopyAction::Skipped)
    }
}

/// The server facts cleanup needs. `running` is a snapshot taken on the UI
/// thread; starting a server is blocked while cleanup runs so the snapshot
/// cannot go stale in the dangerous direction.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CleanupServer {
    pub name: String,
    pub dir: PathBuf,
    pub java_path: String,
    pub minecraft_version: String,
    pub running: bool,
}

pub fn report_path() -> PathBuf {
    model::data_dir().join(REPORT_FILE)
}

pub fn load_report() -> Option<CleanupReport> {
    let text = fs::read_to_string(report_path()).ok()?;
    serde_json::from_str(&text).ok()
}

/// Forget a saved report whose cache notes no longer match the folders on disk,
/// for example after a later Java install filled the shared cache.
pub fn clear_report() {
    let _ = fs::remove_file(report_path());
}

pub fn save_report(report: &CleanupReport) -> Result<(), String> {
    let path = report_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
    }
    let text = serde_json::to_string_pretty(report)
        .map_err(|error| format!("could not encode the Java cleanup log: {error}"))?;
    fs::write(&path, text).map_err(|error| format!("{}: {error}", path.display()))
}

/// Run the cleanup against real folders. This function never returns an error
/// for a copy it cannot remove: that copy is reported as skipped and the rest
/// of the cleanup continues.
pub fn cleanup_at(
    servers: &[CleanupServer],
    cache_dir: &Path,
    next_minecraft: Option<&str>,
    next_java: Option<u32>,
) -> CleanupReport {
    let mut report = CleanupReport {
        app_version: crate::version::VERSION.to_string(),
        ran_at: now_secs(),
        automatic: false,
        next_minecraft: next_minecraft.map(str::to_string),
        next_java,
        entries: Vec::new(),
        freed_bytes: 0,
        notes: Vec::new(),
    };

    // Several configs can point at one folder. Group them so one runtime is
    // reported once and any owner can make it stay.
    let mut owners_by_root: BTreeMap<PathBuf, Vec<&CleanupServer>> = BTreeMap::new();
    for server in servers {
        let root = java_runtime::runtime_root(&server.dir);
        if root.is_dir() {
            owners_by_root.entry(root).or_default().push(server);
        }
    }

    let mut kept_builds: Vec<KeptBuild> = Vec::new();
    for (root, owners) in owners_by_root {
        let info = java_runtime::inspect(&root, None);
        let bytes = java_runtime::disk_bytes(&root);
        let entry = CopyEntry {
            kind: CopyKind::ServerFolder,
            path: root.clone(),
            major: info.as_ref().map(|info| info.manifest.major),
            release: info
                .as_ref()
                .map(|info| info.manifest.release.clone())
                .unwrap_or_default(),
            bytes,
            owners: owners.iter().map(|owner| owner.name.clone()).collect(),
        };
        let owner_names = join_names(&owners);

        let Some(info) = info else {
            report.entries.push(CopyResult {
                copy: entry,
                action: CopyAction::Kept,
                reason: "unverified server runtime; kept because its contents cannot be checked"
                    .to_string(),
            });
            continue;
        };

        let decision = server_decision(&root, &owners, servers, info.manifest.major);
        match decision {
            ServerDecision::Keep(reason) => {
                report.entries.push(CopyResult {
                    copy: entry,
                    action: CopyAction::Kept,
                    reason,
                });
                kept_builds.push(KeptBuild {
                    owner: owner_names,
                    major: info.manifest.major,
                    release: info.manifest.release,
                    tree_sha256: info.manifest.tree_sha256,
                });
            }
            ServerDecision::Remove(reason) => {
                let removal = remove_copy(&root, bytes);
                match removal {
                    Removal::Removed => {
                        report.freed_bytes += bytes;
                        report.entries.push(CopyResult {
                            copy: entry,
                            action: CopyAction::Removed,
                            reason,
                        });
                    }
                    Removal::Skipped { reason, freed } => {
                        report.freed_bytes += freed;
                        report.entries.push(CopyResult {
                            copy: entry,
                            action: CopyAction::Skipped,
                            reason,
                        });
                    }
                }
            }
        }
    }

    let cache_roots = cache_entries(cache_dir);
    if cache_roots.is_empty() {
        report
            .notes
            .push("The shared Java download cache is empty.".to_string());
    }
    for root in cache_roots {
        let major_from_name = cache_major(&root);
        let info = major_from_name.and_then(|major| java_runtime::inspect(&root, Some(major)));
        let bytes = java_runtime::disk_bytes(&root);
        let entry = CopyEntry {
            kind: CopyKind::SharedCache,
            path: root.clone(),
            major: info
                .as_ref()
                .map(|info| info.manifest.major)
                .or(major_from_name),
            release: info
                .as_ref()
                .map(|info| info.manifest.release.clone())
                .unwrap_or_default(),
            bytes,
            owners: Vec::new(),
        };

        let Some(info) = info else {
            report.entries.push(CopyResult {
                copy: entry,
                action: CopyAction::Kept,
                reason: "unverified shared cache; kept because its contents cannot be checked"
                    .to_string(),
            });
            continue;
        };

        if servers
            .iter()
            .any(|server| path_points_into(&server.java_path, &root))
        {
            report.entries.push(CopyResult {
                copy: entry,
                action: CopyAction::Kept,
                reason: "a server config points at this shared cache".to_string(),
            });
            continue;
        }

        let decision = if next_java.is_none() {
            CacheDecision::Keep(
                "the next new server's Java is unknown; kept all shared cache entries".to_string(),
            )
        } else if next_java == Some(info.manifest.major) {
            CacheDecision::Keep(format!(
                "kept for the next new server (Minecraft {}); it needs Java {}, so no new download",
                next_minecraft.unwrap_or("latest"),
                info.manifest.major
            ))
        } else if let Some(kept) = kept_builds.iter().find(|kept| {
            kept.major == info.manifest.major
                && kept.release == info.manifest.release
                && kept
                    .tree_sha256
                    .eq_ignore_ascii_case(&info.manifest.tree_sha256)
        }) {
            CacheDecision::Remove(format!(
                "duplicate of the Java {} copy in {}",
                kept.major, kept.owner
            ))
        } else {
            CacheDecision::Remove(
                "no server points at this cache, and it is not the next new server's Java"
                    .to_string(),
            )
        };

        match decision {
            CacheDecision::Keep(reason) => report.entries.push(CopyResult {
                copy: entry,
                action: CopyAction::Kept,
                reason,
            }),
            CacheDecision::Remove(reason) => match remove_copy(&root, bytes) {
                Removal::Removed => {
                    report.freed_bytes += bytes;
                    report.entries.push(CopyResult {
                        copy: entry,
                        action: CopyAction::Removed,
                        reason,
                    });
                }
                Removal::Skipped { reason, freed } => {
                    report.freed_bytes += freed;
                    report.entries.push(CopyResult {
                        copy: entry,
                        action: CopyAction::Skipped,
                        reason,
                    });
                }
            },
        }
    }

    match (next_java, next_minecraft) {
        (Some(major), Some(version)) => report.notes.push(format!(
            "Kept the shared Java {major} cache when present: the next new Minecraft {version} server needs Java {major}, so it does not download Java again."
        )),
        (Some(major), None) => report.notes.push(format!(
            "Kept the shared Java {major} cache when present for the next new server."
        )),
        (None, _) => report.notes.push(
            "The next new server's Minecraft version is unknown, so every shared cache entry was kept."
                .to_string(),
        ),
    }

    if report.removed_count() == 0 && report.skipped_count() == 0 {
        report.notes.push("Nothing was removed.".to_string());
    } else if report.removed_count() == 0 {
        report.notes.push(format!(
            "Nothing was removed; {} cop{} could not be removed.",
            report.skipped_count(),
            if report.skipped_count() == 1 {
                "y"
            } else {
                "ies"
            }
        ));
    } else {
        report.notes.push(format!(
            "Removed {} cop{} and freed {}.",
            report.removed_count(),
            if report.removed_count() == 1 {
                "y"
            } else {
                "ies"
            },
            human_bytes(report.freed_bytes)
        ));
    }

    report
}

struct KeptBuild {
    owner: String,
    major: u32,
    release: String,
    tree_sha256: String,
}

enum ServerDecision {
    Keep(String),
    Remove(String),
}

fn server_decision(
    root: &Path,
    owners: &[&CleanupServer],
    servers: &[CleanupServer],
    major: u32,
) -> ServerDecision {
    for server in servers {
        if server.running && path_points_into(&server.java_path, root) {
            return ServerDecision::Keep(format!("a running server ({}) uses it", server.name));
        }
    }
    for owner in owners {
        if owner.running {
            return ServerDecision::Keep(format!("a running server ({}) uses it", owner.name));
        }
    }
    // A config can point into this folder even when the folder is not that
    // server's own directory (for example after a folder was renamed). The
    // config is the authority, so check every server, not only the owners.
    for server in servers {
        if path_points_into(&server.java_path, root) {
            return ServerDecision::Keep(format!("the config for {} points at it", server.name));
        }
    }
    for owner in owners {
        if owner.java_path.trim().is_empty() {
            return ServerDecision::Keep(format!(
                "{} uses it automatically because no other Java path is set",
                owner.name
            ));
        }
    }

    let mut below_required: Option<(String, u32)> = None;
    for owner in owners {
        let required = required_java(owner);
        if required.is_some_and(|required| major >= required) {
            return ServerDecision::Keep(format!(
                "safe fallback for {} because the configured Java is outside this folder",
                owner.name
            ));
        }
        if let Some(required) = required {
            below_required = Some((owner.name.clone(), required));
        }
    }
    if let Some((name, required)) = below_required {
        ServerDecision::Remove(format!(
            "not used: Java {major} is below the Java {required} the config of {name} needs, and its Java path points elsewhere"
        ))
    } else {
        ServerDecision::Keep(
            "kept because the server's required Java version cannot be checked".to_string(),
        )
    }
}

enum CacheDecision {
    Keep(String),
    Remove(String),
}

enum Removal {
    Removed,
    Skipped { reason: String, freed: u64 },
}

fn remove_copy(root: &Path, bytes: u64) -> Removal {
    if let Some(locked) = first_locked_file(root) {
        return Removal::Skipped {
            reason: format!(
                "skipped: a file is locked ({})",
                locked.strip_prefix(root).unwrap_or(&locked).display()
            ),
            freed: 0,
        };
    }
    match fs::remove_dir_all(root) {
        Ok(()) => {
            if root.exists() {
                Removal::Skipped {
                    reason: "skipped: the copy is still present after removal".to_string(),
                    freed: 0,
                }
            } else {
                Removal::Removed
            }
        }
        Err(error) => {
            // A copy can be partly removed before a lock is hit. Report an
            // honest amount if that happened, but never call the copy removed.
            let remaining = java_runtime::disk_bytes(root);
            let freed = bytes.saturating_sub(remaining);
            let suffix = if freed > 0 {
                format!("; {} was freed before the error", human_bytes(freed))
            } else {
                String::new()
            };
            Removal::Skipped {
                reason: format!("skipped: could not remove the copy ({error}{suffix})"),
                freed,
            }
        }
    }
}

fn first_locked_file(root: &Path) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let mut files = Vec::new();
        collect_all_files(root, &mut files);
        for file in files {
            // FILE_SHARE_* = 0 asks for exclusive access. A file another
            // process keeps open without delete sharing fails this check, so
            // the copy is skipped before anything is deleted.
            match fs::OpenOptions::new().read(true).share_mode(0).open(&file) {
                Ok(_) => {}
                Err(error) => {
                    let code = error.raw_os_error();
                    if matches!(code, Some(5) | Some(32) | Some(33)) {
                        return Some(file);
                    }
                }
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = root;
    }
    None
}

#[cfg(windows)]
fn collect_all_files(root: &Path, out: &mut Vec<PathBuf>) {
    let Ok(read) = fs::read_dir(root) else {
        return;
    };
    for entry in read.flatten() {
        let path = entry.path();
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => collect_all_files(&path, out),
            Ok(kind) if kind.is_file() => out.push(path),
            _ => {}
        }
    }
}

fn cache_entries(cache_dir: &Path) -> Vec<PathBuf> {
    let Ok(read) = fs::read_dir(cache_dir) else {
        return Vec::new();
    };
    let mut roots: Vec<PathBuf> = read
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.is_dir() && cache_major(&path).is_some() {
                Some(path)
            } else {
                None
            }
        })
        .collect();
    roots.sort_by_key(|root| cache_major(root).unwrap_or(0));
    roots
}

fn cache_major(root: &Path) -> Option<u32> {
    root.file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix("temurin-"))
        .and_then(|major| major.parse::<u32>().ok())
}

fn path_points_into(configured: &str, root: &Path) -> bool {
    let configured = configured.trim();
    if configured.is_empty() {
        return false;
    }
    Path::new(configured).starts_with(root)
}

fn required_java(server: &CleanupServer) -> Option<u32> {
    let version = server.minecraft_version.trim();
    if version.is_empty() {
        None
    } else {
        Some(loader::required_java_for_game(version))
    }
}

fn join_names(owners: &[&CleanupServer]) -> String {
    let mut names: Vec<&str> = owners.iter().map(|owner| owner.name.as_str()).collect();
    names.sort_unstable();
    names.dedup();
    names.join(", ")
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

pub fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else if value >= 10.0 {
        format!("{value:.0} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct Temp(PathBuf);

    impl Temp {
        fn new(label: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let root = std::env::temp_dir().join(format!(
                "crafthost-java-cleanup-{label}-{}-{nanos}",
                std::process::id()
            ));
            fs::create_dir_all(root.join("java")).unwrap();
            Self(root)
        }

        fn path(&self, part: &str) -> PathBuf {
            self.0.join(part)
        }

        fn cache(&self) -> PathBuf {
            self.0.join("java")
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn make_runtime(root: &Path, major: u32, release: &str, payload: &str) {
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::write(root.join("bin").join(java_exe()), payload).unwrap();
        fs::write(
            root.join("release"),
            format!("JAVA_VERSION=\"{release}\"\n"),
        )
        .unwrap();
        java_runtime::write_manifest(root, major, release, "test", None, None).unwrap();
    }

    fn java_exe() -> &'static str {
        if cfg!(windows) {
            "java.exe"
        } else {
            "java"
        }
    }

    fn server(name: &str, dir: PathBuf, version: &str, java_path: String) -> CleanupServer {
        CleanupServer {
            name: name.to_string(),
            dir,
            java_path,
            minecraft_version: version.to_string(),
            running: false,
        }
    }

    fn action_on(report: &CleanupReport, path: &Path) -> Option<CopyAction> {
        report
            .entries
            .iter()
            .find(|entry| entry.copy.path == path)
            .map(|entry| entry.action)
    }

    fn reason_on(report: &CleanupReport, path: &Path) -> String {
        report
            .entries
            .iter()
            .find(|entry| entry.copy.path == path)
            .map(|entry| entry.reason.clone())
            .unwrap_or_default()
    }

    #[test]
    fn two_servers_keep_same_java_and_unused_cache_is_removed() {
        let temp = Temp::new("same-java");
        let alpha = temp.path("servers/alpha");
        let beta = temp.path("servers/beta");
        make_runtime(
            &alpha.join(".crafthost-java"),
            21,
            "21.0.5+11",
            "same-java-21",
        );
        make_runtime(
            &beta.join(".crafthost-java"),
            21,
            "21.0.5+11",
            "same-java-21",
        );
        let cache21 = temp.path("java/temurin-21");
        let cache17 = temp.path("java/temurin-17");
        let cache25 = temp.path("java/temurin-25");
        make_runtime(&cache21, 21, "21.0.5+11", "same-java-21");
        make_runtime(&cache17, 17, "17.0.13+11", "unused-java-17");
        make_runtime(&cache25, 25, "25.0.1+8", "next-java-25");
        let expected_freed =
            java_runtime::disk_bytes(&cache21) + java_runtime::disk_bytes(&cache17);

        let beta_java = beta
            .join(".crafthost-java")
            .join("bin")
            .join(java_exe())
            .to_string_lossy()
            .to_string();
        let servers = vec![
            server("Alpha", alpha.clone(), "1.21.4", String::new()),
            server("Beta", beta.clone(), "1.21.4", beta_java),
        ];
        let report = cleanup_at(&servers, &temp.cache(), Some("26.3"), Some(25));

        assert_eq!(
            action_on(&report, &alpha.join(".crafthost-java")),
            Some(CopyAction::Kept)
        );
        assert_eq!(
            action_on(&report, &beta.join(".crafthost-java")),
            Some(CopyAction::Kept)
        );
        assert_eq!(action_on(&report, &cache21), Some(CopyAction::Removed));
        assert_eq!(action_on(&report, &cache17), Some(CopyAction::Removed));
        assert_eq!(action_on(&report, &cache25), Some(CopyAction::Kept));
        assert!(reason_on(&report, &cache25).contains("next new server"));
        assert!(reason_on(&report, &alpha.join(".crafthost-java")).contains("automatically"));
        assert!(reason_on(&report, &beta.join(".crafthost-java")).contains("points at it"));
        assert!(!cache21.exists());
        assert!(!cache17.exists());
        assert!(cache25.exists());
        assert!(alpha.join(".crafthost-java").exists());
        assert!(beta.join(".crafthost-java").exists());
        assert_eq!(report.removed_count(), 2);
        assert_eq!(report.kept_count(), 3);
        assert_eq!(report.freed_bytes, expected_freed);
        assert_eq!(report.skipped_count(), 0);
    }

    #[test]
    fn server_on_another_major_keeps_its_own_copy() {
        let temp = Temp::new("another-major");
        let alpha = temp.path("servers/alpha");
        let beta = temp.path("servers/beta");
        make_runtime(&alpha.join(".crafthost-java"), 21, "21.0.5+11", "java-21");
        make_runtime(&beta.join(".crafthost-java"), 17, "17.0.13+11", "java-17");
        let cache17 = temp.path("java/temurin-17");
        make_runtime(&cache17, 17, "17.0.13+11", "java-17");

        let servers = vec![
            server("Alpha", alpha.clone(), "1.21.4", String::new()),
            server("Beta", beta.clone(), "1.20.1", String::new()),
        ];
        let report = cleanup_at(&servers, &temp.cache(), Some("26.3"), Some(25));

        assert_eq!(
            action_on(&report, &alpha.join(".crafthost-java")),
            Some(CopyAction::Kept)
        );
        assert_eq!(
            action_on(&report, &beta.join(".crafthost-java")),
            Some(CopyAction::Kept)
        );
        assert_eq!(action_on(&report, &cache17), Some(CopyAction::Removed));
        assert!(!cache17.exists());
        assert!(beta.join(".crafthost-java").exists());
    }

    #[test]
    fn empty_cache_keeps_server_copy_and_reports_nothing_removed() {
        let temp = Temp::new("empty-cache");
        let alpha = temp.path("servers/alpha");
        make_runtime(&alpha.join(".crafthost-java"), 21, "21.0.5+11", "java-21");
        let servers = vec![server("Alpha", alpha.clone(), "1.21.4", String::new())];
        let report = cleanup_at(&servers, &temp.cache(), Some("26.3"), Some(25));

        assert_eq!(report.removed_count(), 0);
        assert_eq!(
            action_on(&report, &alpha.join(".crafthost-java")),
            Some(CopyAction::Kept)
        );
        assert!(report
            .notes
            .iter()
            .any(|note| note.contains("Nothing was removed")));
        assert!(report
            .notes
            .iter()
            .any(|note| note.contains("shared Java download cache is empty")));
        assert!(alpha.join(".crafthost-java").exists());
        assert_eq!(report.freed_bytes, 0);
    }

    #[cfg(windows)]
    #[test]
    fn locked_cache_file_is_skipped_while_other_cache_entries_are_removed() {
        use std::fs::OpenOptions;
        use std::os::windows::fs::OpenOptionsExt;

        let temp = Temp::new("locked");
        let alpha = temp.path("servers/alpha");
        make_runtime(&alpha.join(".crafthost-java"), 21, "21.0.5+11", "java-21");
        let cache17 = temp.path("java/temurin-17");
        let cache8 = temp.path("java/temurin-8");
        make_runtime(&cache17, 17, "17.0.13+11", "locked-java-17");
        make_runtime(&cache8, 8, "1.8.0_442", "unused-java-8");
        let lock_path = cache17.join("bin").join(java_exe());
        let _lock = OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&lock_path)
            .unwrap();

        let servers = vec![server("Alpha", alpha.clone(), "1.21.4", String::new())];
        let report = cleanup_at(&servers, &temp.cache(), Some("26.3"), Some(25));

        assert_eq!(action_on(&report, &cache17), Some(CopyAction::Skipped));
        assert!(reason_on(&report, &cache17).contains("locked"));
        assert_eq!(action_on(&report, &cache8), Some(CopyAction::Removed));
        assert_eq!(
            action_on(&report, &alpha.join(".crafthost-java")),
            Some(CopyAction::Kept)
        );
        assert!(cache17.exists());
        assert!(lock_path.exists());
        assert!(!cache8.exists());
        assert_eq!(report.removed_count(), 1);
        assert_eq!(report.skipped_count(), 1);
    }

    #[test]
    fn second_run_finds_nothing_to_remove() {
        let temp = Temp::new("second-run");
        let alpha = temp.path("servers/alpha");
        make_runtime(&alpha.join(".crafthost-java"), 21, "21.0.5+11", "java-21");
        let cache17 = temp.path("java/temurin-17");
        let cache25 = temp.path("java/temurin-25");
        make_runtime(&cache17, 17, "17.0.13+11", "java-17");
        make_runtime(&cache25, 25, "25.0.1+8", "java-25");
        let servers = vec![server("Alpha", alpha.clone(), "1.21.4", String::new())];

        let first = cleanup_at(&servers, &temp.cache(), Some("26.3"), Some(25));
        assert_eq!(action_on(&first, &cache17), Some(CopyAction::Removed));
        assert_eq!(action_on(&first, &cache25), Some(CopyAction::Kept));

        let second = cleanup_at(&servers, &temp.cache(), Some("26.3"), Some(25));
        assert_eq!(second.removed_count(), 0);
        assert_eq!(second.skipped_count(), 0);
        assert_eq!(second.freed_bytes, 0);
        assert!(second
            .notes
            .iter()
            .any(|note| note.contains("Nothing was removed")));
        assert_eq!(
            action_on(&second, &alpha.join(".crafthost-java")),
            Some(CopyAction::Kept)
        );
        assert_eq!(action_on(&second, &cache25), Some(CopyAction::Kept));
    }

    #[test]
    fn a_copy_pointed_at_by_another_servers_config_is_kept() {
        let temp = Temp::new("cross-pointer");
        let alpha = temp.path("servers/alpha");
        let beta = temp.path("servers/beta");
        fs::create_dir_all(&alpha).unwrap();
        make_runtime(&beta.join(".crafthost-java"), 17, "17.0.13+11", "java-17");
        let beta_java = beta
            .join(".crafthost-java")
            .join("bin")
            .join(java_exe())
            .to_string_lossy()
            .to_string();
        let cache8 = temp.path("java/temurin-8");
        make_runtime(&cache8, 8, "1.8.0_442", "java-8");

        let servers = vec![
            server("Alpha", alpha, "1.20.5", beta_java),
            server(
                "Beta",
                beta.clone(),
                "1.20.5",
                "C:/Java25/bin/java.exe".to_string(),
            ),
        ];
        let report = cleanup_at(&servers, &temp.cache(), Some("26.3"), Some(25));

        assert_eq!(
            action_on(&report, &beta.join(".crafthost-java")),
            Some(CopyAction::Kept)
        );
        assert!(reason_on(&report, &beta.join(".crafthost-java")).contains("Alpha"));
        assert!(beta.join(".crafthost-java").exists());
        assert_eq!(action_on(&report, &cache8), Some(CopyAction::Removed));
        assert!(!cache8.exists());
    }

    #[test]
    fn below_required_server_copy_is_removed_but_running_copy_is_kept() {
        let temp = Temp::new("server-copy");
        let stopped = temp.path("servers/stopped");
        let running = temp.path("servers/running");
        make_runtime(
            &stopped.join(".crafthost-java"),
            17,
            "17.0.13+11",
            "java-17",
        );
        make_runtime(
            &running.join(".crafthost-java"),
            17,
            "17.0.13+11",
            "java-17",
        );
        let cache25 = temp.path("java/temurin-25");
        make_runtime(&cache25, 25, "25.0.1+8", "java-25");

        let stopped_server = server(
            "Stopped",
            stopped.clone(),
            "1.20.5",
            "C:/Java21/bin/java.exe".to_string(),
        );
        let mut running_server = server(
            "Running",
            running.clone(),
            "1.20.5",
            "C:/Java21/bin/java.exe".to_string(),
        );
        running_server.running = true;
        let servers = vec![stopped_server, running_server];
        let report = cleanup_at(&servers, &temp.cache(), Some("26.3"), Some(25));

        assert_eq!(
            action_on(&report, &stopped.join(".crafthost-java")),
            Some(CopyAction::Removed)
        );
        assert_eq!(
            action_on(&report, &running.join(".crafthost-java")),
            Some(CopyAction::Kept)
        );
        assert!(reason_on(&report, &running.join(".crafthost-java")).contains("running server"));
        assert!(!stopped.join(".crafthost-java").exists());
        assert!(running.join(".crafthost-java").exists());
        assert_eq!(action_on(&report, &cache25), Some(CopyAction::Kept));
    }

    #[test]
    fn report_serializes_the_visible_log() {
        let report = CleanupReport {
            app_version: crate::version::VERSION.to_string(),
            ran_at: 1,
            automatic: true,
            next_minecraft: Some("26.3".to_string()),
            next_java: Some(25),
            entries: Vec::new(),
            freed_bytes: 12,
            notes: vec!["Nothing was removed.".to_string()],
        };
        let text = serde_json::to_string(&report).unwrap();
        let decoded: CleanupReport = serde_json::from_str(&text).unwrap();
        assert_eq!(decoded.app_version, report.app_version);
        assert_eq!(decoded.freed_bytes, 12);
    }
}
