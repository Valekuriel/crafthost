//! Server-side installation of Modrinth modpacks (`.mrpack`).
//!
//! A modpack is a ZIP archive with `modrinth.index.json`, downloads for list
//! files and optional `overrides/`, `client-overrides/` and `server-overrides/`
//! folders. This module reads the index, selects the files the server needs
//! (client-only entries are skipped and counted), downloads and checks every
//! file in a temporary folder and moves the result into the server folder only
//! when everything succeeded.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Deserialize;

use crate::content_install::{self, MAX_INSTALL_BYTES};
use crate::loader::ServerFlavor;

const INDEX_NAME: &str = "modrinth.index.json";

/// Keeps two installs that start in the same clock tick apart on Windows,
/// where the system clock updates in steps.
static STAGING_SEQUENCE: AtomicU64 = AtomicU64::new(0);
const MAX_INDEX_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
pub struct MrpackIndex {
    #[serde(rename = "formatVersion", default)]
    pub format_version: u32,
    #[serde(default)]
    pub game: String,
    #[serde(rename = "versionId", default)]
    pub version_id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub files: Vec<IndexFile>,
    /// Modrinth's `dependencies` map, for example `minecraft` plus
    /// `fabric-loader`, `quilt-loader`, `forge` or `neoforge`.
    #[serde(default)]
    pub dependencies: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
pub struct IndexFile {
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub hashes: Hashes,
    #[serde(default)]
    pub env: Environment,
    #[serde(default)]
    pub downloads: Vec<String>,
    #[serde(rename = "fileSize", default)]
    pub file_size: u64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
pub struct Hashes {
    #[serde(default)]
    pub sha1: String,
    #[serde(default)]
    pub sha512: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
pub struct Environment {
    #[serde(default)]
    pub client: String,
    #[serde(default)]
    pub server: String,
}

/// One file that must be downloaded into the server folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerFile {
    /// Relative path inside the server folder, with `/` separators.
    pub path: String,
    pub url: String,
    pub sha1: String,
    pub file_size: u64,
}

/// The server plan for one pack: the files to download and the override
/// folders to copy. Client-only list files are not part of the plan; their
/// count and names are kept so the UI and the log can report what was skipped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerPlan {
    pub name: String,
    pub version_id: String,
    pub files: Vec<ServerFile>,
    pub skipped_client_only: Vec<String>,
    pub common_overrides: Vec<String>,
    pub server_overrides: Vec<String>,
}

/// Loader and Minecraft version detected from an `.mrpack` index. This is the
/// preparation step: a caller can set up the matching server before or while
/// the pack files are installed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackTarget {
    pub flavor: ServerFlavor,
    pub game_version: String,
    /// Exact loader build from the index, empty for a Vanilla pack.
    pub loader_version: String,
}

/// What the New Server preparation shows for a picked `.mrpack` file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackPreview {
    pub name: String,
    pub version_id: String,
    pub target: PackTarget,
    pub server_files: usize,
    pub skipped_client_only: usize,
}

/// Result of a successful server install.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledModpack {
    pub name: String,
    pub version_id: String,
    pub installed_files: usize,
    pub installed_overrides: usize,
    pub skipped_client_only: usize,
}

/// Reads and parses `modrinth.index.json` from text.
pub fn parse_index(text: &str) -> Result<MrpackIndex, String> {
    let index: MrpackIndex = serde_json::from_str(text)
        .map_err(|error| format!("The modpack index is not valid JSON: {error}"))?;
    if index.format_version != 1 {
        return Err(format!(
            "This modpack uses unsupported format version {}. Crafthost expects format version 1.",
            index.format_version
        ));
    }
    if !index.game.trim().is_empty() && !index.game.eq_ignore_ascii_case("minecraft") {
        return Err(format!(
            "This modpack is for {}; Crafthost only installs Minecraft modpacks.",
            index.game
        ));
    }
    if index.files.is_empty() {
        return Err("The modpack index has no files.".to_string());
    }
    Ok(index)
}

/// True when the index file is meant for a server. A missing server value
/// follows the Modrinth specification and counts as required.
pub fn file_is_server_wanted(file: &IndexFile) -> bool {
    let server = file.env.server.trim();
    server.is_empty() || !server.eq_ignore_ascii_case("unsupported")
}

/// Builds the server plan: only files that the server should get, with a
/// validated path, a secure download address and a SHA-1 hash.
pub fn server_plan(index: &MrpackIndex) -> Result<ServerPlan, String> {
    let mut files = Vec::new();
    let mut skipped = Vec::new();
    let mut seen = BTreeMap::new();
    for file in &index.files {
        let path = validate_relative_path(&file.path)?;
        let key = path.to_ascii_lowercase();
        if seen.insert(key, path.clone()).is_some() {
            return Err(format!("The modpack lists {path} more than once."));
        }
        if !file_is_server_wanted(file) {
            skipped.push(path);
            continue;
        }
        let url = file
            .downloads
            .iter()
            .map(|url| url.trim())
            .find(|url| !url.is_empty())
            .ok_or_else(|| format!("{path} has no download address."))?;
        if !is_allowed_download_url(url) {
            return Err(format!(
                "{path} has a download address that is not secure: {url}"
            ));
        }
        let sha1 = file.hashes.sha1.trim().to_ascii_lowercase();
        if sha1.len() != 40 || !sha1.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(format!(
                "{path} has no valid SHA-1 hash in the modpack index."
            ));
        }
        if file.file_size > MAX_INSTALL_BYTES {
            return Err(format!(
                "{path} is larger than the {} MiB install limit.",
                MAX_INSTALL_BYTES / (1024 * 1024)
            ));
        }
        files.push(ServerFile {
            path,
            url: url.to_string(),
            sha1,
            file_size: file.file_size,
        });
    }
    if files.is_empty() {
        return Err(
            "This modpack has no files for a server. Only client files are listed.".to_string(),
        );
    }
    Ok(ServerPlan {
        name: index.name.trim().to_string(),
        version_id: index.version_id.trim().to_string(),
        files,
        skipped_client_only: skipped,
        common_overrides: Vec::new(),
        server_overrides: Vec::new(),
    })
}

/// Reads loader and Minecraft version from the index dependencies. A pack
/// without a loader entry is treated as Vanilla; an unknown loader key or two
/// conflicting loaders is refused with a clear reason.
pub fn pack_target(index: &MrpackIndex) -> Result<PackTarget, String> {
    let game_version = index
        .dependencies
        .get("minecraft")
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            "The modpack index does not name a Minecraft version (dependencies.minecraft)."
                .to_string()
        })?
        .to_string();
    let mut loaders = Vec::new();
    for (key, flavor) in [
        ("fabric-loader", ServerFlavor::Fabric),
        ("quilt-loader", ServerFlavor::Quilt),
        ("forge", ServerFlavor::Forge),
        ("neoforge", ServerFlavor::NeoForge),
    ] {
        if let Some(version) = index
            .dependencies
            .get(key)
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
        {
            loaders.push((key, flavor, version.to_string()));
        }
    }
    if loaders.len() > 1 {
        let names: Vec<&str> = loaders.iter().map(|(key, _, _)| *key).collect();
        return Err(format!(
            "The modpack names more than one loader ({}). Crafthost cannot tell which one to install.",
            names.join(", ")
        ));
    }
    for key in index.dependencies.keys() {
        let lower = key.to_ascii_lowercase();
        if lower.contains("loader") && !matches!(lower.as_str(), "fabric-loader" | "quilt-loader") {
            return Err(format!(
                "The modpack uses the unsupported loader dependency {key}. Crafthost supports Fabric, Quilt, Forge, NeoForge and Vanilla packs."
            ));
        }
    }
    if let Some((_, flavor, version)) = loaders.into_iter().next() {
        return Ok(PackTarget {
            flavor,
            game_version,
            loader_version: version,
        });
    }
    Ok(PackTarget {
        flavor: ServerFlavor::Vanilla,
        game_version,
        loader_version: String::new(),
    })
}

/// Reads only what is needed to prepare a server for a picked `.mrpack`: pack
/// name, loader, Minecraft version and the number of server/client files.
pub fn read_preview(archive_path: &Path) -> Result<PackPreview, String> {
    let mut archive = open_archive(archive_path)?;
    let index_text = read_index(&mut archive)?;
    let index = parse_index(&index_text)?;
    let target = pack_target(&index)?;
    let server_files = index
        .files
        .iter()
        .filter(|file| file_is_server_wanted(file))
        .count();
    let skipped_client_only = index.files.len() - server_files;
    let name = if index.name.trim().is_empty() {
        archive_path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Imported modpack".to_string())
    } else {
        index.name.trim().to_string()
    };
    Ok(PackPreview {
        name,
        version_id: index.version_id.trim().to_string(),
        target,
        server_files,
        skipped_client_only,
    })
}

/// Reads the index and collects the override file names from an archive.
pub fn read_plan(archive_path: &Path) -> Result<ServerPlan, String> {
    let mut archive = open_archive(archive_path)?;
    let index_text = read_index(&mut archive)?;
    let index = parse_index(&index_text)?;
    let mut plan = server_plan(&index)?;
    for name in archive.file_names() {
        if let Some(relative) = override_relative(name)? {
            if name.starts_with("overrides/") {
                plan.common_overrides.push(relative);
            } else if name.starts_with("server-overrides/") {
                plan.server_overrides.push(relative);
            }
        }
    }
    Ok(plan)
}

/// Lists mod or plugin files from the pack that would replace an existing
/// file in `server_dir`. The comparison is case-insensitive so Windows, Linux
/// and Android report the same conflicts. Config overrides are not conflicts:
/// they are applied after the backup like any other pack file. Nothing is
/// written here.
pub fn conflicts(archive_path: &Path, server_dir: &Path) -> Result<Vec<String>, String> {
    let plan = read_plan(archive_path)?;
    let mut targets: BTreeMap<String, String> = BTreeMap::new();
    for file in &plan.files {
        targets.insert(file.path.to_ascii_lowercase(), file.path.clone());
    }
    for relative in plan
        .common_overrides
        .iter()
        .chain(plan.server_overrides.iter())
    {
        targets.insert(relative.to_ascii_lowercase(), relative.clone());
    }
    let mut found = Vec::new();
    for relative in targets.values() {
        let lower = relative.to_ascii_lowercase();
        if !lower.starts_with("mods/") && !lower.starts_with("plugins/") {
            continue;
        }
        let target = server_dir.join(relative.replace('/', std::path::MAIN_SEPARATOR_STR));
        if target.exists() {
            found.push(relative.clone());
        }
    }
    found.sort();
    Ok(found)
}

/// Downloads the archive's server part into a temporary folder, checks every
/// hash and only then moves the files into `server_dir`. A failed download,
/// wrong hash or unexpected layout leaves the server folder untouched.
pub fn install_mrpack(
    archive_path: &Path,
    server_dir: &Path,
    overwrite: bool,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32, &str),
    download: &mut dyn FnMut(&str, &Path) -> Result<(), String>,
) -> Result<InstalledModpack, String> {
    progress(0.02, "Reading modpack index");
    let mut archive = open_archive(archive_path)?;
    let index_text = read_index(&mut archive)?;
    let index = parse_index(&index_text)?;
    let plan = server_plan(&index)?;

    let staging = crate::platform::temp_dir().join(format!(
        "crafthost-mrpack-{}-{}-{}.tmp",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
        STAGING_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(staging.join("files"))
        .map_err(|error| format!("Could not prepare the modpack download: {error}"))?;
    let result = (|| {
        // Stage the override folders first. Client overrides are never read.
        let mut staged: BTreeMap<String, String> = BTreeMap::new();
        let mut override_count = 0usize;
        let mut staged_bytes = 0u64;
        for (prefix, label) in [
            ("overrides/", "overrides"),
            ("server-overrides/", "server-overrides"),
        ] {
            for index_entry in 0..archive.len() {
                let mut entry = archive
                    .by_index(index_entry)
                    .map_err(|error| format!("Could not read the modpack archive: {error}"))?;
                let name = entry.name().to_string();
                if !name.starts_with(prefix) || entry.is_dir() {
                    continue;
                }
                let relative =
                    override_relative(&name)?.ok_or_else(|| format!("{name} has no file name."))?;
                let key = relative.to_ascii_lowercase();
                let already = staged.contains_key(&key);
                if already && prefix == "overrides/" {
                    continue;
                }
                let target = staging.join("files").join(&relative);
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent).map_err(|error| {
                        format!("Could not prepare {label} file {relative}: {error}")
                    })?;
                }
                copy_limited(&mut entry, &target, &mut staged_bytes, &name)?;
                if !already {
                    staged.insert(key, relative);
                    override_count += 1;
                }
            }
        }

        let total = plan.files.len().max(1);
        for (position, file) in plan.files.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                return Err("Install cancelled.".to_string());
            }
            let key = file.path.to_ascii_lowercase();
            if staged.contains_key(&key) {
                return Err(format!(
                    "The modpack lists {} both as a download and as an override.",
                    file.path
                ));
            }
            let target = staging.join("files").join(&file.path);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)
                    .map_err(|error| format!("Could not prepare {}: {error}", file.path))?;
            }
            let base = 0.05 + 0.8 * (position as f32 / total as f32);
            let span = 0.8 / total as f32;
            progress(
                base,
                &format!("Downloading {} ({}/{})", file.path, position + 1, total),
            );
            download(&file.url, &target)
                .map_err(|error| format!("Download failed for {}: {error}", file.path))?;
            if cancel.load(Ordering::Relaxed) {
                return Err("Install cancelled.".to_string());
            }
            let metadata = fs::metadata(&target)
                .map_err(|error| format!("Could not read {}: {error}", file.path))?;
            if metadata.len() > MAX_INSTALL_BYTES {
                return Err(format!(
                    "{} is larger than the {} MiB install limit.",
                    file.path,
                    MAX_INSTALL_BYTES / (1024 * 1024)
                ));
            }
            let actual = content_install::sha1_file(&target)?;
            if !actual.eq_ignore_ascii_case(&file.sha1) {
                return Err(format!(
                    "Hash mismatch for {}: the download does not match the modpack index.",
                    file.path
                ));
            }
            staged.insert(key, file.path.clone());
            staged_bytes += metadata.len();
            progress(base + span, &format!("Checked {}", file.path));
        }
        if staged_bytes > MAX_INSTALL_BYTES {
            return Err(format!(
                "The modpack server part is larger than the {} MiB install limit.",
                MAX_INSTALL_BYTES / (1024 * 1024)
            ));
        }

        // Preflight every target before the first move, so a conflict cannot
        // leave half of the pack installed.
        for relative in staged.values() {
            let target = join_relative(server_dir, relative)?;
            if target.is_dir() {
                return Err(format!(
                    "{} is a folder in the server folder. The modpack cannot replace it.",
                    target.display()
                ));
            }
            if target.exists() && !overwrite {
                return Err(format!(
                    "{} already exists. Choose Replace to overwrite it.",
                    relative
                ));
            }
        }

        progress(0.92, "Installing modpack files");
        for relative in staged.values() {
            let source = staging.join("files").join(relative);
            let target = join_relative(server_dir, relative)?;
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)
                    .map_err(|error| format!("Could not create {}: {error}", parent.display()))?;
            }
            if target.exists() {
                content_install::replace_file(&source, &target)?;
            } else {
                fs::rename(&source, &target)
                    .map_err(|error| format!("Could not place {}: {error}", target.display()))?;
            }
        }
        Ok(InstalledModpack {
            name: plan.name.clone(),
            version_id: plan.version_id.clone(),
            installed_files: plan.files.len(),
            installed_overrides: override_count,
            skipped_client_only: plan.skipped_client_only.len(),
        })
    })();
    let _ = fs::remove_dir_all(&staging);
    if result.is_ok() {
        progress(1.0, "Installed modpack server part");
    }
    result
}

fn open_archive(path: &Path) -> Result<zip::ZipArchive<fs::File>, String> {
    let file = fs::File::open(path)
        .map_err(|error| format!("Could not open the modpack archive: {error}"))?;
    zip::ZipArchive::new(file)
        .map_err(|error| format!("The modpack is not a valid .mrpack archive: {error}"))
}

fn read_index(archive: &mut zip::ZipArchive<fs::File>) -> Result<String, String> {
    let mut entry = archive
        .by_name(INDEX_NAME)
        .map_err(|_| "The modpack archive has no modrinth.index.json at its root.".to_string())?;
    if entry.size() > MAX_INDEX_BYTES {
        return Err("The modpack index is too large.".to_string());
    }
    let mut text = String::new();
    entry
        .by_ref()
        .take(MAX_INDEX_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|error| format!("Could not read the modpack index: {error}"))?;
    if text.len() as u64 > MAX_INDEX_BYTES {
        return Err("The modpack index is too large.".to_string());
    }
    Ok(text)
}

fn copy_limited(
    entry: &mut impl Read,
    target: &Path,
    staged_bytes: &mut u64,
    name: &str,
) -> Result<(), String> {
    let mut out =
        fs::File::create(target).map_err(|error| format!("Could not write {name}: {error}"))?;
    let remaining = MAX_INSTALL_BYTES.saturating_sub(*staged_bytes);
    let copied = std::io::copy(&mut entry.take(remaining + 1), &mut out)
        .map_err(|error| format!("Could not extract {name}: {error}"))?;
    if copied > remaining {
        return Err(format!(
            "The modpack is larger than the {} MiB install limit.",
            MAX_INSTALL_BYTES / (1024 * 1024)
        ));
    }
    out.flush()
        .map_err(|error| format!("Could not write {name}: {error}"))?;
    *staged_bytes += copied;
    Ok(())
}

/// Returns the safe relative path of an override entry, or `None` for entries
/// outside the override folders (including client-only overrides).
fn override_relative(name: &str) -> Result<Option<String>, String> {
    if name.ends_with('/') {
        return Ok(None);
    }
    let rest = if let Some(rest) = name.strip_prefix("overrides/") {
        rest
    } else if let Some(rest) = name.strip_prefix("server-overrides/") {
        rest
    } else {
        return Ok(None);
    };
    if rest.is_empty() {
        return Ok(None);
    }
    Ok(Some(validate_relative_path(rest)?))
}

/// Accepts only a relative path with normal components. Parent links, absolute
/// paths, backslashes, drive letters and control characters are refused.
pub fn validate_relative_path(raw: &str) -> Result<String, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("The modpack has a file with an empty path.".to_string());
    }
    if raw.contains(['\\', ':', '\0']) || raw.chars().any(|c| c.is_control()) {
        return Err(format!(
            "The modpack path {raw} contains an unsafe character."
        ));
    }
    if raw.starts_with('/') {
        return Err(format!("The modpack path {raw} is an absolute path."));
    }
    let path = Path::new(raw);
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => {
                let part = part
                    .to_str()
                    .ok_or_else(|| format!("The modpack path {raw} is not valid text."))?;
                if part.is_empty() || part == "." || part == ".." {
                    return Err(format!(
                        "The modpack path {raw} is not a safe relative path."
                    ));
                }
                if is_reserved_name(part) {
                    return Err(format!(
                        "The modpack path {raw} uses a reserved Windows name."
                    ));
                }
                parts.push(part.to_string());
            }
            _ => {
                return Err(format!(
                    "The modpack path {raw} is not a safe relative path."
                ))
            }
        }
    }
    if parts.is_empty() {
        return Err(format!("The modpack path {raw} is empty."));
    }
    Ok(parts.join("/"))
}

fn is_reserved_name(part: &str) -> bool {
    let stem = part
        .split('.')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit())
}

fn join_relative(root: &Path, relative: &str) -> Result<PathBuf, String> {
    let safe = validate_relative_path(relative)?;
    let mut path = root.to_path_buf();
    for part in safe.split('/') {
        path.push(part);
    }
    Ok(path)
}

/// True for an HTTPS URL or a loopback address used by local tests.
pub fn is_allowed_download_url(url: &str) -> bool {
    let url = url.trim();
    url.starts_with("https://")
        || url.starts_with("http://127.0.0.1:")
        || url.starts_with("http://localhost:")
        || url.starts_with("http://[::1]:")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/server-pack.mrpack")
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "crafthost-mrpack-test-{name}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn fixture_downloads() -> impl FnMut(&str, &Path) -> Result<(), String> {
        move |url: &str, target: &Path| {
            let data: &[u8] = match url {
                "https://cdn.example.test/fixture/server-mod.jar" => b"fixture server mod payload",
                "https://cdn.example.test/fixture/server-only-mod.jar" => {
                    b"fixture server only mod payload"
                }
                "https://cdn.example.test/fixture/shared-config.toml" => b"enabled = true\n",
                other => return Err(format!("unexpected download {other}")),
            };
            fs::write(target, data).map_err(|error| error.to_string())
        }
    }

    #[test]
    fn fixture_plan_selects_server_files_and_skips_client_only_ones() {
        let plan = read_plan(&fixture()).unwrap();
        assert_eq!(plan.name, "Fixture Server Pack");
        assert_eq!(plan.version_id, "fixture-1.0");
        let paths: Vec<&str> = plan.files.iter().map(|file| file.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "mods/server-mod.jar",
                "mods/server-only-mod.jar",
                "config/shared.toml",
            ]
        );
        assert_eq!(
            plan.skipped_client_only,
            ["mods/client-only.jar", "resourcepacks/client-pack.zip"]
        );
        assert_eq!(
            plan.common_overrides,
            ["config/common.cfg", "config/server.cfg"]
        );
        assert_eq!(plan.server_overrides, ["config/server.cfg"]);
    }

    #[test]
    fn conflicts_report_existing_mods_and_overrides_without_writing() {
        let root = scratch("conflicts");
        let server = root.join("server");
        fs::create_dir_all(server.join("mods")).unwrap();
        fs::create_dir_all(server.join("config")).unwrap();
        fs::write(server.join("mods/server-mod.jar"), b"old mod").unwrap();
        fs::write(server.join("config/server.cfg"), b"old config").unwrap();
        let found = conflicts(&fixture(), &server).unwrap();
        assert_eq!(
            found,
            ["mods/server-mod.jar"],
            "existing mod files must be reported before any install, config overrides are not mod conflicts"
        );
        assert_eq!(
            fs::read(server.join("mods/server-mod.jar")).unwrap(),
            b"old mod"
        );
        assert!(!server.join("mods/server-only-mod.jar").exists());
        let empty = root.join("empty");
        fs::create_dir_all(&empty).unwrap();
        assert!(conflicts(&fixture(), &empty).unwrap().is_empty());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn fixture_installs_only_the_server_part_and_applies_server_overrides() {
        let root = scratch("install");
        let server = root.join("server");
        fs::create_dir_all(&server).unwrap();
        let mut download = fixture_downloads();
        let mut stages = Vec::new();
        let cancel = AtomicBool::new(false);
        let result = install_mrpack(
            &fixture(),
            &server,
            false,
            &cancel,
            &mut |fraction, note| stages.push((fraction, note.to_string())),
            &mut download,
        )
        .unwrap();
        assert_eq!(result.installed_files, 3);
        assert_eq!(result.skipped_client_only, 2);
        assert_eq!(result.installed_overrides, 2);
        assert_eq!(
            fs::read(server.join("mods/server-mod.jar")).unwrap(),
            b"fixture server mod payload"
        );
        assert_eq!(
            fs::read(server.join("mods/server-only-mod.jar")).unwrap(),
            b"fixture server only mod payload"
        );
        assert_eq!(
            fs::read(server.join("config/shared.toml")).unwrap(),
            b"enabled = true\n"
        );
        assert_eq!(
            fs::read(server.join("config/common.cfg")).unwrap(),
            b"common = true\n"
        );
        // server-overrides replaces the same file from overrides.
        assert_eq!(
            fs::read(server.join("config/server.cfg")).unwrap(),
            b"from-server = true\n"
        );
        assert!(!server.join("mods/client-only.jar").exists());
        assert!(!server.join("resourcepacks/client-pack.zip").exists());
        assert!(!server.join("config/client-only.cfg").exists());
        assert_eq!(stages.last().unwrap().0, 1.0);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn installs_that_start_together_do_not_share_a_staging_folder() {
        let fixtures: Vec<PathBuf> = (0..4)
            .map(|index| scratch(&format!("parallel-{index}")))
            .collect();
        let handles: Vec<_> = fixtures
            .into_iter()
            .map(|root| {
                std::thread::spawn(move || {
                    let server = root.join("server");
                    fs::create_dir_all(&server).unwrap();
                    let mut download = fixture_downloads();
                    let cancel = AtomicBool::new(false);
                    let result = install_mrpack(
                        &fixture(),
                        &server,
                        false,
                        &cancel,
                        &mut |_, _| {},
                        &mut download,
                    );
                    assert_eq!(
                        fs::read(server.join("config/common.cfg")).unwrap(),
                        b"common = true\n"
                    );
                    let _ = fs::remove_dir_all(root);
                    result.map(|result| result.installed_files)
                })
            })
            .collect();
        for handle in handles {
            let installed = handle
                .join()
                .unwrap()
                .unwrap_or_else(|error| panic!("{error}"));
            assert_eq!(installed, 3);
        }
    }

    #[test]
    fn wrong_hash_fails_without_touching_the_server_folder() {
        let root = scratch("hash");
        let server = root.join("server");
        fs::create_dir_all(&server).unwrap();
        let mut download = |_url: &str, target: &Path| {
            fs::write(target, b"tampered payload").map_err(|error| error.to_string())
        };
        let cancel = AtomicBool::new(false);
        let error = install_mrpack(
            &fixture(),
            &server,
            false,
            &cancel,
            &mut |_, _| {},
            &mut download,
        )
        .unwrap_err();
        assert!(
            error.contains("Hash mismatch for mods/server-mod.jar"),
            "{error}"
        );
        assert_eq!(fs::read_dir(&server).unwrap().count(), 0);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn failed_download_leaves_no_partial_install() {
        let root = scratch("download");
        let server = root.join("server");
        fs::create_dir_all(&server).unwrap();
        let mut download = |url: &str, target: &Path| {
            if url.ends_with("server-mod.jar") {
                fs::write(target, b"fixture server mod payload").map_err(|error| error.to_string())
            } else {
                Err("network went away".to_string())
            }
        };
        let cancel = AtomicBool::new(false);
        let error = install_mrpack(
            &fixture(),
            &server,
            false,
            &cancel,
            &mut |_, _| {},
            &mut download,
        )
        .unwrap_err();
        assert!(error.contains("Download failed"), "{error}");
        assert_eq!(fs::read_dir(&server).unwrap().count(), 0);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn existing_file_needs_overwrite_and_conflict_installs_nothing() {
        let root = scratch("conflict");
        let server = root.join("server");
        fs::create_dir_all(server.join("config")).unwrap();
        fs::write(server.join("config/common.cfg"), b"keep me").unwrap();
        let cancel = AtomicBool::new(false);
        let mut download = fixture_downloads();
        let error = install_mrpack(
            &fixture(),
            &server,
            false,
            &cancel,
            &mut |_, _| {},
            &mut download,
        )
        .unwrap_err();
        assert!(
            error.contains("config/common.cfg already exists"),
            "{error}"
        );
        assert_eq!(
            fs::read(server.join("config/common.cfg")).unwrap(),
            b"keep me"
        );
        assert!(!server.join("mods").exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn unexpected_archives_and_indexes_are_refused_with_clear_errors() {
        let root = scratch("layout");
        let not_zip = root.join("not-zip.mrpack");
        fs::write(&not_zip, b"plain text").unwrap();
        let error = read_plan(&not_zip).unwrap_err();
        assert!(error.contains("not a valid .mrpack archive"), "{error}");

        let no_index = root.join("no-index.mrpack");
        {
            let mut zip = zip::ZipWriter::new(fs::File::create(&no_index).unwrap());
            zip.start_file("mods/a.jar", zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(b"x").unwrap();
            zip.finish().unwrap();
        }
        let error = read_plan(&no_index).unwrap_err();
        assert!(error.contains("no modrinth.index.json"), "{error}");

        let traversal = r#"{"formatVersion":1,"game":"minecraft","files":[{"path":"../evil.jar","hashes":{"sha1":"093309ecd183c1ee1e0687a34a01afa3aada6243"},"env":{"server":"required"},"downloads":["https://cdn.example.test/x.jar"],"fileSize":1}]}"#;
        let error = parse_index(traversal)
            .and_then(|index| server_plan(&index))
            .unwrap_err();
        assert!(error.contains("../evil.jar"), "{error}");

        let bad_hash = r#"{"formatVersion":1,"game":"minecraft","files":[{"path":"mods/a.jar","hashes":{"sha1":"xyz"},"env":{"server":"required"},"downloads":["https://cdn.example.test/x.jar"],"fileSize":1}]}"#;
        let error = parse_index(bad_hash)
            .and_then(|index| server_plan(&index))
            .unwrap_err();
        assert!(error.contains("no valid SHA-1"), "{error}");

        let percent = r#"{"formatVersion":1,"game":"minecraft","files":[{"path":"mods/%2e%2e/evil.jar","hashes":{"sha1":"093309ecd183c1ee1e0687a34a01afa3aada6243"},"env":{"server":"required"},"downloads":["http://evil.example/x.jar"],"fileSize":1}]}"#;
        let error = parse_index(percent)
            .and_then(|index| server_plan(&index))
            .unwrap_err();
        assert!(error.contains("not secure"), "{error}");

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    #[ignore = "downloads real Modrinth modpacks and needs CRAFTHOST_LIVE_PACK_SERVER_DIR"]
    fn live_real_modpacks_apply_overrides_and_skip_client_overrides() {
        use crate::content_source::{self, ContentKind, ServerPart};

        let server_dir = PathBuf::from(
            std::env::var_os("CRAFTHOST_LIVE_PACK_SERVER_DIR")
                .expect("set CRAFTHOST_LIVE_PACK_SERVER_DIR to a real server folder"),
        );
        fs::create_dir_all(&server_dir).unwrap();
        let scratch_root = scratch("live-real-packs");
        let base = "https://api.modrinth.com/v2";
        let cancel = AtomicBool::new(false);

        let install_real = |slug: &str,
                            version_id: &str,
                            target: &Path,
                            scratch_root: &Path,
                            server_pack: bool| {
            let project = content_source::project_info(base, slug).unwrap();
            let versions = content_source::project_versions(base, slug).unwrap();
            if server_pack {
                assert_eq!(
                    content_source::server_part(ContentKind::Modpacks, &project, &versions),
                    ServerPart::HasServerPart,
                    "{slug} must declare a server part"
                );
            }
            let version = versions
                .iter()
                .find(|version| version.id == version_id)
                .unwrap_or_else(|| panic!("{slug} version {version_id} is missing"));
            let file = version
                .files
                .iter()
                .find(|file| file.filename.ends_with(".mrpack"))
                .expect("mrpack file");
            assert!(is_allowed_download_url(&file.url), "{}", file.url);
            let archive = scratch_root.join(format!("{slug}.mrpack"));
            crate::minecraft::download_to_limited_cancellable(
                &file.url,
                &archive,
                Some(MAX_INSTALL_BYTES),
                &cancel,
                &mut |_, _| {},
            )
            .unwrap();
            let mut download = |url: &str, dest: &Path| {
                if !is_allowed_download_url(url) {
                    return Err(format!("download address is not allowed: {url}"));
                }
                crate::minecraft::download_to_limited_cancellable(
                    url,
                    dest,
                    Some(MAX_INSTALL_BYTES),
                    &cancel,
                    &mut |_, _| {},
                )
                .map_err(|error| format!("{error:#}"))
            };
            fs::create_dir_all(target).unwrap();
            install_mrpack(
                &archive,
                target,
                false,
                &cancel,
                &mut |_, _| {},
                &mut download,
            )
            .unwrap_or_else(|error| panic!("real install of {slug} failed: {error}"))
        };

        // Hermitcraft Server 1.0.2 for Fabric 1.21.4: common overrides carry
        // root datapacks, server-overrides carry the Fabric server launcher
        // and start scripts.
        let result = install_real("hermitcraft", "8WxsDORG", &server_dir, &scratch_root, true);
        assert_eq!(result.installed_files, 21);
        assert_eq!(result.installed_overrides, 24);
        assert_eq!(result.skipped_client_only, 0);
        assert!(server_dir
            .join("datapacks/toggle-weather-1.2.zip")
            .is_file());
        assert!(server_dir
            .join("datapacks/more mob heads v2.15.0 (MC 1.21-1.21.4).zip")
            .is_file());
        assert!(server_dir.join("server.jar").is_file());
        assert!(server_dir.join("run.sh").is_file());
        assert!(server_dir.join("run.bat").is_file());
        assert!(!server_dir.join("client-overrides").exists());

        // Fastly Optimised r-21.4 has a real client-overrides folder. It must
        // never be copied into the server folder; only its listed server files
        // are installed.
        let fastly = scratch_root.join("fastly-server");
        let result = install_real("fastly-optimised", "ywm5IaoC", &fastly, &scratch_root, true);
        assert_eq!(result.installed_files, 9);
        assert_eq!(result.installed_overrides, 0);
        assert!(fastly.join("mods/fabric-api-0.119.4+1.21.4.jar").is_file());
        assert!(!fastly
            .join("mods/vulkanMod-android-libs-0.2.0.jar")
            .exists());
        assert!(!fastly.join("client-overrides").exists());

        // FPS Modpack 3.5 for Fabric 26.4 is a small pack: five server files,
        // eight client-only files skipped and six overrides.
        let fps = scratch_root.join("fps-server");
        let result = install_real("fps", "NzXwW6X3", &fps, &scratch_root, false);
        assert_eq!(result.installed_files, 5);
        assert_eq!(result.installed_overrides, 6);
        assert_eq!(result.skipped_client_only, 8);
        assert!(fps.join("mods/fabric-api-0.169.3+26.4.jar").is_file());
        assert!(!fps.join("mods/sodium-fabric-0.9.4+26.4.jar").exists());
        assert!(fps.join("config/sodium-options.json").is_file());
        assert!(!fps.join("client-overrides").exists());
        let _ = fs::remove_dir_all(scratch_root);
    }

    #[test]
    fn detects_loader_and_minecraft_version_from_dependencies() {
        let index = parse_index(
            r#"{"formatVersion":1,"game":"minecraft","name":"Pack","files":[{"path":"mods/a.jar","hashes":{"sha1":"0000000000000000000000000000000000000000"},"downloads":["https://cdn.example.test/a.jar"]}],"dependencies":{"minecraft":"1.21.4","fabric-loader":"0.16.5"}}"#,
        )
        .unwrap();
        let target = pack_target(&index).unwrap();
        assert_eq!(target.flavor, ServerFlavor::Fabric);
        assert_eq!(target.game_version, "1.21.4");
        assert_eq!(target.loader_version, "0.16.5");

        let quilt = parse_index(
            r#"{"formatVersion":1,"game":"minecraft","files":[{"path":"mods/a.jar","hashes":{"sha1":"0000000000000000000000000000000000000000"},"downloads":["https://cdn.example.test/a.jar"]}],"dependencies":{"minecraft":"1.21.4","quilt-loader":"0.27.0"}}"#,
        )
        .unwrap();
        assert_eq!(pack_target(&quilt).unwrap().flavor, ServerFlavor::Quilt);

        let vanilla = parse_index(
            r#"{"formatVersion":1,"game":"minecraft","files":[{"path":"mods/a.jar","hashes":{"sha1":"0000000000000000000000000000000000000000"},"downloads":["https://cdn.example.test/a.jar"]}],"dependencies":{"minecraft":"1.21.4"}}"#,
        )
        .unwrap();
        let target = pack_target(&vanilla).unwrap();
        assert_eq!(target.flavor, ServerFlavor::Vanilla);
        assert!(target.loader_version.is_empty());
    }

    #[test]
    fn missing_or_conflicting_pack_dependencies_are_explained() {
        let missing = parse_index(
            r#"{"formatVersion":1,"game":"minecraft","files":[{"path":"mods/a.jar","hashes":{"sha1":"0000000000000000000000000000000000000000"},"downloads":["https://cdn.example.test/a.jar"]}]}"#,
        )
        .unwrap();
        let error = pack_target(&missing).unwrap_err();
        assert!(error.contains("Minecraft version"), "{error}");

        let conflict = parse_index(
            r#"{"formatVersion":1,"game":"minecraft","files":[{"path":"mods/a.jar","hashes":{"sha1":"0000000000000000000000000000000000000000"},"downloads":["https://cdn.example.test/a.jar"]}],"dependencies":{"minecraft":"1.21.4","fabric-loader":"0.16.5","forge":"47.2.0"}}"#,
        )
        .unwrap();
        let error = pack_target(&conflict).unwrap_err();
        assert!(error.contains("more than one loader"), "{error}");

        let unsupported = parse_index(
            r#"{"formatVersion":1,"game":"minecraft","files":[{"path":"mods/a.jar","hashes":{"sha1":"0000000000000000000000000000000000000000"},"downloads":["https://cdn.example.test/a.jar"]}],"dependencies":{"minecraft":"1.21.4","liteloader":"1.0"}}"#,
        )
        .unwrap();
        let error = pack_target(&unsupported).unwrap_err();
        assert!(error.contains("unsupported loader"), "{error}");
    }

    #[test]
    fn preview_reads_a_real_mrpack_without_installing_anything() {
        let dir = scratch("preview");
        let archive = dir.join("prepared.mrpack");
        let file = fs::File::create(&archive).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("modrinth.index.json", options).unwrap();
        zip.write_all(
            br#"{"formatVersion":1,"game":"minecraft","versionId":"2.1","name":"Prepared Pack","files":[{"path":"mods/server.jar","hashes":{"sha1":"0000000000000000000000000000000000000000"},"env":{"client":"required","server":"required"},"downloads":["https://cdn.example.test/server.jar"]},{"path":"mods/client.jar","hashes":{"sha1":"0000000000000000000000000000000000000000"},"env":{"client":"required","server":"unsupported"},"downloads":["https://cdn.example.test/client.jar"]}],"dependencies":{"minecraft":"1.21.4","neoforge":"21.4.10"}}"#,
        )
        .unwrap();
        zip.finish().unwrap();
        let preview = read_preview(&archive).unwrap();
        assert_eq!(preview.name, "Prepared Pack");
        assert_eq!(preview.version_id, "2.1");
        assert_eq!(preview.target.flavor, ServerFlavor::NeoForge);
        assert_eq!(preview.target.game_version, "1.21.4");
        assert_eq!(preview.target.loader_version, "21.4.10");
        assert_eq!(preview.server_files, 1);
        assert_eq!(preview.skipped_client_only, 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn client_only_index_has_no_server_plan() {
        let text = r#"{"formatVersion":1,"game":"minecraft","files":[{"path":"mods/a.jar","hashes":{"sha1":"093309ecd183c1ee1e0687a34a01afa3aada6243"},"env":{"client":"required","server":"unsupported"},"downloads":["https://cdn.example.test/a.jar"],"fileSize":1}]}"#;
        let error = parse_index(text)
            .and_then(|index| server_plan(&index))
            .unwrap_err();
        assert!(error.contains("no files for a server"), "{error}");
    }
}
