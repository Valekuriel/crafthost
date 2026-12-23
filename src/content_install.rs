//! Safe installation of browsed server content and the resource-pack
//! properties it needs.
//!
//! This module is deliberately offline and path-only. A caller downloads a
//! file to a temporary path, then passes it to [`install_file`]. The file is
//! validated, copied through a temporary name and moved into place. The source
//! of the file (Modrinth today) is not part of this layer.

use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::minecraft::Properties;

/// A kind of content the browser can install into a server.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallContentKind {
    Mods,
    Plugins,
    DataPacks,
    ResourcePacks,
    Modpacks,
    Shaders,
}

impl InstallContentKind {
    /// The server folder for this content type. Modpacks and shaders are
    /// client-side and have no honest server destination.
    ///
    /// Data packs use Minecraft's standard `<world>/datapacks/` path. The
    /// browser label is still `datapacks/<world>/datapacks/` because that is
    /// the hierarchy the owner asked to show; the real files live in the world
    /// folder where Minecraft reads them.
    pub fn server_folder(self, root: &Path, world: &str) -> Result<PathBuf, String> {
        match self {
            Self::Mods => Ok(root.join("mods")),
            Self::Plugins => Ok(root.join("plugins")),
            Self::DataPacks => {
                let world = safe_component(world).map_err(|error| {
                    format!("The world folder is not safe to install into: {error}")
                })?;
                Ok(root.join(world).join("datapacks"))
            }
            Self::ResourcePacks => Ok(root.join("resourcepacks")),
            Self::Modpacks => Err(
                "Modpacks are client-side packs. Crafthost does not install them into a server folder."
                    .to_string(),
            ),
            Self::Shaders => Err(
                "Shaders are client-side. Crafthost does not install them into a server folder."
                    .to_string(),
            ),
        }
    }

    /// The human label for the folder. This is separate from the real path
    /// above because the owner asked for the world to be visible for data packs.
    pub fn folder_label(self, world: &str) -> String {
        match self {
            Self::Mods => "mods/".to_string(),
            Self::Plugins => "plugins/".to_string(),
            Self::DataPacks => format!("datapacks/{world}/datapacks/"),
            Self::ResourcePacks => "resourcepacks/".to_string(),
            Self::Modpacks => "client-side modpack".to_string(),
            Self::Shaders => "client-side shaders".to_string(),
        }
    }

    pub fn accepts_extension(self, extension: &str) -> bool {
        match self {
            Self::Mods | Self::Plugins => extension.eq_ignore_ascii_case("jar"),
            Self::DataPacks | Self::ResourcePacks => extension.eq_ignore_ascii_case("zip"),
            Self::Modpacks | Self::Shaders => false,
        }
    }

    pub fn can_install_to_server(self) -> bool {
        matches!(
            self,
            Self::Mods | Self::Plugins | Self::DataPacks | Self::ResourcePacks
        )
    }
}

/// A downloaded file larger than this is refused before it can be copied.
pub const MAX_INSTALL_BYTES: u64 = 250 * 1024 * 1024;

/// One installed project, saved next to the app data so a restart can show
/// what is really installed instead of guessing from a file name.
/// One required Modrinth dependency stored with an install record so server
/// start can report a missing dependency or a wrong dependency version.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequiredDependency {
    #[serde(default)]
    pub project_id: String,
    #[serde(default)]
    pub version_id: Option<String>,
    #[serde(default)]
    pub slug: String,
    #[serde(default)]
    pub title: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallRecord {
    pub project_id: String,
    pub slug: String,
    pub title: String,
    pub version_id: String,
    pub version_number: String,
    pub game_version: String,
    pub loader: String,
    pub kind: InstallContentKind,
    pub file_name: String,
    pub installed_at_unix: u64,
    /// Required dependencies declared by the installed version. Older records
    /// do not have this field and load as an empty list.
    #[serde(default)]
    pub required_dependencies: Vec<RequiredDependency>,
}

/// Validates and returns one safe file name. Invalid characters are replaced,
/// never used as a path. The result is always one direct child of a content
/// folder.
pub fn sanitize_install_name(raw: &str) -> Result<String, String> {
    let mut cleaned = String::with_capacity(raw.len());
    for character in raw.trim().chars() {
        if character.is_control()
            || matches!(
                character,
                '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'
            )
        {
            cleaned.push('_');
        } else {
            cleaned.push(character);
        }
    }
    let cleaned = cleaned
        .trim()
        .trim_end_matches([' ', '.'])
        .trim()
        .to_string();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        return Err("The file name is empty after cleaning.".to_string());
    }
    let stem = cleaned
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end_matches([' ', '.']);
    if is_reserved_name(stem) {
        return Err(format!("{cleaned} is a reserved Windows file name."));
    }
    if Path::new(&cleaned).components().count() != 1
        || !matches!(
            Path::new(&cleaned).components().next(),
            Some(Component::Normal(_))
        )
    {
        return Err("The file name is not one file inside the content folder.".to_string());
    }
    Ok(cleaned)
}

fn is_reserved_name(stem: &str) -> bool {
    let stem = stem.trim().to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit())
}

fn safe_component(value: &str) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty() || value == "." || value == ".." {
        return Err("the name is empty or is a parent path".to_string());
    }
    if value.contains(['/', '\\']) || value.chars().any(|character| character.is_control()) {
        return Err("the name contains a path separator".to_string());
    }
    let path = Path::new(value);
    if path.components().count() != 1
        || !matches!(path.components().next(), Some(Component::Normal(_)))
    {
        return Err("the name is not one folder".to_string());
    }
    if is_reserved_name(value.split('.').next().unwrap_or("")) {
        return Err("the name is reserved by Windows".to_string());
    }
    Ok(value.to_string())
}

/// Copies a downloaded archive into the server. The copy uses a temporary file
/// in the target folder, so a crash or a failed write never leaves a partial
/// plugin, mod, data pack or resource pack behind.
pub fn install_file(
    source: &Path,
    root: &Path,
    kind: InstallContentKind,
    world: &str,
    raw_name: &str,
    overwrite: bool,
) -> Result<PathBuf, String> {
    if !kind.can_install_to_server() {
        return Err(format!(
            "{} is client-side and has no server install folder.",
            kind.folder_label(world)
        ));
    }
    let name = sanitize_install_name(raw_name)?;
    let extension = Path::new(&name)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("");
    if !kind.accepts_extension(extension) {
        return Err(format!(
            "{name} is not the right archive type for {}.",
            kind.folder_label(world)
        ));
    }
    let metadata = fs::metadata(source)
        .map_err(|error| format!("Could not read {}: {error}", source.display()))?;
    if !metadata.is_file() {
        return Err(format!("{} is not a file.", source.display()));
    }
    if metadata.len() > MAX_INSTALL_BYTES {
        return Err(format!(
            "{} is larger than the {} MiB install limit.",
            source.display(),
            MAX_INSTALL_BYTES / (1024 * 1024)
        ));
    }
    check_archive(source)?;

    let folder = kind.server_folder(root, world)?;
    fs::create_dir_all(&folder)
        .map_err(|error| format!("Could not create {}: {error}", folder.display()))?;
    let target = folder.join(&name);
    if target.is_dir() {
        return Err(format!("{} is a folder, not a file.", target.display()));
    }
    if target.exists() && !overwrite {
        return Err(format!(
            "{} already exists. Choose Replace to overwrite it.",
            target.display()
        ));
    }

    let temp = folder.join(format!(
        ".crafthost-install-{}-{}.tmp",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    fs::copy(source, &temp)
        .map_err(|error| format!("Could not copy {}: {error}", source.display()))?;
    let result = if target.exists() {
        replace_file(&temp, &target)
    } else {
        fs::rename(&temp, &target)
            .map_err(|error| format!("Could not finish {}: {error}", target.display()))
    };
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result?;
    Ok(target)
}

fn check_archive(path: &Path) -> Result<(), String> {
    let mut file = fs::File::open(path)
        .map_err(|error| format!("Could not read {}: {error}", path.display()))?;
    let mut header = [0u8; 4];
    let read = file
        .read(&mut header)
        .map_err(|error| format!("Could not read {}: {error}", path.display()))?;
    if read < 4 || &header[..2] != b"PK" {
        return Err(format!(
            "{} is not a valid JAR or ZIP archive.",
            path.display()
        ));
    }
    Ok(())
}

/// Windows does not let `rename` replace an existing file. Move the old file
/// aside, put the new one in place, and restore the old one if that fails.
pub(crate) fn replace_file(temp: &Path, target: &Path) -> Result<(), String> {
    let backup = target.with_extension(format!(
        "crafthost-old-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    fs::rename(target, &backup)
        .map_err(|error| format!("Could not replace {}: {error}", target.display()))?;
    match fs::rename(temp, target) {
        Ok(()) => {
            let _ = fs::remove_file(&backup);
            Ok(())
        }
        Err(error) => {
            let _ = fs::rename(&backup, target);
            Err(format!("Could not replace {}: {error}", target.display()))
        }
    }
}

/// SHA-1 of a byte slice, lower-case hex. The browser uses this only for the
/// real `resource-pack-sha1` property.
pub fn sha1_hex_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha1::new();
    hasher.update(bytes);
    hex(&hasher.finish())
}

/// SHA-1 of a file, read in chunks so a 250 MiB pack is not loaded at once.
pub fn sha1_file(path: &Path) -> Result<String, String> {
    let mut file = fs::File::open(path)
        .map_err(|error| format!("Could not read {}: {error}", path.display()))?;
    let mut hasher = Sha1::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("Could not read {}: {error}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex(&hasher.finish()))
}

/// Writes the three resource-pack properties. The URL must be public: a
/// localhost address is refused instead of being written as if other players
/// could reach it.
pub fn serve_resource_pack(
    server_dir: &Path,
    file_name: &str,
    public_url: &str,
    require: bool,
) -> Result<ResourcePackWrite, String> {
    let name = sanitize_install_name(file_name)?;
    if !name.to_ascii_lowercase().ends_with(".zip") {
        return Err("A resource pack must be a .zip file.".to_string());
    }
    let path = server_dir.join("resourcepacks").join(&name);
    if !path.is_file() {
        return Err(format!(
            "{} is not in the resourcepacks folder.",
            path.display()
        ));
    }
    let url = validate_public_url(public_url)?;
    let sha1 = sha1_file(&path)?;
    let mut properties = Properties::load(server_dir);
    properties.set("resource-pack", url.clone());
    properties.set("resource-pack-sha1", sha1.clone());
    properties.set_bool("require-resource-pack", require);
    properties
        .save(server_dir)
        .map_err(|error| format!("Could not write server.properties: {error}"))?;
    Ok(ResourcePackWrite { url, sha1, require })
}

/// The result of a successful resource-pack write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourcePackWrite {
    pub url: String,
    pub sha1: String,
    pub require: bool,
}

/// True for a link that only reaches this computer. A pack URL like this is
/// useful only for a client on this machine, so it is accepted only after the
/// owner chose local-only sharing.
pub fn is_loopback_url(value: &str) -> bool {
    let lower = value.trim().to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return false;
    }
    let Some((_, after)) = value.trim().split_once("://") else {
        return false;
    };
    let authority = after.split(['/', '?', '#']).next().unwrap_or("").trim();
    let host_port = authority
        .rsplit_once('@')
        .map(|(_, host)| host)
        .unwrap_or(authority);
    let host = if let Some(inside) = host_port.strip_prefix('[') {
        inside.split(']').next().unwrap_or("")
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    matches!(
        host.trim().to_ascii_lowercase().as_str(),
        "127.0.0.1" | "::1" | "localhost"
    )
}

/// Accepts only an absolute HTTP(S) URL with a host that is not loopback.
/// Returns the trimmed URL so the caller writes exactly what was validated.
pub fn validate_public_url(value: &str) -> Result<String, String> {
    let value = value.trim();
    let lower = value.to_ascii_lowercase();
    if !(lower.starts_with("https://") || lower.starts_with("http://")) {
        return Err("Enter a full http:// or https:// URL.".to_string());
    }
    let authority = value
        .split_once("://")
        .map(|(_, after)| after)
        .unwrap_or("")
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .trim();
    if authority.is_empty() {
        return Err("The URL has no host.".to_string());
    }
    let host_port = authority
        .rsplit_once('@')
        .map(|(_, host)| host)
        .unwrap_or(authority);
    let host = if let Some(inside) = host_port.strip_prefix('[') {
        inside.split(']').next().unwrap_or("")
    } else {
        host_port.split(':').next().unwrap_or("")
    }
    .to_ascii_lowercase();
    if host.is_empty() {
        return Err("The URL has no host.".to_string());
    }
    if host == "localhost"
        || host.ends_with(".localhost")
        || host == "127.0.0.1"
        || host == "0.0.0.0"
        || host == "::1"
        || host == "::ffff:127.0.0.1"
    {
        return Err(
            "That URL only works on this computer. Players outside it cannot download the pack."
                .to_string(),
        );
    }
    Ok(value.to_string())
}

/// Path for a server's installed-content record. The caller supplies the app
/// data folder so this module owns no global paths.
pub fn metadata_path(app_data: &Path, server_id: &str) -> PathBuf {
    app_data
        .join("installed-content")
        .join(format!("{}.json", safe_file_stem(server_id)))
}

fn safe_file_stem(value: &str) -> String {
    value
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_') {
                character
            } else {
                '_'
            }
        })
        .collect()
}

/// Reads the saved install records. A missing or unreadable file is an empty
/// list; the caller can still scan the real folder.
pub fn load_records(path: &Path) -> Vec<InstallRecord> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

/// Saves the complete record list through a temporary file and a rename.
pub fn save_records(path: &Path, records: &[InstallRecord]) -> Result<(), String> {
    let Some(parent) = path.parent() else {
        return Err("The install record path has no folder.".to_string());
    };
    fs::create_dir_all(parent)
        .map_err(|error| format!("Could not create {}: {error}", parent.display()))?;
    let text = serde_json::to_string_pretty(records)
        .map_err(|error| format!("Could not encode install records: {error}"))?;
    let temp = path.with_extension(format!(
        "tmp-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    fs::write(&temp, text)
        .map_err(|error| format!("Could not write {}: {error}", temp.display()))?;
    let result = fs::rename(&temp, path).or_else(|_| {
        // Windows rename cannot replace a file. Remove the old file only when
        // the caller is replacing a record.
        if path.exists() {
            fs::remove_file(path)?;
            fs::rename(&temp, path)
        } else {
            Err(std::io::Error::other("rename failed"))
        }
    });
    if result.is_err() {
        let _ = fs::remove_file(&temp);
        return Err(format!(
            "Could not replace {} with the new install records.",
            path.display()
        ));
    }
    Ok(())
}

/// Adds or replaces the record for one project and kind, then saves the list.
pub fn record_install(path: &Path, record: InstallRecord) -> Result<(), String> {
    let mut records = load_records(path);
    records.retain(|existing| {
        !(existing.slug.eq_ignore_ascii_case(&record.slug) && existing.kind == record.kind)
    });
    records.push(record);
    save_records(path, &records)
}

/// Removes one project's record. A missing record is not an error.
pub fn remove_record(path: &Path, slug: &str, kind: InstallContentKind) -> Result<(), String> {
    let mut records = load_records(path);
    let before = records.len();
    records.retain(|existing| !(existing.slug.eq_ignore_ascii_case(slug) && existing.kind == kind));
    if records.len() == before {
        return Ok(());
    }
    save_records(path, &records)
}

/// The unix timestamp used in an [`InstallRecord`].
pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

struct Sha1 {
    state: [u32; 5],
    length: u64,
    buffer: [u8; 64],
    buffered: usize,
}

impl Sha1 {
    fn new() -> Self {
        Self {
            state: [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0],
            length: 0,
            buffer: [0; 64],
            buffered: 0,
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.length = self.length.wrapping_add(data.len() as u64);
        if self.buffered > 0 {
            let take = (64 - self.buffered).min(data.len());
            self.buffer[self.buffered..self.buffered + take].copy_from_slice(&data[..take]);
            self.buffered += take;
            data = &data[take..];
            if self.buffered == 64 {
                let block = self.buffer;
                self.compress(&block);
                self.buffered = 0;
            }
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            self.compress(&block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buffer[..data.len()].copy_from_slice(data);
            self.buffered = data.len();
        }
    }

    fn finish(mut self) -> [u8; 20] {
        let bit_length = self.length.wrapping_mul(8);
        self.buffer[self.buffered] = 0x80;
        self.buffered += 1;
        if self.buffered > 56 {
            self.buffer[self.buffered..].fill(0);
            let block = self.buffer;
            self.compress(&block);
            self.buffered = 0;
        }
        self.buffer[self.buffered..56].fill(0);
        self.buffer[56..64].copy_from_slice(&bit_length.to_be_bytes());
        let block = self.buffer;
        self.compress(&block);
        let mut out = [0u8; 20];
        for (index, word) in self.state.iter().enumerate() {
            out[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut words = [0u32; 80];
        for index in 0..16 {
            words[index] = u32::from_be_bytes([
                block[index * 4],
                block[index * 4 + 1],
                block[index * 4 + 2],
                block[index * 4 + 3],
            ]);
        }
        for index in 16..80 {
            words[index] =
                (words[index - 3] ^ words[index - 8] ^ words[index - 14] ^ words[index - 16])
                    .rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = self.state;
        for (index, word) in words.iter().enumerate() {
            let (f, k) = match index {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn a_loopback_pack_link_is_recognised_and_stays_out_of_the_public_check() {
        for url in [
            "http://127.0.0.1:8080/packs/a/required.zip",
            "http://localhost:1234/packs/a/required.zip",
            "http://[::1]:9/packs/a/required.zip",
        ] {
            assert!(is_loopback_url(url), "{url} must be seen as local");
            assert!(
                validate_public_url(url).is_err(),
                "{url} must not pass the public-URL check"
            );
        }
        assert!(!is_loopback_url("http://192.168.1.5:8080/x"));
        assert!(!is_loopback_url("http://example.com/127.0.0.1"));
        assert!(!is_loopback_url("ftp://127.0.0.1/x"));
    }

    fn scratch(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "crafthost-content-{name}-{}-{nanos}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    fn zip_bytes(label: &str) -> Vec<u8> {
        let mut bytes = b"PK\x03\x04".to_vec();
        bytes.extend_from_slice(label.as_bytes());
        bytes
    }

    #[test]
    fn each_kind_maps_to_its_real_server_folder() {
        let root = Path::new("C:/server");
        assert_eq!(
            InstallContentKind::Mods
                .server_folder(root, "world")
                .unwrap(),
            root.join("mods")
        );
        assert_eq!(
            InstallContentKind::Plugins
                .server_folder(root, "world")
                .unwrap(),
            root.join("plugins")
        );
        assert_eq!(
            InstallContentKind::DataPacks
                .server_folder(root, "My World")
                .unwrap(),
            root.join("My World").join("datapacks")
        );
        assert_eq!(
            InstallContentKind::ResourcePacks
                .server_folder(root, "world")
                .unwrap(),
            root.join("resourcepacks")
        );
        assert!(InstallContentKind::Modpacks
            .server_folder(root, "world")
            .is_err());
        assert!(InstallContentKind::Shaders
            .server_folder(root, "world")
            .is_err());
    }

    #[test]
    fn unsafe_names_are_refused_or_cleaned() {
        assert_eq!(sanitize_install_name("../Evil.jar").unwrap(), ".._Evil.jar");
        assert_eq!(
            sanitize_install_name("Good Name.jar").unwrap(),
            "Good Name.jar"
        );
        assert!(sanitize_install_name("").is_err());
        assert!(sanitize_install_name(".").is_err());
        assert!(sanitize_install_name("..").is_err());
        assert!(sanitize_install_name("CON.jar").is_err());
        assert!(sanitize_install_name("LPT9.zip").is_err());
        assert!(sanitize_install_name("Folder/Pack.zip").is_ok());
        assert_eq!(
            sanitize_install_name("Folder/Pack.zip").unwrap(),
            "Folder_Pack.zip"
        );
    }

    #[test]
    fn data_pack_world_must_be_one_safe_folder() {
        let root = Path::new("C:/server");
        assert!(InstallContentKind::DataPacks
            .server_folder(root, "../escape")
            .is_err());
        assert!(InstallContentKind::DataPacks
            .server_folder(root, "")
            .is_err());
        assert!(InstallContentKind::DataPacks
            .server_folder(root, "world/nested")
            .is_err());
    }

    #[test]
    fn sha1_known_vectors() {
        assert_eq!(
            sha1_hex_bytes(b""),
            "da39a3ee5e6b4b0d3255bfef95601890afd80709"
        );
        assert_eq!(
            sha1_hex_bytes(b"abc"),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(
            sha1_hex_bytes(b"The quick brown fox jumps over the lazy dog"),
            "2fd4e1c67a2d28fced849ee1bb76e7391b93eb12"
        );
    }

    #[test]
    fn sha1_file_matches_bytes() {
        let root = scratch("sha-file");
        let file = root.join("pack.zip");
        fs::write(&file, zip_bytes("hash me")).unwrap();
        assert_eq!(
            sha1_file(&file).unwrap(),
            sha1_hex_bytes(&fs::read(&file).unwrap())
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn copy_install_refuses_overwrite_and_then_replaces() {
        let root = scratch("copy");
        let source = root.join("source.zip");
        fs::write(&source, zip_bytes("first")).unwrap();
        let installed = install_file(
            &source,
            &root,
            InstallContentKind::Mods,
            "world",
            "Example.zip",
            false,
        )
        .unwrap_err();
        assert!(installed.contains("right archive type"));
        let installed = install_file(
            &source,
            &root,
            InstallContentKind::ResourcePacks,
            "world",
            "Example.zip",
            false,
        )
        .unwrap();
        assert_eq!(installed, root.join("resourcepacks").join("Example.zip"));
        assert_eq!(fs::read(&installed).unwrap(), zip_bytes("first"));
        assert!(install_file(
            &source,
            &root,
            InstallContentKind::ResourcePacks,
            "world",
            "Example.zip",
            false
        )
        .is_err());
        fs::write(&source, zip_bytes("second")).unwrap();
        install_file(
            &source,
            &root,
            InstallContentKind::ResourcePacks,
            "world",
            "Example.zip",
            true,
        )
        .unwrap();
        assert_eq!(fs::read(&installed).unwrap(), zip_bytes("second"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn non_archive_bytes_are_refused_before_the_target_exists() {
        let root = scratch("bad-archive");
        let source = root.join("source.zip");
        fs::write(&source, b"this is not a zip").unwrap();
        assert!(install_file(
            &source,
            &root,
            InstallContentKind::ResourcePacks,
            "world",
            "Bad.zip",
            false
        )
        .is_err());
        assert!(!root.join("resourcepacks/Bad.zip").exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn resource_pack_properties_are_real_and_keep_other_lines() {
        let root = scratch("props");
        fs::create_dir_all(root.join("resourcepacks")).unwrap();
        let pack = root.join("resourcepacks/Pack.zip");
        fs::write(&pack, zip_bytes("pack contents")).unwrap();
        fs::write(
            root.join("server.properties"),
            "# keep this comment\nmotd=Hello\nresource-pack=\nresource-pack-sha1=\nrequire-resource-pack=false\n",
        )
        .unwrap();
        let written = serve_resource_pack(
            &root,
            "Pack.zip",
            "https://example.com/packs/Pack.zip",
            true,
        )
        .unwrap();
        assert_eq!(written.sha1, sha1_file(&pack).unwrap());
        assert!(written.require);
        let text = fs::read_to_string(root.join("server.properties")).unwrap();
        assert!(text.contains("# keep this comment"));
        assert!(text.contains("motd=Hello"));
        assert!(text.contains("resource-pack=https://example.com/packs/Pack.zip"));
        assert!(text.contains(&format!("resource-pack-sha1={}", written.sha1)));
        assert!(text.contains("require-resource-pack=true"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn localhost_and_empty_urls_are_refused() {
        for url in [
            "",
            "http://localhost:8080/pack.zip",
            "http://127.0.0.1/pack.zip",
            "http://[::1]:8080/pack.zip",
            "https://sub.localhost/pack.zip",
            "ftp://example.com/pack.zip",
            "https:///pack.zip",
        ] {
            assert!(validate_public_url(url).is_err(), "{url}");
        }
        assert_eq!(
            validate_public_url(" https://example.com/pack.zip ").unwrap(),
            "https://example.com/pack.zip"
        );
    }

    #[test]
    fn records_round_trip_replace_and_remove() {
        let root = scratch("records");
        let path = root.join("installed-content/server.json");
        let record = InstallRecord {
            project_id: "abc".to_string(),
            slug: "example".to_string(),
            title: "Example".to_string(),
            version_id: "v1".to_string(),
            version_number: "1.0.0".to_string(),
            game_version: "26.4".to_string(),
            loader: "paper".to_string(),
            kind: InstallContentKind::Plugins,
            file_name: "Example.jar".to_string(),
            installed_at_unix: 123,
            required_dependencies: Vec::new(),
        };
        record_install(&path, record.clone()).unwrap();
        assert_eq!(load_records(&path), vec![record.clone()]);
        let mut newer = record.clone();
        newer.version_id = "v2".to_string();
        newer.version_number = "2.0.0".to_string();
        record_install(&path, newer.clone()).unwrap();
        assert_eq!(load_records(&path), vec![newer.clone()]);
        remove_record(&path, "EXAMPLE", InstallContentKind::Plugins).unwrap();
        assert!(load_records(&path).is_empty());
        let _ = fs::remove_dir_all(root);
    }
}
