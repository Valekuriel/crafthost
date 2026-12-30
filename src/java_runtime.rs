//! Per-server Java runtimes.
//!
//! Crafthost's rule is simple: a server must run on a Java installation that lives
//! inside its own folder.  There is deliberately no system-Java discovery in
//! this module: `JAVA_HOME`, `PATH` and Program Files are never consulted.
//!
//! Downloading is the last resort.  A server first reuses a verified runtime
//! from another server created by Crafthost (a byte-for-byte copy inside the
//! target folder), then a runtime previously downloaded into the app's shared
//! cache, and only then asks Adoptium for a fresh JDK.  The shared cache exists
//! only so a major release is downloaded once; it is copied into the server
//! before the server is started.
//!
//! Every managed runtime has a `.crafthost-java.json` manifest.  It records the
//! Java major, the SHA-256 of `java.exe`, a deterministic tree digest of all
//! runtime files, the download archive checksum when known and where the copy
//! came from.  A runtime is only offered for reuse after that digest has been
//! checked.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::minecraft::{self, JavaInstall};
use crate::model::{self, ServerConfig};

pub const RUNTIME_DIR: &str = ".crafthost-java";
const MANIFEST_FILE: &str = ".crafthost-java.json";
const MANIFEST_SCHEMA: u32 = 1;

fn exe_name() -> &'static str {
    crate::platform::java::executable_name()
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RuntimeManifest {
    pub schema: u32,
    pub major: u32,
    /// The vendor release string, kept for the Settings detail view. The
    /// `major` field is authoritative because a vendor string such as
    /// `1.8.0_482` cannot be parsed by a naive first-component split.
    pub release: String,
    pub java_sha256: String,
    pub tree_sha256: String,
    pub disk_bytes: u64,
    /// `server folder`, `reused from <server>`, `shared cache` or
    /// `downloaded from Adoptium`.
    pub origin: String,
    pub source_server: Option<String>,
    pub archive_sha256: Option<String>,
    pub installed_at: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RuntimeInfo {
    pub root: PathBuf,
    pub java: PathBuf,
    pub manifest: RuntimeManifest,
}

impl RuntimeInfo {
    pub fn origin_label(&self) -> String {
        match &self.manifest.source_server {
            Some(server) if server == "shared cache" => {
                format!("{} {server}", self.manifest.origin)
            }
            Some(server) => format!("{} ({server})", self.manifest.origin),
            None => self.manifest.origin.clone(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Prepared {
    /// A runtime already valid inside this server's folder.
    Ready(RuntimeInfo),
    /// The runtime was copied into the server folder from the source described
    /// by `info.manifest.origin`.
    Prepared(RuntimeInfo),
    /// No verified runtime exists yet. The caller should download a JDK into
    /// the shared cache and call [`install_after_download`].
    Missing { major: u32 },
}

/// The shared Java download cache in the platform app data folder.
pub fn shared_cache_dir() -> PathBuf {
    model::java_cache_dir()
}

pub fn shared_runtime_root(major: u32) -> PathBuf {
    shared_cache_dir().join(format!("temurin-{major}"))
}

pub fn runtime_root(server_dir: &Path) -> PathBuf {
    server_dir.join(RUNTIME_DIR)
}

pub fn manifest_path(root: &Path) -> PathBuf {
    root.join(MANIFEST_FILE)
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = fs::File::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(minecraft::sha256_hex(&bytes))
}

fn collect_files(root: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let read = fs::read_dir(root).map_err(|error| format!("{}: {error}", root.display()))?;
    for entry in read {
        let entry = entry.map_err(|error| format!("{}: {error}", root.display()))?;
        let path = entry.path();
        let name = entry.file_name();
        if name == MANIFEST_FILE {
            continue;
        }
        let file_type = entry
            .file_type()
            .map_err(|error| format!("{}: {error}", path.display()))?;
        if file_type.is_dir() {
            collect_files(&path, out)?;
        } else if file_type.is_file() {
            out.push(path);
        } else if file_type.is_symlink() {
            // A Linux JDK can contain links (for example a relative JDK root
            // or a tool alias). Hash the link itself and recreate it on copy;
            // following it would make the digest depend on a target outside
            // the runtime.
            #[cfg(unix)]
            out.push(path);
        }
    }
    Ok(())
}

fn relative_display(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .components()
        .map(|component| match component {
            Component::Normal(value) => value.to_string_lossy().into_owned(),
            _ => String::new(),
        })
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("/")
}

/// Deterministic digest of every file in the runtime except the manifest.
///
/// Hashing the concatenation of all file bytes would require holding a large
/// JDK in memory. This hashes a sorted listing of per-file SHA-256 values,
/// sizes and relative paths instead; it detects a changed, missing or added
/// file while keeping memory bounded to one file at a time.
pub fn tree_sha256(root: &Path) -> Result<String, String> {
    let mut files = Vec::new();
    collect_files(root, &mut files)?;
    files.sort_by_key(|path| relative_display(root, path));
    let mut line = String::new();
    for path in files {
        let relative = relative_display(root, &path);
        let metadata =
            fs::symlink_metadata(&path).map_err(|error| format!("{}: {error}", path.display()))?;
        if metadata.file_type().is_symlink() {
            let target =
                fs::read_link(&path).map_err(|error| format!("{}: {error}", path.display()))?;
            line.push_str(&format!(
                "SYMLINK  {relative}  {}\n",
                target.to_string_lossy()
            ));
            continue;
        }
        let size = metadata.len();
        let digest = sha256_file(&path)?;
        line.push_str(&format!("{digest}  {size}  {relative}\n"));
    }
    Ok(minecraft::sha256_hex(line.as_bytes()))
}

fn find_java(root: &Path) -> Option<PathBuf> {
    let direct = root.join("bin").join(exe_name());
    if direct.is_file() {
        return Some(direct);
    }
    let entries = fs::read_dir(root).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        for candidate in [
            path.join("bin").join(exe_name()),
            path.join("Contents")
                .join("Home")
                .join("bin")
                .join(exe_name()),
            path.join("jre").join("bin").join(exe_name()),
        ] {
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

pub fn disk_bytes(root: &Path) -> u64 {
    let mut files = Vec::new();
    if collect_files(root, &mut files).is_err() {
        return 0;
    }
    files
        .into_iter()
        .filter_map(|path| fs::symlink_metadata(path).ok().map(|meta| meta.len()))
        .sum()
}

fn read_manifest(root: &Path) -> Option<RuntimeManifest> {
    let text = fs::read_to_string(manifest_path(root)).ok()?;
    serde_json::from_str(&text).ok()
}

/// Load a runtime without re-hashing its whole tree. This is used for display
/// and for the fast path where the runtime is already inside the server folder.
/// Any operation that copies the runtime calls [`verify`] first.
pub fn inspect(root: &Path, expected_major: Option<u32>) -> Option<RuntimeInfo> {
    let manifest = read_manifest(root)?;
    if manifest.schema != MANIFEST_SCHEMA {
        return None;
    }
    if expected_major.is_some_and(|major| major != manifest.major) {
        return None;
    }
    let java = find_java(root)?;
    Some(RuntimeInfo {
        root: root.to_path_buf(),
        java,
        manifest,
    })
}

/// Check the manifest and the executable hash. This is the fast path for a
/// runtime already placed in a server folder and for selecting a copy source;
/// the complete tree is still hashed once while a copy is made.
pub fn verify_quick(root: &Path, expected_major: Option<u32>) -> Result<RuntimeInfo, String> {
    let info = inspect(root, expected_major)
        .ok_or_else(|| format!("no valid runtime manifest in {}", root.display()))?;
    let java_digest = sha256_file(&info.java)?;
    if !java_digest.eq_ignore_ascii_case(&info.manifest.java_sha256) {
        return Err(format!(
            "Java executable checksum mismatch in {}: expected {}, found {java_digest}",
            root.display(),
            info.manifest.java_sha256
        ));
    }
    Ok(info)
}

/// Fully verify a runtime: executable hash and every file in the tree. Used by
/// tests/diagnostics; a copy uses [`tree_sha256`] after it has been placed.
pub fn verify(root: &Path, expected_major: Option<u32>) -> Result<RuntimeInfo, String> {
    let info = verify_quick(root, expected_major)?;
    let tree_digest = tree_sha256(root)?;
    if !tree_digest.eq_ignore_ascii_case(&info.manifest.tree_sha256) {
        return Err(format!(
            "Java runtime checksum mismatch in {}: expected {}, found {tree_digest}",
            root.display(),
            info.manifest.tree_sha256
        ));
    }
    Ok(info)
}

/// Write (or replace) the manifest for a runtime root. Used by the downloader
/// after a verified archive has been unpacked and by the copy path after the
/// target tree has been verified.
pub fn write_manifest(
    root: &Path,
    major: u32,
    release: &str,
    origin: &str,
    source_server: Option<String>,
    archive_sha256: Option<String>,
) -> Result<RuntimeManifest, String> {
    let java = find_java(root).ok_or_else(|| {
        format!(
            "the Java runtime at {} has no {} executable",
            root.display(),
            exe_name()
        )
    })?;
    let java_sha256 = sha256_file(&java)?;
    let tree_sha256 = tree_sha256(root)?;
    write_manifest_parts(
        root,
        major,
        release,
        origin,
        source_server,
        archive_sha256,
        java_sha256,
        tree_sha256,
    )
}

#[allow(clippy::too_many_arguments)]
fn write_manifest_parts(
    root: &Path,
    major: u32,
    release: &str,
    origin: &str,
    source_server: Option<String>,
    archive_sha256: Option<String>,
    java_sha256: String,
    tree_sha256: String,
) -> Result<RuntimeManifest, String> {
    let manifest = RuntimeManifest {
        schema: MANIFEST_SCHEMA,
        major,
        release: release.to_string(),
        java_sha256,
        tree_sha256,
        disk_bytes: disk_bytes(root),
        origin: origin.to_string(),
        source_server,
        archive_sha256,
        installed_at: now_secs(),
    };
    let text = serde_json::to_string_pretty(&manifest)
        .map_err(|error| format!("could not encode the Java runtime manifest: {error}"))?;
    fs::write(manifest_path(root), text)
        .map_err(|error| format!("{}: {error}", manifest_path(root).display()))?;
    Ok(manifest)
}

/// An unverified cache folder left by an older Crafthost version. It is never
/// reused as a runtime and is shown only so the user can reclaim its bytes.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UnverifiedCache {
    pub major: u32,
    pub disk_bytes: u64,
}

pub fn shared_unverified() -> Vec<UnverifiedCache> {
    let mut entries = Vec::new();
    let Ok(read) = fs::read_dir(shared_cache_dir()) else {
        return entries;
    };
    for entry in read.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(major) = name
            .strip_prefix("temurin-")
            .and_then(|major| major.parse::<u32>().ok())
        else {
            continue;
        };
        let root = entry.path();
        if root.is_dir() && inspect(&root, Some(major)).is_none() {
            entries.push(UnverifiedCache {
                major,
                disk_bytes: disk_bytes(&root),
            });
        }
    }
    entries.sort_by_key(|entry| entry.major);
    entries
}

fn cleanup_staging(server_dir: &Path) {
    let Ok(read) = fs::read_dir(server_dir) else {
        return;
    };
    for entry in read.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(".crafthost-java.incoming-") || name.starts_with(".crafthost-java.old-")
        {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

fn copy_file(
    source: &Path,
    target: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32, &str),
    copied: &mut u64,
    total: u64,
) -> Result<(), String> {
    if cancel.load(Ordering::SeqCst) {
        return Err("Java runtime copy was cancelled".to_string());
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
    }
    // A byte-for-byte copy gives every server folder its own, independently
    // removable runtime and makes the Settings disk figure exact. Reuse saves
    // the download, not local disk. The tree is verified after copying.
    let mut input =
        fs::File::open(source).map_err(|error| format!("{}: {error}", source.display()))?;
    let mut output =
        fs::File::create(target).map_err(|error| format!("{}: {error}", target.display()))?;
    let mut buffer = [0u8; 256 * 1024];
    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err("Java runtime copy was cancelled".to_string());
        }
        let read = input
            .read(&mut buffer)
            .map_err(|error| format!("{}: {error}", source.display()))?;
        if read == 0 {
            break;
        }
        use std::io::Write;
        output
            .write_all(&buffer[..read])
            .map_err(|error| format!("{}: {error}", target.display()))?;
        *copied += read as u64;
        if total > 0 {
            progress(
                (*copied as f32 / total as f32).clamp(0.0, 0.98),
                "Copying the verified Java runtime into this server folder",
            );
        }
    }
    // Windows does not use the Unix execute bit, but macOS/Linux do. A
    // byte-for-byte copy must preserve the source mode or the copied bin/java
    // would verify but fail to launch.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(source)
            .map_err(|error| format!("{}: {error}", source.display()))?
            .permissions()
            .mode();
        fs::set_permissions(target, fs::Permissions::from_mode(mode))
            .map_err(|error| format!("{}: {error}", target.display()))?;
    }
    Ok(())
}

fn copy_tree(
    source: &Path,
    target: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<u64, String> {
    let mut files = Vec::new();
    collect_files(source, &mut files)?;
    files.sort_by_key(|path| relative_display(source, path));
    let total: u64 = files
        .iter()
        .filter_map(|path| fs::symlink_metadata(path).ok().map(|meta| meta.len()))
        .sum();
    let mut copied = 0;
    for path in files {
        if cancel.load(Ordering::SeqCst) {
            return Err("Java runtime copy was cancelled".to_string());
        }
        let relative = path
            .strip_prefix(source)
            .map_err(|_| format!("{} is outside {}", path.display(), source.display()))?;
        let destination = target.join(relative);
        let metadata =
            fs::symlink_metadata(&path).map_err(|error| format!("{}: {error}", path.display()))?;
        if metadata.file_type().is_symlink() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::symlink;
                if let Some(parent) = destination.parent() {
                    fs::create_dir_all(parent)
                        .map_err(|error| format!("{}: {error}", parent.display()))?;
                }
                let link =
                    fs::read_link(&path).map_err(|error| format!("{}: {error}", path.display()))?;
                symlink(&link, &destination).map_err(|error| {
                    format!("could not create {}: {error}", destination.display())
                })?;
                copied += metadata.len();
            }
            continue;
        }
        copy_file(&path, &destination, cancel, progress, &mut copied, total)?;
    }
    Ok(copied)
}

fn install_copy(
    server: &ServerConfig,
    source: &RuntimeInfo,
    origin: &str,
    source_server: Option<String>,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<RuntimeInfo, String> {
    if cancel.load(Ordering::SeqCst) {
        return Err("Java runtime copy was cancelled".to_string());
    }
    let root = runtime_root(&server.dir);
    cleanup_staging(&server.dir);
    let id = format!(
        "{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_millis())
            .unwrap_or(0)
    );
    let staging = server.dir.join(format!(".crafthost-java.incoming-{id}"));
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging).map_err(|error| format!("{}: {error}", staging.display()))?;

    let result = (|| {
        progress(
            0.02,
            "Copying the verified Java runtime into this server folder",
        );
        copy_tree(&source.root, &staging, cancel, progress)?;
        if cancel.load(Ordering::SeqCst) {
            return Err("Java runtime copy was cancelled".to_string());
        }
        progress(0.94, "Verifying the copied Java runtime");
        let copied_tree = tree_sha256(&staging)?;
        if !copied_tree.eq_ignore_ascii_case(&source.manifest.tree_sha256) {
            return Err(format!(
                "copied Java runtime checksum mismatch: expected {}, found {copied_tree}",
                source.manifest.tree_sha256
            ));
        }
        let java = find_java(&staging)
            .ok_or_else(|| "the copied Java runtime has no executable".to_string())?;
        let java_sha256 = sha256_file(&java)?;
        let manifest = write_manifest_parts(
            &staging,
            source.manifest.major,
            &source.manifest.release,
            origin,
            source_server,
            source.manifest.archive_sha256.clone(),
            java_sha256,
            copied_tree,
        )?;
        // The manifest is excluded from tree hashing, so the copy is still the
        // same bytes as the verified source. Move the old runtime aside only
        // after the new one is completely ready.
        let backup = server.dir.join(format!(".crafthost-java.old-{id}"));
        let had_old = root.exists();
        if had_old {
            fs::rename(&root, &backup)
                .map_err(|error| format!("could not replace {}: {error}", root.display()))?;
        }
        if let Err(error) = fs::rename(&staging, &root) {
            if had_old {
                let _ = fs::rename(&backup, &root);
            }
            return Err(format!("could not install {}: {error}", root.display()));
        }
        if had_old {
            let _ = fs::remove_dir_all(&backup);
        }
        progress(
            0.99,
            "Java runtime verified and placed in the server folder",
        );
        Ok(RuntimeInfo {
            root: root.clone(),
            java: find_java(&root)
                .ok_or_else(|| "the copied runtime has no java executable".to_string())?,
            manifest,
        })
    })();

    if result.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    result
}

fn other_server_source(
    target: &ServerConfig,
    servers: &[ServerConfig],
    major: u32,
) -> Option<(RuntimeInfo, String)> {
    let mut seen = HashSet::new();
    for server in servers {
        if server.id == target.id || server.dir == target.dir {
            continue;
        }
        let root = runtime_root(&server.dir);
        if !seen.insert(root.clone()) {
            continue;
        }
        // The target tree is hashed after the copy. Checking the source's
        // executable here avoids a full extra pass over hundreds of MB while
        // still refusing an obviously damaged runtime.
        let Ok(info) = verify_quick(&root, Some(major)) else {
            continue;
        };
        return Some((info, server.name.clone()));
    }
    None
}

fn shared_source_at(cache: &Path, major: u32) -> Option<RuntimeInfo> {
    let root = cache.join(format!("temurin-{major}"));
    if !root.is_dir() {
        return None;
    }
    // Only a runtime with Crafthost's hash-pinned manifest may be reused. An
    // old pre-manifest JRE/JDK directory is not adopted: it is not proven to be
    // the JDK the downloader would have installed (and may not even be a JDK).
    verify_quick(&root, Some(major)).ok()
}

fn shared_source(major: u32) -> Option<RuntimeInfo> {
    shared_source_at(&shared_cache_dir(), major)
}

/// Resolve a runtime for `server`, without touching the network.
///
/// Order: this server's folder, then another server's verified folder, then the
/// shared download cache. A source is copied into `server.dir` and verified
/// again before it is returned, so the running process always uses the server
/// folder copy.
pub fn prepare_for_server(
    server: &ServerConfig,
    servers: &[ServerConfig],
    major: u32,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<Prepared, String> {
    prepare_for_server_at(
        server,
        servers,
        major,
        &shared_cache_dir(),
        cancel,
        progress,
    )
}

/// Testable form with an explicit shared cache. Production always passes
/// [`shared_cache_dir`]; tests must never inspect the developer's real cache.
pub(crate) fn prepare_for_server_at(
    server: &ServerConfig,
    servers: &[ServerConfig],
    major: u32,
    shared_cache: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<Prepared, String> {
    let root = runtime_root(&server.dir);
    if let Ok(info) = verify(&root, Some(major)) {
        progress(1.0, "Using the Java runtime in this server folder");
        return Ok(Prepared::Ready(info));
    }
    if let Some((source, name)) = other_server_source(server, servers, major) {
        progress(
            0.01,
            &format!("Reusing Java {major} from {}; no download needed", name),
        );
        match install_copy(server, &source, "reused from", Some(name), cancel, progress) {
            Ok(info) => return Ok(Prepared::Prepared(info)),
            Err(error) if error.contains("checksum mismatch") => {
                // The other server's runtime no longer matches its manifest.
                // Leave that server alone and keep looking; the shared cache
                // may still have a good copy, otherwise the caller downloads.
                progress(
                    0.02,
                    "The runtime in another server folder no longer verifies; trying the shared cache",
                );
            }
            Err(error) => return Err(error),
        }
    }
    if let Some(source) = shared_source_at(shared_cache, major) {
        progress(
            0.01,
            &format!("Reusing Java {major} from the Crafthost download cache"),
        );
        match install_copy(
            server,
            &source,
            "reused from",
            Some("shared cache".to_string()),
            cancel,
            progress,
        ) {
            Ok(info) => return Ok(Prepared::Prepared(info)),
            Err(error) if error.contains("checksum mismatch") => {
                // This cache is managed by Crafthost, so a corrupt copy is safe
                // to discard. Returning Missing makes the caller fetch it once
                // again instead of failing the install forever.
                progress(
                    0.03,
                    "The shared Java cache no longer verifies; downloading it again",
                );
                let _ = fs::remove_dir_all(shared_cache.join(format!("temurin-{major}")));
                return Ok(Prepared::Missing { major });
            }
            Err(error) => return Err(error),
        }
    }
    Ok(Prepared::Missing { major })
}

/// Copy a freshly downloaded shared runtime into one server folder.
pub fn install_after_download(
    server: &ServerConfig,
    major: u32,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<RuntimeInfo, String> {
    let source = shared_source(major).ok_or_else(|| {
        format!("the Java {major} download completed but its shared cache is not valid")
    })?;
    install_copy(
        server,
        &source,
        crate::platform::java::managed_origin(),
        None,
        cancel,
        progress,
    )
}

/// Download or reuse the one shared copy for a major. The returned executable
/// is inside the shared cache; call [`install_after_download`] to place a copy
/// in a server. Existing verified caches are returned without any HTTP request.
pub fn ensure_shared_java(
    major: u32,
    api_base: &str,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<PathBuf, String> {
    let shared = shared_runtime_root(major);
    if inspect(&shared, Some(major)).is_some() {
        // A cache hit is reused only after the full tree matches its manifest.
        // A corrupt managed cache is discarded and fetched again instead of
        // being copied into servers. An unmanifested legacy directory is left
        // alone here: Settings shows it as unverified and the download replaces
        // it atomically.
        match verify(&shared, Some(major)) {
            Ok(info) => {
                progress(1.0, &format!("Java {major} is already in the shared cache"));
                return Ok(info.java);
            }
            Err(_) => {
                let _ = fs::remove_dir_all(&shared);
            }
        }
    }
    let java = minecraft::install_java_from(major, api_base, cancel, progress)
        .map_err(|error| format!("{error:#}"))?;
    // `install_java_from` writes the cache manifest with the exact Adoptium
    // release, archive SHA-256 and tree digest. Do not overwrite it here: a
    // copied runtime would otherwise lose its provenance and re-hash values.
    Ok(java)
}

/// All runtimes Crafthost can offer in the UI: verified per-server folders first
/// (deduplicated by path) and the shared cache last. The shared cache is not a
/// launch location; the start path always copies it into the target server.
pub fn scan_available(servers: &[ServerConfig]) -> Vec<JavaInstall> {
    let mut paths = Vec::new();
    let mut seen = HashSet::new();
    for server in servers {
        let root = runtime_root(&server.dir);
        let Some(info) = inspect(&root, None) else {
            continue;
        };
        if !seen.insert(info.java.clone()) {
            continue;
        }
        paths.push(JavaInstall {
            path: info.java.to_string_lossy().into_owned(),
            version: Some(info.manifest.major.to_string()),
        });
    }
    if let Ok(read) = fs::read_dir(shared_cache_dir()) {
        for entry in read.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(major) = name
                .strip_prefix("temurin-")
                .and_then(|major| major.parse::<u32>().ok())
            else {
                continue;
            };
            let root = entry.path();
            let Some(info) = inspect(&root, Some(major)) else {
                continue;
            };
            if !seen.insert(info.java.clone()) {
                continue;
            }
            paths.push(JavaInstall {
                path: info.java.to_string_lossy().into_owned(),
                version: Some(major.to_string()),
            });
        }
    }
    paths.sort_by_key(|install| std::cmp::Reverse(install.major().unwrap_or(0)));
    paths
}

pub fn server_runtime(server: &ServerConfig) -> Option<RuntimeInfo> {
    inspect(&runtime_root(&server.dir), None)
}

/// Every server-folder runtime, for the Settings disk-usage summary. These are
/// distinct folders; none of them is a system or app-wide installation.
pub fn all_server_runtimes(servers: &[ServerConfig]) -> Vec<(String, RuntimeInfo)> {
    let mut runtimes = Vec::new();
    let mut seen = HashSet::new();
    for server in servers {
        let Some(info) = server_runtime(server) else {
            continue;
        };
        if seen.insert(info.root.clone()) {
            runtimes.push((server.name.clone(), info));
        }
    }
    runtimes
}

/// One runtime that really exists on disk, with the servers that use it. A
/// server-folder runtime is used by its server; a shared cache entry is a copy
/// source and is unused until a start copies it into a server.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RuntimeEntry {
    pub info: RuntimeInfo,
    pub users: Vec<String>,
    pub shared: bool,
}

impl RuntimeEntry {
    pub fn major(&self) -> u32 {
        self.info.manifest.major
    }

    pub fn disk_bytes(&self) -> u64 {
        disk_bytes(&self.info.root)
    }

    pub fn display_path(&self) -> String {
        self.info.root.display().to_string()
    }
}

/// Every usable Java runtime the app can point at: verified server-folder
/// runtimes (deduplicated by folder, with every server that uses them) and the
/// shared download caches. A runtime with no users can be removed; a runtime
/// with users must not be.
pub fn runtime_inventory(servers: &[ServerConfig]) -> Vec<RuntimeEntry> {
    let mut entries: Vec<RuntimeEntry> = Vec::new();
    let mut by_root: HashMap<PathBuf, usize> = HashMap::new();
    for server in servers {
        let Some(info) = server_runtime(server) else {
            continue;
        };
        if let Some(index) = by_root.get(&info.root).copied() {
            if !entries[index].users.contains(&server.name) {
                entries[index].users.push(server.name.clone());
            }
        } else {
            by_root.insert(info.root.clone(), entries.len());
            entries.push(RuntimeEntry {
                info,
                users: vec![server.name.clone()],
                shared: false,
            });
        }
    }
    for info in shared_runtimes() {
        entries.push(RuntimeEntry {
            info,
            users: Vec::new(),
            shared: true,
        });
    }
    // A legacy config may point straight at a shared cache. Name that server
    // too, so the panel does not offer to delete a runtime it is using.
    for server in servers {
        let path = server.java_path.trim();
        if path.is_empty() {
            continue;
        }
        for entry in &mut entries {
            if Path::new(path).starts_with(&entry.info.root) && !entry.users.contains(&server.name)
            {
                entry.users.push(server.name.clone());
            }
        }
    }
    entries.sort_by(|a, b| {
        b.major()
            .cmp(&a.major())
            .then_with(|| a.info.root.cmp(&b.info.root))
    });
    entries
}

/// How many distinct runtime builds the configured servers really use. Shared
/// download caches that no server points at are not counted, and copies of the
/// same build in several folders count once. This is the top-bar number, so one
/// server never looks like three runtimes.
pub fn used_runtime_count(entries: &[RuntimeEntry]) -> usize {
    let mut builds: HashSet<(u32, String)> = HashSet::new();
    for entry in entries.iter().filter(|entry| !entry.users.is_empty()) {
        let release = entry.info.manifest.release.trim();
        let key = if release.is_empty() {
            entry.info.root.to_string_lossy().into_owned()
        } else {
            release.to_string()
        };
        builds.insert((entry.major(), key));
    }
    builds.len()
}

/// The one shared download cache per major. It is a source for copies, never a
/// launch location; Settings shows and can remove it without touching a server
/// folder.
pub fn shared_runtimes() -> Vec<RuntimeInfo> {
    let mut runtimes = Vec::new();
    let Ok(read) = fs::read_dir(shared_cache_dir()) else {
        return runtimes;
    };
    for entry in read.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(major) = name
            .strip_prefix("temurin-")
            .and_then(|major| major.parse::<u32>().ok())
        else {
            continue;
        };
        if let Some(info) = inspect(&entry.path(), Some(major)) {
            runtimes.push(info);
        }
    }
    runtimes.sort_by_key(|info| info.manifest.major);
    runtimes
}

/// Remove a shared cache entry. No server launches it, but a legacy config may
/// still point at it; the caller refuses in that case.
pub fn remove_shared_runtime(major: u32) -> Result<u64, String> {
    let root = shared_runtime_root(major);
    if !root.is_dir() {
        return Ok(0);
    }
    let bytes = disk_bytes(&root);
    fs::remove_dir_all(&root)
        .map_err(|error| format!("could not remove {}: {error}", root.display()))?;
    Ok(bytes)
}

/// Remove only the runtime folder inside a server. Returns the bytes reclaimed.
/// The caller is responsible for warning that the server will need another
/// verified runtime before it can start again.
pub fn remove_server_runtime(server: &ServerConfig) -> Result<u64, String> {
    let root = runtime_root(&server.dir);
    if !root.is_dir() {
        return Ok(0);
    }
    let bytes = disk_bytes(&root);
    fs::remove_dir_all(&root)
        .map_err(|error| format!("could not remove {}: {error}", root.display()))?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{PlayitTunnel, TunnelProvider};

    struct Temp(PathBuf);

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn temp(name: &str) -> Temp {
        let path = std::env::temp_dir().join(format!(
            "crafthost-java-runtime-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Temp(path)
    }

    fn server(id: &str, name: &str, dir: &Path) -> ServerConfig {
        ServerConfig {
            id: id.to_string(),
            name: name.to_string(),
            owner: String::new(),
            node_id: String::new(),
            dir: dir.to_path_buf(),
            jar: "server.jar".to_string(),
            launch_args: String::new(),
            version: "1.21.4".to_string(),
            software: "Vanilla".to_string(),
            memory_min_mb: 1024,
            memory_max_mb: 2048,
            cpu_cores: 0,
            disk_limit_mb: 0,
            java_path: String::new(),
            firewall_java_paths: Vec::new(),
            jvm_args: String::new(),
            server_args: "--nogui".to_string(),
            pro_mode: false,
            pro_launch_override: String::new(),
            auto_restart: false,
            join_launcher: String::new(),
            join_instance: String::new(),
            tunnel_enabled: false,
            tunnel_provider: TunnelProvider::Pinggy,
            tunnel_fallback: false,
            playit_tunnel: PlayitTunnel::Auto,
            geyser: false,
            bedrock_port: 19132,
            playit_bedrock: false,
        }
    }

    fn fake_runtime(root: &Path, major: u32, payload: &[u8]) {
        let bin = root.join("bin");
        fs::create_dir_all(&bin).unwrap();
        fs::write(bin.join(exe_name()), payload).unwrap();
        fs::write(
            bin.join("release"),
            format!("JAVA_VERSION=\"{major}.0.1\"\n"),
        )
        .unwrap();
    }

    #[test]
    fn tree_digest_detects_added_changed_and_removed_files() {
        let temp = temp("digest");
        let root = temp.0.join("runtime");
        fake_runtime(&root, 21, b"java");
        write_manifest(&root, 21, "21.0.1", "server folder", None, None).unwrap();
        let before = inspect(&root, Some(21)).unwrap().manifest.tree_sha256;
        fs::write(root.join("bin/extra.dll"), b"extra").unwrap();
        assert_ne!(tree_sha256(&root).unwrap(), before);
        fs::write(root.join("bin/extra.dll"), b"changed").unwrap();
        assert_ne!(
            tree_sha256(&root).unwrap(),
            before,
            "same path and size must still be caught"
        );
        fs::remove_file(root.join("bin/extra.dll")).unwrap();
        assert_eq!(tree_sha256(&root).unwrap(), before);
    }

    #[test]
    fn reuse_copies_from_another_server_and_verifies_the_copy() {
        let temp = temp("reuse");
        let first_dir = temp.0.join("first");
        let second_dir = temp.0.join("second");
        fs::create_dir_all(&first_dir).unwrap();
        fs::create_dir_all(&second_dir).unwrap();
        let first = server("first", "Alpha", &first_dir);
        let second = server("second", "Beta", &second_dir);
        let first_root = runtime_root(&first.dir);
        fake_runtime(&first_root, 21, b"verified java executable");
        write_manifest(
            &first_root,
            21,
            "21.0.1",
            "downloaded from Adoptium",
            None,
            Some("a".repeat(64)),
        )
        .unwrap();

        let cache = temp.0.join("cache");
        let cache_runtime = cache.join("temurin-21");
        fake_runtime(&cache_runtime, 21, b"cache java that should not win");
        write_manifest(&cache_runtime, 21, "21.0.1", "shared cache", None, None).unwrap();

        let cancellation = AtomicBool::new(false);
        let prepared = prepare_for_server_at(
            &second,
            &[first.clone(), second.clone()],
            21,
            &cache,
            &cancellation,
            &mut |_, _| {},
        )
        .unwrap();
        let Prepared::Prepared(info) = prepared else {
            panic!("expected a copy, got {prepared:?}");
        };
        assert!(info.java.is_file());
        assert!(info.java.starts_with(runtime_root(&second.dir)));
        assert_eq!(info.manifest.origin, "reused from");
        assert_eq!(info.manifest.source_server.as_deref(), Some("Alpha"));
        assert_eq!(
            fs::read(&info.java).unwrap(),
            b"verified java executable",
            "the server folder must contain a real copy"
        );
        assert_eq!(
            info.manifest.tree_sha256,
            inspect(&first_root, Some(21)).unwrap().manifest.tree_sha256
        );
        assert_eq!(
            info.manifest.archive_sha256,
            Some("a".repeat(64)),
            "the copied manifest keeps the verified archive hash"
        );
        assert_eq!(info.manifest.release, "21.0.1");
    }

    #[test]
    fn tampered_source_is_never_reused() {
        let temp = temp("tamper");
        let first_dir = temp.0.join("first");
        let second_dir = temp.0.join("second");
        fs::create_dir_all(&first_dir).unwrap();
        fs::create_dir_all(&second_dir).unwrap();
        let first = server("first", "Alpha", &first_dir);
        let second = server("second", "Beta", &second_dir);
        let root = runtime_root(&first.dir);
        fake_runtime(&root, 21, b"java");
        write_manifest(&root, 21, "21.0.1", "server folder", None, None).unwrap();
        fs::write(root.join("bin").join(exe_name()), b"tampered").unwrap();

        let empty_cache = temp.0.join("empty-cache");
        fs::create_dir_all(&empty_cache).unwrap();
        let prepared = prepare_for_server_at(
            &second,
            &[first, second.clone()],
            21,
            &empty_cache,
            &AtomicBool::new(false),
            &mut |_, _| {},
        )
        .unwrap();
        assert!(matches!(prepared, Prepared::Missing { major: 21 }));
        assert!(!runtime_root(&second.dir).exists());
    }

    #[test]
    fn corrupt_other_server_tree_falls_back_to_the_shared_cache() {
        let temp = temp("corrupt-source");
        let first_dir = temp.0.join("first");
        let second_dir = temp.0.join("second");
        fs::create_dir_all(&first_dir).unwrap();
        fs::create_dir_all(&second_dir).unwrap();
        let first = server("first", "Alpha", &first_dir);
        let second = server("second", "Beta", &second_dir);
        let first_root = runtime_root(&first.dir);
        fake_runtime(&first_root, 21, b"same executable");
        fs::create_dir_all(first_root.join("lib")).unwrap();
        fs::write(first_root.join("lib/extra.jar"), b"good").unwrap();
        write_manifest(&first_root, 21, "21.0.1", "server folder", None, None).unwrap();
        // The executable still matches its own hash, so the quick check passes;
        // only the full tree (checked while copying) can see this change.
        fs::write(first_root.join("lib/extra.jar"), b"tampered").unwrap();

        let cache = temp.0.join("cache");
        let cache_runtime = cache.join("temurin-21");
        fake_runtime(&cache_runtime, 21, b"cache executable");
        write_manifest(&cache_runtime, 21, "21.0.1", "shared cache", None, None).unwrap();

        let prepared = prepare_for_server_at(
            &second,
            &[first.clone(), second.clone()],
            21,
            &cache,
            &AtomicBool::new(false),
            &mut |_, _| {},
        )
        .unwrap();
        let Prepared::Prepared(info) = prepared else {
            panic!("the shared cache should recover the copy, got {prepared:?}");
        };
        assert_eq!(
            info.manifest.source_server.as_deref(),
            Some("shared cache"),
            "a corrupt other-server tree must not abort reuse"
        );
        assert_eq!(fs::read(&info.java).unwrap(), b"cache executable");
        assert_eq!(
            fs::read(runtime_root(&first.dir).join("lib/extra.jar")).unwrap(),
            b"tampered",
            "the corrupt source server must be left untouched"
        );
    }

    #[test]
    fn corrupt_shared_cache_is_removed_so_the_caller_can_download() {
        let temp = temp("corrupt-cache");
        let server_dir = temp.0.join("server");
        fs::create_dir_all(&server_dir).unwrap();
        let server = server("server", "Gamma", &server_dir);
        let cache = temp.0.join("cache");
        let root = cache.join("temurin-21");
        fake_runtime(&root, 21, b"same executable");
        fs::create_dir_all(root.join("lib")).unwrap();
        fs::write(root.join("lib/extra.jar"), b"good").unwrap();
        write_manifest(&root, 21, "21.0.1", "shared cache", None, None).unwrap();
        fs::write(root.join("lib/extra.jar"), b"tampered").unwrap();

        let prepared = prepare_for_server_at(
            &server,
            std::slice::from_ref(&server),
            21,
            &cache,
            &AtomicBool::new(false),
            &mut |_, _| {},
        )
        .unwrap();
        assert!(matches!(prepared, Prepared::Missing { major: 21 }));
        assert!(
            !root.exists(),
            "a managed cache that fails the copy hash must be discarded"
        );
        assert!(!runtime_root(&server.dir).exists());
    }

    #[test]
    #[ignore = "needs a real verified Java 21 in the shared download cache"]
    fn real_cached_jdk_is_copied_into_a_server_folder_and_still_launches() {
        let temp = temp("real-cache");
        let dir = temp.0.join("real-server");
        fs::create_dir_all(&dir).unwrap();
        let cfg = server("real", "Real", &dir);
        let prepared = prepare_for_server(
            &cfg,
            std::slice::from_ref(&cfg),
            21,
            &AtomicBool::new(false),
            &mut |_, _| {},
        )
        .expect("real cached Java 21");
        let Prepared::Prepared(info) = prepared else {
            panic!("the real cache should have been copied into the server folder");
        };
        assert!(info.java.starts_with(runtime_root(&cfg.dir)));
        assert_eq!(info.manifest.major, 21);
        let output = std::process::Command::new(&info.java)
            .arg("-version")
            .output()
            .expect("run the copied java");
        assert!(
            output.status.success(),
            "copied java failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("21"),
            "unexpected java -version: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn shared_cache_is_copied_when_no_server_has_the_major() {
        let temp = temp("shared-prepared");
        let dir = temp.0.join("server");
        fs::create_dir_all(&dir).unwrap();
        let cfg = server("shared-prepared", "Shared prepared", &dir);
        let cache = temp.0.join("cache");
        let source_root = cache.join("temurin-17");
        fake_runtime(&source_root, 17, b"shared seventeen");
        write_manifest(
            &source_root,
            17,
            "17.0.12",
            "downloaded from Adoptium",
            None,
            Some("c".repeat(64)),
        )
        .unwrap();

        let prepared = prepare_for_server_at(
            &cfg,
            std::slice::from_ref(&cfg),
            17,
            &cache,
            &AtomicBool::new(false),
            &mut |_, _| {},
        )
        .unwrap();
        let Prepared::Prepared(info) = prepared else {
            panic!("expected the shared cache to be copied");
        };
        assert_eq!(info.manifest.source_server.as_deref(), Some("shared cache"));
        assert_eq!(fs::read(&info.java).unwrap(), b"shared seventeen");
        assert!(
            info.java.starts_with(runtime_root(&cfg.dir)),
            "the launch path must be inside the server folder"
        );
    }

    #[test]
    fn an_existing_server_runtime_is_used_without_copying() {
        let temp = temp("own");
        let dir = temp.0.join("server");
        fs::create_dir_all(&dir).unwrap();
        let cfg = server("own", "Own", &dir);
        let root = runtime_root(&dir);
        fake_runtime(&root, 17, b"own java");
        write_manifest(&root, 17, "17.0.1", "server folder", None, None).unwrap();
        let before = fs::read(root.join("bin").join(exe_name())).unwrap();
        let empty_cache = temp.0.join("empty-cache");
        fs::create_dir_all(&empty_cache).unwrap();
        let prepared = prepare_for_server_at(
            &cfg,
            std::slice::from_ref(&cfg),
            17,
            &empty_cache,
            &AtomicBool::new(false),
            &mut |_, _| {},
        )
        .unwrap();
        assert!(matches!(prepared, Prepared::Ready(_)));
        assert_eq!(fs::read(root.join("bin").join(exe_name())).unwrap(), before);
    }

    #[test]
    fn removal_deletes_only_the_runtime_folder_and_reports_bytes() {
        let temp = temp("remove");
        let dir = temp.0.join("server");
        fs::create_dir_all(dir.join("world")).unwrap();
        let cfg = server("remove", "Remove", &dir);
        let root = runtime_root(&dir);
        fake_runtime(&root, 21, b"java bytes");
        write_manifest(&root, 21, "21.0.1", "server folder", None, None).unwrap();
        let bytes = remove_server_runtime(&cfg).unwrap();
        assert!(bytes > 0);
        assert!(!root.exists());
        assert!(dir.join("world").is_dir(), "world must be untouched");
    }

    #[test]
    fn shared_cache_copy_is_preferred_when_no_server_has_the_major() {
        // This test uses an isolated fake shared root through the copy helper
        // rather than modifying the developer's real app-data cache.
        let temp = temp("shared");
        let dir = temp.0.join("server");
        fs::create_dir_all(&dir).unwrap();
        let cfg = server("shared", "Shared", &dir);
        let source_root = temp.0.join("shared-runtime");
        fake_runtime(&source_root, 25, b"shared java");
        write_manifest(
            &source_root,
            25,
            "25.0.1",
            "downloaded from Adoptium",
            None,
            Some("b".repeat(64)),
        )
        .unwrap();
        let source = verify(&source_root, Some(25)).unwrap();
        let info = install_copy(
            &cfg,
            &source,
            "reused from",
            Some("shared cache".to_string()),
            &AtomicBool::new(false),
            &mut |_, _| {},
        )
        .unwrap();
        assert_eq!(info.manifest.major, 25);
        assert_eq!(info.manifest.source_server.as_deref(), Some("shared cache"));
        assert!(info.java.starts_with(runtime_root(&cfg.dir)));
    }

    fn fake_entry(root: &str, major: u32, release: &str, users: &[&str]) -> RuntimeEntry {
        RuntimeEntry {
            info: RuntimeInfo {
                root: PathBuf::from(root),
                java: PathBuf::from(root).join("bin").join(exe_name()),
                manifest: RuntimeManifest {
                    schema: 1,
                    major,
                    release: release.to_string(),
                    java_sha256: String::new(),
                    tree_sha256: String::new(),
                    disk_bytes: 0,
                    origin: "test".to_string(),
                    source_server: None,
                    archive_sha256: None,
                    installed_at: 0,
                },
            },
            users: users.iter().map(|user| user.to_string()).collect(),
            shared: false,
        }
    }

    #[test]
    fn one_server_with_three_runtime_copies_counts_its_build_once() {
        let entries = vec![
            fake_entry("server", 25, "jdk-25.0.5.1+2", &["My server"]),
            fake_entry("cache", 25, "jdk-25.0.5.1+2", &[]),
            fake_entry("copy", 25, "jdk-25.0.5.1+2", &["My server"]),
        ];
        assert_eq!(entries.len(), 3, "the old count was every runtime folder");
        assert_eq!(
            used_runtime_count(&entries),
            1,
            "one server uses one runtime build, even when three copies exist"
        );
    }

    #[test]
    fn different_builds_are_still_counted_separately() {
        let entries = vec![
            fake_entry("java25", 25, "jdk-25.0.1", &["Alpha"]),
            fake_entry("java21", 21, "21.0.5", &["Beta"]),
        ];
        assert_eq!(used_runtime_count(&entries), 2);
    }

    #[test]
    fn runtime_inventory_counts_only_inspected_folders_and_names_their_users() {
        let temp = temp("inventory");
        let dir = temp.0.join("used");
        let root = runtime_root(&dir);
        fake_runtime(&root, 21, b"used java");
        write_manifest(&root, 21, "21.0.1", "server folder", None, None).unwrap();

        let stale_dir = temp.0.join("stale");
        let stale_root = runtime_root(&stale_dir);
        fs::create_dir_all(stale_root.join("bin")).unwrap();
        fs::write(stale_root.join("bin").join(exe_name()), b"no manifest").unwrap();

        let entries = runtime_inventory(&[
            server("used-a", "Used A", &dir),
            server("used-b", "Used B", &dir),
            server("stale", "Stale", &stale_dir),
        ]);

        let used = entries
            .iter()
            .find(|entry| entry.info.root == root)
            .expect("the used server runtime");
        assert!(!used.shared);
        assert_eq!(used.users, vec!["Used A".to_string(), "Used B".to_string()]);
        assert_eq!(used.major(), 21);
        assert!(used.disk_bytes() > 0);
        assert!(
            !entries.iter().any(|entry| entry.info.root == stale_root),
            "a folder without a manifest is not a usable runtime"
        );
    }
}
