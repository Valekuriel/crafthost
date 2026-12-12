//! Turn a single-player world into the world of a new server.
//!
//! A pick can be one world folder, a `saves` folder, any folder that contains
//! `level.dat`, or a `.zip` of one of those. The original is only read. The
//! chosen world is copied into the new server folder, and an existing folder
//! with the same name is never overwritten.

use std::collections::HashSet;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use flate2::read::GzDecoder;
use serde_json::Value;
use zip::ZipArchive;

use crate::minecraft::Properties;

/// One world inside a picked folder or archive.
#[derive(Clone, Debug)]
pub struct WorldSource {
    /// The folder or `.zip` the user picked.
    pub picked: PathBuf,
    pub kind: WorldKind,
    /// Folder name of this world. This is the name used for `level-name` and
    /// the destination folder, unless a collision adds a suffix.
    pub folder_name: String,
    /// The world's own name from `level.dat`. Falls back to `folder_name`.
    pub level_name: String,
    /// The game version stored in `level.dat` (`Data.Version.Name`), when the
    /// world has one. Older worlds may not.
    pub version: Option<String>,
    /// Total size of the world folder, or the archive size for a `.zip`.
    pub size_bytes: u64,
    /// Newest change time in the world folder, or the archive's own time.
    pub modified: Option<SystemTime>,
    /// Plain source label for the import list.
    pub origin: String,
}

#[derive(Clone, Debug)]
pub enum WorldKind {
    Folder(PathBuf),
    Zip { archive: PathBuf, prefix: String },
}

impl WorldSource {
    pub fn is_zip(&self) -> bool {
        matches!(self.kind, WorldKind::Zip { .. })
    }

    /// Plain source text for the summary. A zip shows the inner folder too.
    pub fn source_text(&self) -> String {
        match &self.kind {
            WorldKind::Folder(path) => path.display().to_string(),
            WorldKind::Zip { archive, prefix } => {
                if prefix.is_empty() {
                    archive.display().to_string()
                } else {
                    format!("{} > {}", archive.display(), prefix.trim_end_matches('/'))
                }
            }
        }
    }

    /// The folder the server will look for. A collision can add a suffix.
    pub fn destination_hint(&self, server_dir: &Path) -> PathBuf {
        server_dir.join(&self.folder_name)
    }
}

pub fn scan(path: &Path) -> Result<Vec<WorldSource>, String> {
    if path.is_dir() {
        scan_folder(path)
    } else if path.is_file() && is_zip(path) {
        scan_zip(path)
    } else {
        Err(format!(
            "{} is not a folder or a .zip file. Choose a Minecraft world folder, a saves folder, \
             or a .zip of one.",
            path.display()
        ))
    }
}

/// Finds worlds in the usual launcher folders on this PC. The list is newest
/// first. It is deliberately shallow: known `saves` folders plus one level of
/// launcher folders under the user's AppData and home folder, never a full
/// disk walk.
pub fn scan_all() -> Vec<WorldSource> {
    let mut roots = Vec::new();
    let mut bases = Vec::new();
    if let Some(appdata) = std::env::var_os("APPDATA") {
        let appdata = PathBuf::from(appdata);
        roots.push(appdata.join(".minecraft/saves"));
        roots.push(appdata.join("OneClient/saves"));
        roots.push(appdata.join("OneClient/.minecraft/saves"));
        roots.push(appdata.join("NoRisk/saves"));
        roots.push(appdata.join("NoRiskClient/saves"));
        roots.push(appdata.join("NoRisk/.minecraft/saves"));
        roots.push(appdata.join("Lunar Client/saves"));
        roots.push(appdata.join(".lunarclient/saves"));
        roots.push(appdata.join("Dawn/saves"));
        roots.push(appdata.join("DawnClient/saves"));
        bases.push(appdata);
    }
    if let Some(home) = std::env::var_os("USERPROFILE") {
        let home = PathBuf::from(home);
        roots.push(home.join(".minecraft/saves"));
        roots.push(home.join("OneClient/saves"));
        roots.push(home.join("NoRisk/saves"));
        roots.push(home.join(".lunarclient/saves"));
        roots.push(home.join("Dawn/saves"));
        bases.push(home);
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let local = PathBuf::from(local);
        roots.push(local.join(".minecraft/saves"));
        roots.push(local.join("OneClient/saves"));
        roots.push(local.join("NoRisk/saves"));
        roots.push(local.join("Dawn/saves"));
        bases.push(local);
    }
    // Launchers move their folders. Look one level under each base for a
    // `saves` folder or a nested `.minecraft/saves` folder.
    for base in &bases {
        let Ok(entries) = fs::read_dir(base) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            roots.push(path.join("saves"));
            roots.push(path.join(".minecraft/saves"));
        }
    }
    roots.sort();
    roots.dedup();

    let mut worlds = Vec::new();
    for root in roots {
        if !root.is_dir() {
            continue;
        }
        if let Ok(mut found) = scan(&root) {
            worlds.append(&mut found);
        }
    }
    worlds.sort_by(|left, right| {
        right
            .modified
            .cmp(&left.modified)
            .then_with(|| left.level_name.cmp(&right.level_name))
    });
    let mut seen = HashSet::new();
    worlds.retain(|world| seen.insert(world_identity(world)));
    worlds
}

fn world_identity(world: &WorldSource) -> String {
    match &world.kind {
        WorldKind::Folder(path) => path
            .canonicalize()
            .unwrap_or_else(|_| path.clone())
            .to_string_lossy()
            .to_ascii_lowercase(),
        WorldKind::Zip { archive, prefix } => format!(
            "{}#{}",
            archive.to_string_lossy().to_ascii_lowercase(),
            prefix
        ),
    }
}

fn origin_for(path: &Path) -> String {
    let lower = path.to_string_lossy().to_ascii_lowercase();
    if lower.contains("oneclient") {
        "OneClient".to_string()
    } else if lower.contains("norisk") {
        "NoRisk".to_string()
    } else if lower.contains("lunar") {
        "Lunar Client".to_string()
    } else if lower.contains("dawn") {
        "Dawn".to_string()
    } else if lower.contains(".minecraft") {
        "Minecraft launcher".to_string()
    } else {
        "Other folder".to_string()
    }
}

fn is_zip(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("zip"))
}

fn scan_folder(root: &Path) -> Result<Vec<WorldSource>, String> {
    if root.join("level.dat").is_file() {
        return Ok(vec![folder_world(root, root)]);
    }
    // A saves folder is a normal parent of worlds. It is checked first so a
    // parent that also holds a stray folder cannot hide the real saves.
    let mut parents = Vec::new();
    let saves = root.join("saves");
    if saves.is_dir() {
        parents.push(saves);
    }
    parents.push(root.to_path_buf());

    let mut worlds = Vec::new();
    for parent in parents {
        let Ok(entries) = fs::read_dir(&parent) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() && path.join("level.dat").is_file() {
                worlds.push(folder_world(root, &path));
            }
        }
        if !worlds.is_empty() {
            break;
        }
    }
    worlds.sort_by(|left, right| {
        right.modified.cmp(&left.modified).then_with(|| {
            left.folder_name
                .to_ascii_lowercase()
                .cmp(&right.folder_name.to_ascii_lowercase())
        })
    });
    if worlds.is_empty() {
        return Err(format!(
            "No level.dat was found in {}. A Minecraft world folder has a level.dat inside it. \
             Choose the world folder, a saves folder, or a .zip of one.",
            root.display()
        ));
    }
    Ok(worlds)
}

fn read_level_dat(path: &Path) -> Option<LevelInfo> {
    if fs::metadata(path).ok()?.len() > 64 * 1024 * 1024 {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    level_info_from_bytes(&bytes)
}

fn folder_world(picked: &Path, world_dir: &Path) -> WorldSource {
    let folder_name = world_dir
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "world".to_string());
    let info = read_level_dat(&world_dir.join("level.dat"));
    let level_name = info
        .as_ref()
        .and_then(|info| info.name.as_deref())
        .and_then(clean_level_name)
        .unwrap_or_else(|| folder_name.clone());
    let (size_bytes, modified) = world_stats(world_dir);
    WorldSource {
        picked: picked.to_path_buf(),
        kind: WorldKind::Folder(world_dir.to_path_buf()),
        folder_name,
        level_name,
        version: info.and_then(|info| info.version),
        size_bytes,
        modified,
        origin: origin_for(picked),
    }
}

fn world_stats(path: &Path) -> (u64, Option<SystemTime>) {
    fn walk(path: &Path, size: &mut u64, modified: &mut Option<SystemTime>) {
        let Ok(entries) = fs::read_dir(path) else {
            return;
        };
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if let Ok(time) = meta.modified() {
                if modified.is_none_or(|current| time > current) {
                    *modified = Some(time);
                }
            }
            if meta.is_dir() {
                walk(&entry.path(), size, modified);
            } else if meta.is_file() {
                *size = size.saturating_add(meta.len());
            }
        }
    }
    let mut size = 0;
    let mut modified = None;
    walk(path, &mut size, &mut modified);
    (size, modified)
}

fn scan_zip(path: &Path) -> Result<Vec<WorldSource>, String> {
    let file = fs::File::open(path)
        .map_err(|error| format!("Could not open {}: {error}", path.display()))?;
    let mut archive = ZipArchive::new(file)
        .map_err(|error| format!("{} is not a readable .zip file: {error}", path.display()))?;
    let mut candidates: Vec<(usize, String)> = Vec::new();
    for index in 0..archive.len() {
        let Ok(entry) = archive.by_index(index) else {
            continue;
        };
        let normalized = normalize_zip_name(entry.name());
        if normalized.ends_with('/') {
            continue;
        }
        let Some(parent) = normalized.strip_suffix("/level.dat") else {
            if normalized == "level.dat" {
                candidates.push((index, String::new()));
            }
            continue;
        };
        if parent
            .split('/')
            .any(|part| part.eq_ignore_ascii_case("__MACOSX"))
        {
            continue;
        }
        candidates.push((index, format!("{parent}/")));
    }
    candidates.sort_by(|left, right| left.1.cmp(&right.1));
    candidates.dedup_by(|left, right| left.1 == right.1);

    let mut worlds = Vec::new();
    for (index, prefix) in candidates {
        let Ok(mut entry) = archive.by_index(index) else {
            continue;
        };
        let mut bytes = Vec::new();
        if entry.read_to_end(&mut bytes).is_err() {
            continue;
        }
        let folder_name = if prefix.is_empty() {
            path.file_stem()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_else(|| "world".to_string())
        } else {
            prefix
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .unwrap_or("world")
                .to_string()
        };
        let info = level_info_from_bytes(&bytes);
        let level_name = info
            .as_ref()
            .and_then(|info| info.name.as_deref())
            .and_then(clean_level_name)
            .unwrap_or_else(|| folder_name.clone());
        let modified = fs::metadata(path).and_then(|meta| meta.modified()).ok();
        let size_bytes = fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
        worlds.push(WorldSource {
            picked: path.to_path_buf(),
            kind: WorldKind::Zip {
                archive: path.to_path_buf(),
                prefix,
            },
            folder_name,
            level_name,
            version: info.and_then(|info| info.version),
            size_bytes,
            modified,
            origin: "World .zip".to_string(),
        });
    }
    if worlds.is_empty() {
        return Err(format!(
            "No level.dat was found in {}. A Minecraft world .zip contains a folder with a \
             level.dat inside it.",
            path.display()
        ));
    }
    Ok(worlds)
}

fn normalize_zip_name(name: &str) -> String {
    name.replace('\\', "/")
}

fn clean_level_name(name: &str) -> Option<String> {
    let name = name.trim();
    if name.is_empty() {
        None
    } else {
        Some(name.to_string())
    }
}

pub struct InstalledWorld {
    /// Name written to `level-name` and used as the folder name.
    pub name: String,
    pub path: PathBuf,
}

/// Copies one world into `server_dir`. If the name already exists, the copy
/// gets a `-2`, `-3`, ... suffix. The source is never moved or written.
pub fn install(
    source: &WorldSource,
    server_dir: &Path,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<InstalledWorld, String> {
    if let WorldKind::Folder(world_dir) = &source.kind {
        let folder = world_dir
            .canonicalize()
            .unwrap_or_else(|_| world_dir.clone());
        let parent = server_dir
            .canonicalize()
            .unwrap_or_else(|_| server_dir.to_path_buf());
        if parent.starts_with(&folder) {
            return Err(format!(
                "The server folder {} is inside the world folder {}. Choose a server folder \
                 outside the original world so it stays untouched.",
                server_dir.display(),
                world_dir.display()
            ));
        }
    }
    let name = unique_world_name(server_dir, &safe_world_name(&source.folder_name));
    let destination = server_dir.join(&name);
    if destination.exists() {
        return Err(format!(
            "The world destination {} appeared while the world was being copied. Nothing was \
             overwritten.",
            destination.display()
        ));
    }
    if let Err(error) = copy_world(source, &destination, progress) {
        let _ = fs::remove_dir_all(&destination);
        return Err(error);
    }
    Ok(InstalledWorld {
        name,
        path: destination,
    })
}

fn copy_world(
    source: &WorldSource,
    destination: &Path,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<(), String> {
    match &source.kind {
        WorldKind::Folder(world_dir) => {
            let (_, bytes) = tree_stats(world_dir)?;
            let mut copied_files = 0;
            let mut copied_bytes = 0;
            copy_tree(
                world_dir,
                destination,
                &mut copied_files,
                &mut copied_bytes,
                bytes,
                progress,
            )
        }
        WorldKind::Zip { archive, prefix } => copy_zip(archive, prefix, destination, progress),
    }
}

fn tree_stats(path: &Path) -> Result<(u64, u64), String> {
    let mut files = 0;
    let mut bytes = 0;
    let entries = fs::read_dir(path)
        .map_err(|error| format!("Could not read {}: {error}", path.display()))?;
    for entry in entries.flatten() {
        let meta = entry
            .metadata()
            .map_err(|error| format!("Could not inspect {}: {error}", entry.path().display()))?;
        if meta.is_dir() {
            let (child_files, child_bytes) = tree_stats(&entry.path())?;
            files += child_files;
            bytes += child_bytes;
        } else if meta.is_file() {
            files += 1;
            bytes += meta.len();
        }
    }
    Ok((files, bytes))
}

#[allow(clippy::too_many_arguments)]
fn copy_tree(
    source: &Path,
    destination: &Path,
    copied_files: &mut u64,
    copied_bytes: &mut u64,
    total_bytes: u64,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<(), String> {
    fs::create_dir_all(destination)
        .map_err(|error| format!("Could not create {}: {error}", destination.display()))?;
    let entries = fs::read_dir(source)
        .map_err(|error| format!("Could not read {}: {error}", source.display()))?;
    for entry in entries.flatten() {
        let from = entry.path();
        let to = destination.join(entry.file_name());
        let meta = entry
            .metadata()
            .map_err(|error| format!("Could not inspect {}: {error}", from.display()))?;
        if meta.is_dir() {
            copy_tree(
                &from,
                &to,
                copied_files,
                copied_bytes,
                total_bytes,
                progress,
            )?;
        } else if meta.is_file() {
            fs::copy(&from, &to).map_err(|error| {
                format!(
                    "Could not copy {} to {}: {error}. The original was not changed.",
                    from.display(),
                    to.display()
                )
            })?;
            *copied_files += 1;
            *copied_bytes += meta.len();
            progress(*copied_bytes, total_bytes.max(1));
        }
    }
    Ok(())
}

fn copy_zip(
    archive_path: &Path,
    prefix: &str,
    destination: &Path,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<(), String> {
    let file = fs::File::open(archive_path)
        .map_err(|error| format!("Could not open {}: {error}", archive_path.display()))?;
    let mut archive = ZipArchive::new(file).map_err(|error| {
        format!(
            "{} is not a readable .zip file: {error}",
            archive_path.display()
        )
    })?;
    let mut total = 0u64;
    for index in 0..archive.len() {
        let Ok(entry) = archive.by_index(index) else {
            continue;
        };
        let name = normalize_zip_name(entry.name());
        if under_prefix(&name, prefix) && !name.ends_with('/') {
            total += entry.size();
        }
    }
    let mut done = 0u64;
    fs::create_dir_all(destination)
        .map_err(|error| format!("Could not create {}: {error}", destination.display()))?;
    for index in 0..archive.len() {
        let mut entry = match archive.by_index(index) {
            Ok(entry) => entry,
            Err(_) => continue,
        };
        let full = normalize_zip_name(entry.name());
        if !under_prefix(&full, prefix) {
            continue;
        }
        let relative_raw = &full[prefix.len()..];
        let Some(relative) = safe_relative(relative_raw) else {
            continue;
        };
        let target = destination.join(&relative);
        if entry.is_dir() || full.ends_with('/') {
            fs::create_dir_all(&target)
                .map_err(|error| format!("Could not create {}: {error}", target.display()))?;
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("Could not create {}: {error}", parent.display()))?;
        }
        let mut output = fs::File::create(&target)
            .map_err(|error| format!("Could not create {}: {error}", target.display()))?;
        let mut buffer = [0u8; 64 * 1024];
        loop {
            let read = entry
                .read(&mut buffer)
                .map_err(|error| format!("Could not read the zip: {error}"))?;
            if read == 0 {
                break;
            }
            output
                .write_all(&buffer[..read])
                .map_err(|error| format!("Could not write {}: {error}", target.display()))?;
            done += read as u64;
            progress(done, total.max(1));
        }
    }
    Ok(())
}

fn under_prefix(name: &str, prefix: &str) -> bool {
    prefix.is_empty() || name.starts_with(prefix)
}

fn safe_relative(name: &str) -> Option<PathBuf> {
    let mut path = PathBuf::new();
    for part in name.replace('\\', "/").split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." || part.contains(':') {
            return None;
        }
        path.push(part);
    }
    if path.as_os_str().is_empty() {
        None
    } else {
        Some(path)
    }
}

/// A Windows-safe folder name that still looks like the world's own folder.
pub fn safe_world_name(name: &str) -> String {
    let mut out = String::new();
    for ch in name.trim().chars() {
        if ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
            out.push('_');
        } else {
            out.push(ch);
        }
    }
    while out.ends_with([' ', '.']) {
        out.pop();
    }
    if out.is_empty() {
        out = "world".to_string();
    }
    out.chars().take(80).collect()
}

/// Picks a name that does not exist in `server_dir`. Windows compares names
/// without case, so this check does too.
pub fn unique_world_name(server_dir: &Path, base: &str) -> String {
    let base = safe_world_name(base);
    let mut suffix = 1;
    loop {
        let candidate = if suffix == 1 {
            base.clone()
        } else {
            format!("{base}-{suffix}")
        };
        if !world_name_exists(server_dir, &candidate) {
            return candidate;
        }
        suffix += 1;
    }
}

fn world_name_exists(server_dir: &Path, name: &str) -> bool {
    let Ok(entries) = fs::read_dir(server_dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        entry
            .file_name()
            .to_string_lossy()
            .eq_ignore_ascii_case(name)
    })
}

/// The version of the world a server folder currently uses. Reads the
/// `level-name` property, then that world's `level.dat`.
pub fn world_version(server_dir: &Path) -> Option<String> {
    let props = Properties::load(server_dir);
    let name = props.get("level-name").unwrap_or("world");
    read_level_dat(&server_dir.join(name).join("level.dat"))
        .and_then(|info| info.version)
        .and_then(|version| clean_level_name(&version))
}

/// True when `world` is newer than `server`. Both are plain version names such
/// as `1.21.4` or `26.4`; an unparseable name never produces a warning.
pub fn version_is_newer(world: &str, server: &str) -> bool {
    match (version_parts(world), version_parts(server)) {
        (Some(world), Some(server)) => world > server,
        _ => false,
    }
}

fn version_parts(version: &str) -> Option<Vec<u64>> {
    let version = version.trim().trim_start_matches('v');
    let core = version.split(['-', '+']).next()?.trim();
    if core.is_empty() {
        return None;
    }
    let parts = core
        .split('.')
        .map(|part| part.parse::<u64>().ok())
        .collect::<Option<Vec<_>>>()?;
    (!parts.is_empty()).then_some(parts)
}

/// Writes the keys that keep the imported terrain. The world's own
/// `level.dat` is the source of terrain; these values only stop the server
/// from choosing a generator or seed for the folder.
pub fn neutralise_properties(dir: &Path, level_name: &str) -> Result<(), String> {
    let mut props = Properties::load(dir);
    props.set("level-name", level_name);
    props.set("level-type", "minecraft:normal");
    props.set("generator-settings", "");
    props.set("level-seed", "");
    props
        .save(dir)
        .map_err(|error| format!("Could not write server.properties: {error}"))
}

/// Turns the whitelist on and adds one player. The UUID is supplied by the
/// caller so a test never needs the network.
pub fn write_whitelist(dir: &Path, name: &str, uuid: &str) -> Result<(), String> {
    let name = name.trim();
    if !valid_player_name(name) {
        return Err(
            "The whitelist name must use 1 to 16 letters, digits or underscores.".to_string(),
        );
    }
    let path = dir.join("whitelist.json");
    let mut entries: Vec<Value> = match fs::read_to_string(&path) {
        Ok(text) if text.trim().is_empty() => Vec::new(),
        Ok(text) => serde_json::from_str(&text).map_err(|error| {
            format!(
                "whitelist.json in {} is not valid JSON: {error}",
                dir.display()
            )
        })?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(format!("Could not read whitelist.json: {error}")),
    };
    if !entries.iter().any(|entry| {
        entry
            .get("name")
            .and_then(Value::as_str)
            .is_some_and(|existing| existing.eq_ignore_ascii_case(name))
    }) {
        entries.push(serde_json::json!({ "uuid": uuid, "name": name }));
    }
    let text = serde_json::to_string_pretty(&entries)
        .map_err(|error| format!("Could not encode whitelist.json: {error}"))?;
    fs::write(&path, text)
        .map_err(|error| format!("Could not write {}: {error}", path.display()))?;
    let mut props = Properties::load(dir);
    props.set("white-list", "true");
    props
        .save(dir)
        .map_err(|error| format!("Could not enable the whitelist: {error}"))
}

pub fn valid_player_name(name: &str) -> bool {
    (1..=16).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LevelInfo {
    pub name: Option<String>,
    pub version: Option<String>,
}

/// Reads `Data.LevelName` and `Data.Version.Name` from a gzip or raw NBT
/// `level.dat`. Older worlds have no Version compound; their version is None.
pub fn level_info_from_bytes(bytes: &[u8]) -> Option<LevelInfo> {
    let raw = if bytes.starts_with(&[0x1f, 0x8b]) {
        let mut decoder = GzDecoder::new(bytes).take(64 * 1024 * 1024);
        let mut out = Vec::new();
        decoder.read_to_end(&mut out).ok()?;
        out
    } else {
        bytes.to_vec()
    };
    nbt_level_info(&raw)
}

pub fn level_name_from_bytes(bytes: &[u8]) -> Option<String> {
    level_info_from_bytes(bytes).and_then(|info| info.name)
}

fn nbt_level_info(data: &[u8]) -> Option<LevelInfo> {
    let mut reader = NbtReader {
        data,
        pos: 0,
        tags: 0,
    };
    if reader.u8().ok()? != 10 {
        return None;
    }
    reader.string().ok()?;
    let mut info = LevelInfo::default();
    reader.compound(1, &mut info, false).ok()?;
    Some(info)
}

struct NbtReader<'a> {
    data: &'a [u8],
    pos: usize,
    tags: u32,
}

impl NbtReader<'_> {
    fn take(&mut self, len: usize) -> Result<&[u8], ()> {
        let end = self.pos.checked_add(len).ok_or(())?;
        if end > self.data.len() {
            return Err(());
        }
        let bytes = &self.data[self.pos..end];
        self.pos = end;
        Ok(bytes)
    }

    fn u8(&mut self) -> Result<u8, ()> {
        Ok(self.take(1)?[0])
    }

    fn i16(&mut self) -> Result<i16, ()> {
        Ok(i16::from_be_bytes(
            self.take(2)?.try_into().map_err(|_| ())?,
        ))
    }

    fn i32(&mut self) -> Result<i32, ()> {
        Ok(i32::from_be_bytes(
            self.take(4)?.try_into().map_err(|_| ())?,
        ))
    }

    fn string(&mut self) -> Result<String, ()> {
        let len = self.i16()?;
        if len < 0 || len as usize > 1024 * 1024 {
            return Err(());
        }
        let bytes = self.take(len as usize)?;
        Ok(String::from_utf8_lossy(bytes).into_owned())
    }

    fn compound(&mut self, depth: u8, info: &mut LevelInfo, in_version: bool) -> Result<(), ()> {
        if depth > 64 {
            return Err(());
        }
        loop {
            let kind = self.u8()?;
            if kind == 0 {
                return Ok(());
            }
            self.tags = self.tags.saturating_add(1);
            if self.tags > 1_000_000 {
                return Err(());
            }
            let name = self.string()?;
            if kind == 8 {
                let value = self.string()?;
                if name == "LevelName" && info.name.is_none() && !value.trim().is_empty() {
                    info.name = Some(value);
                } else if in_version
                    && name == "Name"
                    && info.version.is_none()
                    && !value.trim().is_empty()
                {
                    info.version = Some(value);
                }
            } else if kind == 10 {
                self.compound(depth + 1, info, in_version || name == "Version")?;
            } else {
                self.payload(kind, depth + 1, info, in_version)?;
            }
        }
    }

    fn payload(
        &mut self,
        kind: u8,
        depth: u8,
        info: &mut LevelInfo,
        in_version: bool,
    ) -> Result<(), ()> {
        match kind {
            1 => self.take(1).map(|_| ()),
            2 => self.take(2).map(|_| ()),
            3 | 5 => self.take(4).map(|_| ()),
            4 | 6 => self.take(8).map(|_| ()),
            7 => {
                let len = self.i32()?;
                if len < 0 {
                    return Err(());
                }
                self.take(len as usize).map(|_| ())
            }
            8 => self.string().map(|_| ()),
            9 => {
                let element = self.u8()?;
                let len = self.i32()?;
                if !(0..=1_000_000).contains(&len) {
                    return Err(());
                }
                for _ in 0..len {
                    self.payload(element, depth + 1, info, in_version)?;
                }
                Ok(())
            }
            10 => self.compound(depth + 1, info, in_version),
            11 => {
                let len = self.i32()?;
                if len < 0 {
                    return Err(());
                }
                self.take((len as usize).checked_mul(4).ok_or(())?)
                    .map(|_| ())
            }
            12 => {
                let len = self.i32()?;
                if len < 0 {
                    return Err(());
                }
                self.take((len as usize).checked_mul(8).ok_or(())?)
                    .map(|_| ())
            }
            _ => Err(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use zip::write::SimpleFileOptions;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "crafthost-world-import-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn level_dat(name: &str) -> Vec<u8> {
        level_dat_with_version(name, None)
    }

    fn level_dat_with_version(name: &str, version: Option<&str>) -> Vec<u8> {
        let mut nbt = vec![10, 0, 0];
        nbt.extend([10, 0, 4]);
        nbt.extend(b"Data");
        nbt.extend([8, 0, 9]);
        nbt.extend(b"LevelName");
        let bytes = name.as_bytes();
        nbt.extend((bytes.len() as u16).to_be_bytes());
        nbt.extend(bytes);
        if let Some(version) = version {
            nbt.extend([10, 0, 7]);
            nbt.extend(b"Version");
            nbt.extend([8, 0, 4]);
            nbt.extend(b"Name");
            let bytes = version.as_bytes();
            nbt.extend((bytes.len() as u16).to_be_bytes());
            nbt.extend(bytes);
            nbt.push(0);
        }
        nbt.push(0);
        nbt.push(0);
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&nbt).unwrap();
        encoder.finish().unwrap()
    }

    fn write_world(dir: &Path, level_name: &str) {
        fs::create_dir_all(dir.join("region")).unwrap();
        fs::write(dir.join("level.dat"), level_dat(level_name)).unwrap();
        fs::write(dir.join("region/r.0.0.mca"), b"terrain").unwrap();
    }

    fn zip_world(path: &Path, entries: &[(&str, &[u8])]) {
        let file = fs::File::create(path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        for (name, bytes) in entries {
            zip.start_file(*name, SimpleFileOptions::default()).unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap();
    }

    #[test]
    fn reads_the_world_name_from_gzip_and_raw_level_dat() {
        assert_eq!(
            level_name_from_bytes(&level_dat("My Own World")).as_deref(),
            Some("My Own World")
        );
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&[10, 0, 0, 0]).unwrap();
        assert_eq!(level_name_from_bytes(&encoder.finish().unwrap()), None);
    }

    #[test]
    fn reads_the_world_version_from_level_dat_and_compares_it() {
        let info = level_info_from_bytes(&level_dat_with_version("April", Some("26.4"))).unwrap();
        assert_eq!(info.name.as_deref(), Some("April"));
        assert_eq!(info.version.as_deref(), Some("26.4"));
        assert!(version_is_newer("26.4", "26.3"));
        assert!(version_is_newer("1.21.4", "1.21.3"));
        assert!(!version_is_newer("26.3", "26.4"));
        assert!(!version_is_newer("26.4", "26.4"));
        assert!(!version_is_newer("unknown", "26.3"));
    }

    #[test]
    fn world_version_reads_the_current_world_named_in_server_properties() {
        let root = scratch("server-version");
        fs::create_dir_all(root.join("April/region")).unwrap();
        fs::write(
            root.join("April/level.dat"),
            level_dat_with_version("April", Some("26.4")),
        )
        .unwrap();
        let mut props = Properties::load(&root);
        props.set("level-name", "April");
        props.save(&root).unwrap();
        assert_eq!(world_version(&root).as_deref(), Some("26.4"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_world_folder_is_one_world_and_keeps_its_folder_name() {
        let root = scratch("one");
        let world = root.join("April World");
        write_world(&world, "April");
        let found = scan(&world).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].folder_name, "April World");
        assert_eq!(found[0].level_name, "April");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_saves_folder_with_two_worlds_lists_both() {
        let root = scratch("saves");
        write_world(&root.join("saves/First"), "First world");
        write_world(&root.join("saves/Second"), "Second world");
        let found = scan(&root).unwrap();
        assert_eq!(found.len(), 2);
        let first = found
            .iter()
            .find(|world| world.folder_name == "First")
            .unwrap();
        assert_eq!(first.level_name, "First world");
        let second = found
            .iter()
            .find(|world| world.folder_name == "Second")
            .unwrap();
        assert_eq!(second.level_name, "Second world");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_folder_without_level_dat_says_so_plainly() {
        let root = scratch("missing");
        fs::create_dir_all(root.join("not-a-world")).unwrap();
        let error = scan(&root).unwrap_err();
        assert!(error.contains("No level.dat"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_zip_of_a_world_is_one_world_and_copies_to_a_new_name() {
        let root = scratch("zip");
        let archive = root.join("April.zip");
        zip_world(
            &archive,
            &[
                ("April/level.dat", &level_dat("April")),
                ("April/region/r.0.0.mca", b"terrain"),
            ],
        );
        let found = scan(&archive).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].folder_name, "April");
        assert_eq!(found[0].level_name, "April");

        let server = root.join("server");
        fs::create_dir_all(&server).unwrap();
        let mut last = (0, 0);
        let installed = install(&found[0], &server, &mut |done, total| {
            last = (done, total);
        })
        .unwrap();
        assert_eq!(installed.name, "April");
        assert!(installed.path.join("level.dat").is_file());
        assert!(installed.path.join("region/r.0.0.mca").is_file());
        assert!(last.1 > 0);
        assert!(archive.is_file(), "the picked zip stays where it was");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_zip_with_level_dat_at_its_root_is_one_world() {
        let root = scratch("zip-root");
        let archive = root.join("RootWorld.zip");
        zip_world(
            &archive,
            &[
                ("level.dat", &level_dat("Root world")),
                ("region/r.0.0.mca", b"terrain"),
            ],
        );
        let found = scan(&archive).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].folder_name, "RootWorld");
        assert_eq!(found[0].level_name, "Root world");
        let server = root.join("server");
        fs::create_dir_all(&server).unwrap();
        let installed = install(&found[0], &server, &mut |_, _| {}).unwrap();
        assert!(installed.path.join("level.dat").is_file());
        assert!(installed.path.join("region/r.0.0.mca").is_file());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_zip_without_level_dat_says_so_plainly() {
        let root = scratch("zip-missing");
        let archive = root.join("empty.zip");
        zip_world(&archive, &[("readme.txt", b"no world")]);
        let error = scan(&archive).unwrap_err();
        assert!(error.contains("No level.dat"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_zip_with_two_worlds_lists_both() {
        let root = scratch("zip-saves");
        let archive = root.join("saves.zip");
        zip_world(
            &archive,
            &[
                ("saves/First/level.dat", &level_dat("First world")),
                ("saves/Second/level.dat", &level_dat("Second world")),
            ],
        );
        let found = scan(&archive).unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].level_name, "First world");
        assert_eq!(found[1].level_name, "Second world");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_collision_gets_a_suffix_and_the_existing_world_is_untouched() {
        let root = scratch("collision");
        let source = root.join("source/April");
        write_world(&source, "April");
        let server = root.join("server");
        fs::create_dir_all(server.join("April")).unwrap();
        fs::write(server.join("April/keep.txt"), b"old").unwrap();

        let found = scan(&source).unwrap();
        let installed = install(&found[0], &server, &mut |_, _| {}).unwrap();
        assert_eq!(installed.name, "April-2");
        assert_eq!(
            fs::read(server.join("April/keep.txt")).unwrap(),
            b"old",
            "the existing world must not be overwritten"
        );
        assert!(installed.path.join("level.dat").is_file());
        assert_eq!(
            fs::read(source.join("region/r.0.0.mca")).unwrap(),
            b"terrain"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn neutral_properties_name_the_imported_world_and_keep_the_terrain() {
        let root = scratch("props");
        fs::write(
            root.join("server.properties"),
            "server-port=25565\nlevel-name=old\nlevel-type=flat\ngenerator-settings={\"x\":1}\nlevel-seed=42\n",
        )
        .unwrap();
        neutralise_properties(&root, "April World").unwrap();
        let props = Properties::load(&root);
        assert_eq!(props.get("level-name"), Some("April World"));
        assert_eq!(props.get("level-type"), Some("minecraft:normal"));
        assert_eq!(props.get("generator-settings"), Some(""));
        assert_eq!(props.get("level-seed"), Some(""));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_whitelist_entry_and_the_on_switch_are_written() {
        let root = scratch("whitelist");
        fs::create_dir_all(&root).unwrap();
        write_whitelist(&root, "Steve", "b50ad385-829d-3141-a216-7e7d7539ba7f").unwrap();
        let props = Properties::load(&root);
        assert_eq!(props.get("white-list"), Some("true"));
        let text = fs::read_to_string(root.join("whitelist.json")).unwrap();
        let entries: Vec<Value> = serde_json::from_str(&text).unwrap();
        assert_eq!(entries[0]["name"], "Steve");
        assert_eq!(entries[0]["uuid"], "b50ad385-829d-3141-a216-7e7d7539ba7f");
        assert!(!valid_player_name("two words"));
        let _ = fs::remove_dir_all(&root);
    }
}
