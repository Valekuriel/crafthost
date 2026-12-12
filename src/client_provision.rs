//! Crafthost's own Minecraft test client.
//!
//! Test join must not depend on which versions the official launcher happened
//! to install. This module provisions one version into Crafthost's own data
//! folder - client jar, libraries, natives and asset objects - and builds the
//! launch arguments for an offline test player. Nothing here reads or writes
//! the official launcher's `.minecraft` tree.
//!
//! Network work is explicit: `provision_into` is the only downloading entry
//! point, and every file is reused when its recorded size already matches.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Mutex, OnceLock};

use serde::{Deserialize, Serialize};

use crate::join::LaunchPlan;
use crate::minecraft;
use crate::model;

pub const CLIENT_ROOT_ENV: &str = "CRAFTHOST_CLIENT_ROOT";
pub const PLAYER_NAME: &str = "CrafthostTest";
const ASSET_BASE: &str = "https://resources.download.minecraft.net";
const DEFAULT_CLIENT_JAR: &str = "client.jar";

/// One download per version folder at a time. Cancelling a job only signals
/// its worker; until that worker stops, a second job must not write the same
/// asset or native files.
static ACTIVE_PROVISIONS: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();

fn active_provisions() -> &'static Mutex<HashSet<PathBuf>> {
    ACTIVE_PROVISIONS.get_or_init(|| Mutex::new(HashSet::new()))
}

struct ProvisionSlot(PathBuf);

impl Drop for ProvisionSlot {
    fn drop(&mut self) {
        if let Ok(mut active) = active_provisions().lock() {
            active.remove(&self.0);
        }
    }
}

fn acquire_slot(
    dir: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<ProvisionSlot, String> {
    loop {
        if let Ok(mut active) = active_provisions().lock() {
            if active.insert(dir.to_path_buf()) {
                return Ok(ProvisionSlot(dir.to_path_buf()));
            }
        }
        check_cancel(cancel)?;
        progress(0.0, "Waiting for another download of this version to stop");
        std::thread::sleep(std::time::Duration::from_millis(150));
    }
}

/// True while a worker still owns this version folder. The UI consults this
/// before deleting files, because the job flag is cleared before the worker has
/// necessarily observed its cancellation.
pub fn is_provisioning(root: &Path, version: &str) -> bool {
    let Ok(dir) = version_dir(root, version) else {
        return false;
    };
    active_provisions()
        .lock()
        .map(|active| active.contains(&dir))
        .unwrap_or(false)
}

/// The asset CDN can be pointed at a local server in tests, so the complete
/// download path is testable without the network.
fn asset_base() -> String {
    std::env::var("CRAFTHOST_ASSET_BASE").unwrap_or_else(|_| ASSET_BASE.to_string())
}

/// The folder Crafthost owns for provisioned test clients.
pub fn client_root() -> PathBuf {
    if let Some(root) = std::env::var_os(CLIENT_ROOT_ENV) {
        if !root.is_empty() {
            return PathBuf::from(root);
        }
    }
    model::data_dir().join("test-clients")
}

/// A version id or a legacy `jar` name is a single path segment, never a path.
fn safe_version_token(value: &str) -> bool {
    if value.is_empty() || value == "." || value == ".." {
        return false;
    }
    if value.contains('/') || value.contains('\\') || value.contains(':') {
        return false;
    }
    let path = Path::new(value);
    !path.is_absolute()
        && path
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
}

/// Resolves `<root>/<version>`, refusing anything that could escape `root`.
/// Minecraft version ids are simple tokens, so separators, drive prefixes and
/// dot segments are always an error rather than something to sanitise.
pub fn version_dir(root: &Path, version: &str) -> Result<PathBuf, String> {
    let version = version.trim();
    if version.is_empty() {
        return Err("Choose a Minecraft version first.".to_string());
    }
    if !safe_version_token(version) {
        return Err(format!(
            "'{version}' is not a usable Minecraft version folder."
        ));
    }
    Ok(root.join(version))
}

fn default_client_jar() -> String {
    DEFAULT_CLIENT_JAR.to_string()
}

fn client_jar_file(dir: &Path, name: &str) -> PathBuf {
    dir.join(name)
}

fn asset_index_file(dir: &Path, id: &str) -> PathBuf {
    dir.join("assets")
        .join("indexes")
        .join(format!("{id}.json"))
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Provisioned {
    pub version: String,
    pub main_class: String,
    /// Library paths relative to the version folder, in classpath order. The
    /// client jar is added by `launch_plan`, so older ready markers that
    /// already list it stay usable.
    pub classpath: Vec<String>,
    /// File name of the downloaded client jar. Old version metadata can name a
    /// jar different from the version id; ready markers written before this
    /// field existed fall back to `client.jar`.
    #[serde(default = "default_client_jar")]
    pub client_jar: String,
    pub asset_index: String,
    pub java_major: u32,
    pub has_natives: bool,
}

impl Provisioned {
    fn ready_path(dir: &Path) -> PathBuf {
        dir.join("ready.json")
    }

    pub fn client_jar_path(&self, dir: &Path) -> PathBuf {
        client_jar_file(dir, &self.client_jar)
    }

    pub fn client_jar_valid(&self, dir: &Path) -> bool {
        jar_is_valid(&self.client_jar_path(dir))
    }

    fn asset_index_path(&self, dir: &Path) -> PathBuf {
        asset_index_file(dir, &self.asset_index)
    }

    /// Every file the JVM reads from this instance. This is the one list used
    /// before writing the ready marker, before reuse, and before launch.
    fn required_files(&self, dir: &Path) -> Vec<(&'static str, PathBuf)> {
        let mut files = Vec::with_capacity(self.classpath.len() + 2);
        files.push(("client jar", self.client_jar_path(dir)));
        files.extend(
            self.classpath
                .iter()
                .map(|entry| ("library", dir.join(entry))),
        );
        files.push(("asset index", self.asset_index_path(dir)));
        files
    }

    fn missing_required_file(&self, dir: &Path) -> Option<String> {
        if let Some((kind, path)) = self
            .required_files(dir)
            .into_iter()
            .find(|(_, path)| !path.is_file())
        {
            return Some(format!("{kind} missing: {}", path.display()));
        }
        if self.has_natives && !dir.join("natives").is_dir() {
            return Some(format!(
                "natives missing: {}",
                dir.join("natives").display()
            ));
        }
        None
    }

    /// The complete classpath in launch order: the version jar first, then
    /// every library the version metadata listed for this platform.
    fn classpath_files(&self, dir: &Path) -> Vec<PathBuf> {
        let mut files = Vec::with_capacity(self.classpath.len() + 1);
        files.push(self.client_jar_path(dir));
        files.extend(self.classpath.iter().map(|entry| dir.join(entry)));
        files
    }

    /// The launch plan this instance describes. Java is supplied by the app so
    /// a server's already-verified runtime can be reused. Required files are
    /// checked here so a missing client jar or library is a clear Crafthost
    /// error instead of a JVM `ClassNotFoundException`.
    pub fn launch_plan(
        &self,
        dir: &Path,
        java: &Path,
        java_major: Option<u32>,
        address: &str,
        player: &str,
    ) -> Result<LaunchPlan, String> {
        if let Some(missing) = self.missing_required_file(dir) {
            return Err(missing);
        }
        if !self.client_jar_valid(dir) {
            return Err(format!(
                "client jar is damaged: {} is not a readable jar archive",
                self.client_jar_path(dir).display()
            ));
        }
        let mut args = Vec::new();
        args.push("-Xms512M".to_string());
        args.push("-Xmx2G".to_string());
        if minecraft::supports_native_access(java_major) {
            args.push(minecraft::NATIVE_ACCESS_FLAG.to_string());
        }
        if self.has_natives {
            args.push(format!(
                "-Djava.library.path={}",
                dir.join("natives").display()
            ));
        }
        args.push("-Dminecraft.launcher.brand=Crafthost".to_string());
        args.push(format!(
            "-Dminecraft.launcher.version={}",
            env!("CARGO_PKG_VERSION")
        ));
        args.push("-cp".to_string());
        args.push(join_classpath(&self.classpath_files(dir))?);
        args.push(self.main_class.clone());
        args.push("--username".to_string());
        args.push(player.to_string());
        args.push("--version".to_string());
        args.push(self.version.clone());
        args.push("--gameDir".to_string());
        args.push(dir.join("game").display().to_string());
        args.push("--assetsDir".to_string());
        args.push(dir.join("assets").display().to_string());
        args.push("--assetIndex".to_string());
        args.push(self.asset_index.clone());
        // An offline identity. Minecraft only accepts this against a server
        // whose online-mode is off; the dialog says so before launching.
        args.push("--uuid".to_string());
        args.push("00000000-0000-0000-0000-000000000000".to_string());
        args.push("--accessToken".to_string());
        args.push("0".to_string());
        args.push("--userType".to_string());
        args.push("legacy".to_string());
        args.push("--versionType".to_string());
        args.push("release".to_string());
        if supports_quick_play(&self.version) {
            args.push("--quickPlayMultiplayer".to_string());
            args.push(address.to_string());
        } else if let Some((host, port)) = split_address(address) {
            args.push("--server".to_string());
            args.push(host);
            args.push("--port".to_string());
            args.push(port.to_string());
        }
        Ok(LaunchPlan {
            program: java.to_path_buf(),
            args,
            label: format!("Crafthost test client - {}", self.version),
        })
    }
}

/// One argument, joined with the platform separator. `Command` passes it to
/// Java directly, so spaces in the data folder need no shell quoting; a path
/// containing the separator itself is reported instead of producing a broken
/// classpath.
fn join_classpath(paths: &[PathBuf]) -> Result<String, String> {
    std::env::join_paths(paths)
        .map(|joined| joined.to_string_lossy().into_owned())
        .map_err(|error| format!("could not build the client classpath: {error}"))
}

/// Crafthost's launch arguments target the modern client. Minecraft 1.6 is
/// the oldest release whose client accepts them; older versions are refused
/// before a download instead of producing a client that cannot start.
pub fn launchable_version(version: &str) -> bool {
    let Some((major, rest)) = version.split_once('.') else {
        // Year-based snapshots (24w14a) are modern clients.
        return !version.trim().is_empty();
    };
    if major != "1" {
        return true;
    }
    let minor = rest
        .split('.')
        .next()
        .and_then(|part| part.parse::<u32>().ok());
    minor.map(|minor| minor >= 6).unwrap_or(true)
}

/// Minecraft 1.20 added Quick Play, which opens the multiplayer screen directly.
fn supports_quick_play(version: &str) -> bool {
    let mut parts = version.split('.');
    let major: u32 = parts.next().and_then(|part| part.parse().ok()).unwrap_or(1);
    let minor: u32 = parts.next().and_then(|part| part.parse().ok()).unwrap_or(0);
    major > 1 || minor >= 20
}

/// Splits `host:port` (including `[::1]:port`) into its two launch arguments.
fn split_address(address: &str) -> Option<(String, String)> {
    let trimmed = address.trim();
    if let Some(rest) = trimmed.strip_prefix('[') {
        let (host, port) = rest.split_once("]:")?;
        return Some((format!("[{host}]"), port.to_string()));
    }
    let (host, port) = trimmed.rsplit_once(':')?;
    if host.is_empty() || port.is_empty() {
        return None;
    }
    Some((host.to_string(), port.to_string()))
}

/// True when a file of exactly `size` bytes is already there. A size of zero
/// means the metadata did not advertise one, so existence is the whole check.
pub fn cached_file(path: &Path, size: u64) -> bool {
    let Ok(metadata) = fs::metadata(path) else {
        return false;
    };
    metadata.is_file() && (size == 0 || metadata.len() == size)
}

fn jar_is_valid(path: &Path) -> bool {
    let Ok(file) = fs::File::open(path) else {
        return false;
    };
    zip::ZipArchive::new(file)
        .map(|archive| !archive.is_empty())
        .unwrap_or(false)
}

fn read_marker(dir: &Path) -> Option<Provisioned> {
    let text = fs::read_to_string(Provisioned::ready_path(dir)).ok()?;
    serde_json::from_str(&text).ok()
}

/// The result of checking a ready marker. `Incomplete` keeps the install from
/// looking ready while giving the owner the exact missing file to act on.
#[derive(Debug)]
pub enum ReadyState {
    NotProvisioned,
    Ready(Provisioned),
    Incomplete(String),
}

pub fn ready_state(dir: &Path) -> ReadyState {
    let Some(provisioned) = read_marker(dir) else {
        return ReadyState::NotProvisioned;
    };
    match provisioned.missing_required_file(dir) {
        Some(missing) => ReadyState::Incomplete(missing),
        None => ReadyState::Ready(provisioned),
    }
}

/// True only when the install is complete. Versions without a marker return
/// immediately, so the picker does not stat libraries for the whole catalog;
/// only the few versions actually downloaded pay the full check.
pub fn is_ready(root: &Path, version: &str) -> bool {
    let Ok(dir) = version_dir(root, version) else {
        return false;
    };
    read_ready(&dir).is_some()
}

/// True when a version folder holds anything Crafthost downloaded. The dialog
/// offers deletion for a cancelled or failed download too, not only a complete
/// instance.
pub fn has_files(root: &Path, version: &str) -> bool {
    let Ok(dir) = version_dir(root, version) else {
        return false;
    };
    // Any content means a partial or damaged download the owner must be able to
    // remove. This also catches an older release's nested version folder.
    fs::read_dir(&dir)
        .map(|mut entries| entries.next().is_some())
        .unwrap_or(false)
}

/// Reads the marker only when every required file it names still exists. A
/// deleted library or asset index turns a previously ready version back into
/// not ready, so the marker cannot claim an install the JVM cannot use.
pub fn read_ready(dir: &Path) -> Option<Provisioned> {
    match ready_state(dir) {
        ReadyState::Ready(provisioned) => Some(provisioned),
        ReadyState::NotProvisioned | ReadyState::Incomplete(_) => None,
    }
}

/// Everything the referenced client version needs, as published by Mojang.
struct VersionMeta {
    main_class: String,
    asset_index: String,
    asset_index_url: Option<String>,
    client: Option<RemoteFile>,
    client_jar: String,
    libraries: Vec<Library>,
    java_major: u32,
}

#[derive(Deserialize)]
struct VersionMetaJson {
    #[serde(rename = "mainClass")]
    main_class: Option<String>,
    #[serde(rename = "assetIndex")]
    asset_index: Option<AssetIndexRef>,
    /// Old version metadata names the client jar separately from the version
    /// folder. The downloaded bytes are the same; only the local file name
    /// differs.
    #[serde(default)]
    jar: Option<String>,
    /// The pre-1.6 asset name. Modern metadata uses `assetIndex` instead.
    #[serde(default)]
    assets: Option<String>,
    #[serde(rename = "javaVersion")]
    java_version: Option<JavaVersion>,
    downloads: Option<ClientDownloads>,
    #[serde(default)]
    libraries: Vec<LibraryJson>,
}

#[derive(Deserialize)]
struct AssetIndexRef {
    id: String,
    #[serde(default)]
    url: String,
}

#[derive(Deserialize)]
struct JavaVersion {
    #[serde(rename = "majorVersion")]
    major_version: u32,
}

#[derive(Deserialize)]
struct ClientDownloads {
    client: Option<RemoteFileJson>,
}

#[derive(Deserialize, Clone)]
struct RemoteFileJson {
    #[serde(default)]
    path: String,
    url: String,
    #[serde(default)]
    size: u64,
}

#[derive(Clone, Debug)]
struct RemoteFile {
    path: String,
    url: String,
    size: u64,
}

#[derive(Deserialize)]
struct LibraryJson {
    name: String,
    downloads: Option<LibraryDownloads>,
    #[serde(default)]
    rules: Vec<Rule>,
    natives: Option<HashMap<String, String>>,
    #[serde(default)]
    extract: Option<Extract>,
}

#[derive(Deserialize)]
struct LibraryDownloads {
    artifact: Option<RemoteFileJson>,
    #[serde(default)]
    classifiers: HashMap<String, RemoteFileJson>,
}

#[derive(Deserialize)]
struct Rule {
    action: String,
    os: Option<OsRule>,
    features: Option<HashMap<String, bool>>,
}

#[derive(Deserialize)]
struct OsRule {
    name: Option<String>,
    arch: Option<String>,
}

#[derive(Deserialize, Default)]
struct Extract {
    #[serde(default)]
    exclude: Vec<String>,
}

#[derive(Clone, Debug)]
struct Library {
    artifact: Option<RemoteFile>,
    natives: Vec<RemoteFile>,
    exclude: Vec<String>,
}

fn current_os_name() -> &'static str {
    if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "macos") {
        "osx"
    } else {
        "linux"
    }
}

fn current_arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" | "amd64" => "x86_64",
        "x86" | "i686" => "x86",
        "aarch64" => "arm64",
        other => other,
    }
}

/// Mojang's rule semantics: an empty rule list allows the library, otherwise
/// the **last** matching rule decides. Stopping at the first match would turn
/// an "allow everywhere, then disallow this platform" pair into an allow. A
/// rule that requires a game feature this launcher does not pass never matches.
fn rules_allow(rules: &[Rule]) -> bool {
    if rules.is_empty() {
        return true;
    }
    let mut allowed = false;
    for rule in rules {
        let mut matches = true;
        if let Some(os) = &rule.os {
            if let Some(name) = &os.name {
                matches &= name == current_os_name();
            }
            if let Some(arch) = &os.arch {
                matches &= arch == current_arch();
            }
        }
        if let Some(features) = &rule.features {
            matches &= features.values().all(|required| !required);
        }
        if matches {
            allowed = rule.action == "allow";
        }
    }
    allowed
}

/// The classifier for this platform, resolving the `${arch}` placeholder used
/// by older versions (`natives-windows-${arch}`).
fn native_classifier(natives: &HashMap<String, String>) -> Option<String> {
    let raw = natives.get(current_os_name())?;
    let arch = if current_arch() == "x86" { "32" } else { "64" };
    Some(raw.replace("${arch}", arch))
}

/// The local name for the downloaded client jar. Vanilla metadata mostly uses
/// `client.jar`; a legacy `jar` field selects the jar name the old launcher
/// expects, and is kept as a single safe file name.
fn client_jar_name(json: &VersionMetaJson) -> String {
    let Some(jar) = json
        .jar
        .as_deref()
        .map(str::trim)
        .filter(|jar| safe_version_token(jar))
    else {
        return default_client_jar();
    };
    if jar.ends_with(".jar") {
        jar.to_string()
    } else {
        format!("{jar}.jar")
    }
}

/// Builds the downloadable plan from the version JSON. Kept pure so the rule
/// handling can be tested without a network.
fn plan_from_meta(json: &VersionMetaJson) -> VersionMeta {
    let client_jar = client_jar_name(json);
    let mut libraries = Vec::new();
    for entry in &json.libraries {
        let allowed = rules_allow(&entry.rules);
        if !allowed {
            continue;
        }
        let artifact = entry
            .downloads
            .as_ref()
            .and_then(|downloads| downloads.artifact.as_ref())
            .map(|file| RemoteFile {
                path: if file.path.is_empty() {
                    maven_path(&entry.name).unwrap_or_default()
                } else {
                    file.path.clone()
                },
                url: file.url.clone(),
                size: file.size,
            });
        let mut natives = Vec::new();
        if let Some(map) = &entry.natives {
            if let Some(classifier) = native_classifier(map) {
                if let Some(file) = entry
                    .downloads
                    .as_ref()
                    .and_then(|downloads| downloads.classifiers.get(&classifier))
                {
                    natives.push(RemoteFile {
                        path: file.path.clone(),
                        url: file.url.clone(),
                        size: file.size,
                    });
                }
            }
        }
        let significant = artifact.is_some() || !natives.is_empty();
        if !significant || rules_deny_platform_native(&entry.rules, &entry.name) {
            continue;
        }
        libraries.push(Library {
            artifact,
            natives,
            exclude: entry
                .extract
                .as_ref()
                .map(|extract| extract.exclude.clone())
                .unwrap_or_default(),
        });
    }
    VersionMeta {
        main_class: json
            .main_class
            .clone()
            .unwrap_or_else(|| "net.minecraft.client.main.Main".to_string()),
        asset_index: json
            .asset_index
            .as_ref()
            .map(|index| index.id.clone())
            .or_else(|| {
                json.assets
                    .clone()
                    .filter(|assets| !assets.trim().is_empty())
            })
            .unwrap_or_else(|| "legacy".to_string()),
        asset_index_url: json
            .asset_index
            .as_ref()
            .map(|index| index.url.clone())
            .filter(|url| !url.is_empty()),
        client: json
            .downloads
            .as_ref()
            .and_then(|downloads| downloads.client.as_ref())
            .map(|file| RemoteFile {
                path: client_jar.clone(),
                url: file.url.clone(),
                size: file.size,
            }),
        client_jar,
        libraries,
        java_major: json
            .java_version
            .as_ref()
            .map(|java| java.major_version)
            .unwrap_or(8),
    }
}

/// Old versions list macOS/arm natives that must not be loaded on Windows even
/// though the entry has no rules. The naming convention is the only signal.
fn rules_deny_platform_native(rules: &[Rule], name: &str) -> bool {
    if !rules.is_empty() {
        return false;
    }
    let foreign = [
        "natives-windows",
        "natives-macos",
        "natives-osx",
        "natives-linux",
    ]
    .iter()
    .filter(|suffix| !platform_suffix_matches(suffix))
    .any(|suffix| contains_token(name, suffix));
    foreign
}

fn platform_suffix_matches(suffix: &str) -> bool {
    match current_os_name() {
        "windows" => suffix.contains("windows"),
        "osx" => suffix.contains("macos") || suffix.contains("osx"),
        _ => suffix.contains("linux"),
    }
}

fn contains_token(haystack: &str, token: &str) -> bool {
    haystack.contains(token)
}

fn maven_path(name: &str) -> Option<String> {
    let mut parts = name.split(':');
    let group = parts.next()?;
    let artifact = parts.next()?;
    let version = parts.next()?;
    let classifier = parts.next();
    let extension = parts.next().unwrap_or("jar");
    let file = match classifier {
        Some(classifier) => format!("{artifact}-{version}-{classifier}.{extension}"),
        None => format!("{artifact}-{version}.{extension}"),
    };
    Some(format!(
        "{}/{}/{}/{}",
        group.replace('.', "/"),
        artifact,
        version,
        file
    ))
}

#[derive(Deserialize)]
struct AssetIndexJson {
    #[serde(default)]
    objects: HashMap<String, AssetObjectJson>,
}

#[derive(Deserialize)]
struct AssetObjectJson {
    hash: String,
    #[serde(default)]
    size: u64,
}

/// Downloads and installs one version into the already-resolved instance
/// folder. Every file is checked for an exact size first, so re-running after a
/// cancel or a crash resumes without downloading the same content twice. The
/// `ready.json` marker is removed while work is in progress and written last,
/// only after every required file is present.
pub fn provision_into(
    version: &str,
    version_url: Option<&str>,
    dir: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<Provisioned, String> {
    let _slot = acquire_slot(dir, cancel, progress)?;
    fs::create_dir_all(dir)
        .map_err(|error| format!("could not create {}: {error}", dir.display()))?;
    fs::create_dir_all(dir.join("game"))
        .map_err(|error| format!("could not create the game folder: {error}"))?;
    // An old marker must not call this install ready while its files are being
    // replaced. It is written again at the end only after validation.
    let _ = fs::remove_file(Provisioned::ready_path(dir));
    progress(0.01, "Reading version metadata");
    let url = match version_url {
        Some(url) if !url.trim().is_empty() => url.to_string(),
        _ => find_version_url(version)?,
    };
    let json = get_json::<VersionMetaJson>(&url)?;
    let meta = plan_from_meta(&json);
    check_cancel(cancel)?;

    let client = meta.client.as_ref().ok_or_else(|| {
        format!("Minecraft {version} has no client jar download in its version metadata")
    })?;
    progress(0.04, "Downloading the Minecraft client");
    download_file(client, dir, cancel, &mut |fraction, detail| {
        progress(
            0.04 + fraction * 0.10,
            &format!("Downloading the Minecraft client - {detail}"),
        )
    })?;
    check_cancel(cancel)?;
    // A saved error page can be exactly the recorded size only by coincidence,
    // but a truncated jar with a matching size is otherwise accepted forever.
    // Refuse to write the ready marker around a file the client cannot open.
    let client_jar_path = client_jar_file(dir, &meta.client_jar);
    if !jar_is_valid(&client_jar_path) {
        let _ = fs::remove_file(&client_jar_path);
        return Err(format!(
            "the downloaded Minecraft {version} client jar is not a valid archive; retry the download"
        ));
    }

    let total_libraries = meta.libraries.len().max(1);
    let mut classpath = Vec::new();
    let mut natives = Vec::new();
    for (index, library) in meta.libraries.iter().enumerate() {
        check_cancel(cancel)?;
        let step = format!("Checking libraries ({}/{})", index + 1, total_libraries);
        progress(0.15 + (index as f32 / total_libraries as f32) * 0.15, &step);
        if let Some(artifact) = &library.artifact {
            download_file(artifact, dir, cancel, &mut |_, _| {})?;
            classpath.push(artifact.path.clone());
        }
        for native in &library.natives {
            download_file(native, dir, cancel, &mut |_, _| {})?;
            natives.push((dir.join(&native.path), library.exclude.clone()));
        }
    }
    check_cancel(cancel)?;

    progress(0.31, "Reading the asset index");
    let index_path = asset_index_file(dir, &meta.asset_index);
    let index_url = meta
        .asset_index_url
        .clone()
        .ok_or_else(|| format!("the version metadata for {version} has no asset index download"))?;
    if !cached_file(&index_path, 0) {
        // A failed index download is reported instead of silently launching
        // without the resources the client needs.
        download_url(&index_url, &index_path, None, cancel).map_err(|error| {
            format!("could not download the asset index for {version}: {error}")
        })?;
    }
    // A crash can leave a truncated index that still exists. One clean retry
    // prevents that partial file from blocking every later attempt.
    let asset_index: AssetIndexJson = match get_json_file(&index_path) {
        Ok(index) => index,
        Err(first_error) => {
            let _ = fs::remove_file(&index_path);
            download_url(&index_url, &index_path, None, cancel).map_err(|error| {
                format!("could not replace the damaged asset index for {version}: {error}")
            })?;
            get_json_file(&index_path).map_err(|_| first_error)?
        }
    };
    // Asset names can share one content hash; downloading the same object from
    // two workers would let them truncate each other's file.
    let mut seen = std::collections::HashSet::new();
    let objects: Vec<(String, u64)> = asset_index
        .objects
        .values()
        .filter(|object| seen.insert(object.hash.clone()))
        .map(|object| (object.hash.clone(), object.size))
        .collect();
    let total_assets = objects.len().max(1);
    download_assets(dir, &objects, cancel, &mut |done| {
        progress(
            0.32 + (done as f32 / total_assets as f32) * 0.60,
            &format!("Downloading assets ({done}/{total_assets})"),
        );
    })?;
    check_cancel(cancel)?;

    progress(0.94, "Extracting platform libraries");
    let native_dir = dir.join("natives");
    fs::create_dir_all(&native_dir)
        .map_err(|error| format!("could not create {}: {error}", native_dir.display()))?;
    for (jar, exclude) in &natives {
        extract_natives(jar, &native_dir, exclude)?;
    }

    let provisioned = Provisioned {
        version: version.to_string(),
        main_class: meta.main_class,
        classpath,
        client_jar: meta.client_jar,
        asset_index: meta.asset_index,
        java_major: meta.java_major,
        has_natives: !natives.is_empty(),
    };
    // The marker is the install's promise. Check the same required-file list
    // launch checks, so a successful download can never leave a marker that
    // starts a JVM without its client jar or a library.
    if let Some(missing) = provisioned.missing_required_file(dir) {
        return Err(missing);
    }
    progress(0.99, "Writing the launch metadata");
    let marker = serde_json::to_string_pretty(&provisioned)
        .map_err(|error| format!("could not describe the test client: {error}"))?;
    fs::write(Provisioned::ready_path(dir), marker)
        .map_err(|error| format!("could not save the test client metadata: {error}"))?;
    progress(1.0, "Test client ready");
    Ok(provisioned)
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::SeqCst) {
        return Err("The download was cancelled.".to_string());
    }
    Ok(())
}

fn find_version_url(version: &str) -> Result<String, String> {
    crate::minecraft::fetch_versions()
        .map_err(|error| format!("could not read Mojang's version list: {error}"))?
        .into_iter()
        .find(|entry| entry.id == version)
        .map(|entry| entry.url)
        .ok_or_else(|| format!("Mojang's version list has no entry for {version}."))
}

/// Reuses the shared metadata request instead of keeping another copy of the
/// HTTP/timeout boilerplate in this module.
fn get_json<T: for<'de> Deserialize<'de>>(url: &str) -> Result<T, String> {
    crate::minecraft::fetch_json(url).map_err(|error| format!("{error:#}"))
}

fn get_json_file<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T, String> {
    let text = fs::read_to_string(path)
        .map_err(|error| format!("could not read {}: {error}", path.display()))?;
    serde_json::from_str(&text)
        .map_err(|error| format!("{} is not valid metadata: {error}", path.display()))
}

fn download_file(
    file: &RemoteFile,
    dir: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<(), String> {
    if file.path.is_empty() {
        return Err(format!("{} has no download path", file.url));
    }
    let target = dir.join(&file.path);
    if cached_file(&target, file.size) {
        progress(1.0, "already present");
        return Ok(());
    }
    let limit = (file.size > 0).then_some(file.size);
    download_url(&file.url, &target, limit, cancel)
        .and_then(|()| verify_downloaded_size(&target, file.size))
        .map_err(|error| format!("could not download {}: {error}", file.path))?;
    Ok(())
}

/// A clean HTTP close is not proof that the whole file arrived: the server may
/// send a shorter body than the metadata advertises. A short library or asset
/// would otherwise be reused forever and fail later inside the JVM.
fn verify_downloaded_size(target: &Path, expected: u64) -> Result<(), String> {
    if expected == 0 {
        return Ok(());
    }
    let actual = fs::metadata(target).map(|meta| meta.len()).unwrap_or(0);
    if actual == expected {
        return Ok(());
    }
    let _ = fs::remove_file(target);
    Err(format!(
        "the download was {actual} bytes but its metadata says {expected}; retry the download"
    ))
}

fn download_url(
    url: &str,
    target: &Path,
    max_bytes: Option<u64>,
    cancel: &AtomicBool,
) -> Result<(), String> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    }
    let result = crate::minecraft::download_to_limited_cancellable(
        url,
        target,
        max_bytes,
        cancel,
        &mut |_, _| {},
    );
    if let Err(error) = result {
        let _ = fs::remove_file(target);
        return Err(format!("{error:#}"));
    }
    Ok(())
}

/// Asset objects are content-addressed, so a file already present with the
/// recorded size is reused instead of downloaded again. A first run is
/// thousands of small requests, so a small worker pool keeps it practical;
/// the caller's progress closure still runs on this thread.
fn download_assets(
    dir: &Path,
    objects: &[(String, u64)],
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(usize),
) -> Result<(), String> {
    if objects.is_empty() {
        return Ok(());
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let failure: Mutex<Option<String>> = Mutex::new(None);
    let (tx, rx) = mpsc::channel::<()>();
    std::thread::scope(|scope| {
        for _ in 0..6.min(objects.len()) {
            let tx = tx.clone();
            let next = &next;
            let failure = &failure;
            scope.spawn(move || loop {
                if cancel.load(Ordering::SeqCst) {
                    return;
                }
                if failure.lock().map(|error| error.is_some()).unwrap_or(false) {
                    return;
                }
                let index = next.fetch_add(1, Ordering::SeqCst);
                let Some((hash, size)) = objects.get(index) else {
                    return;
                };
                let prefix = hash.get(0..2).unwrap_or("00");
                let target = dir.join("assets").join("objects").join(prefix).join(hash);
                if !cached_file(&target, *size) {
                    let url = format!("{}/{prefix}/{hash}", asset_base());
                    let limit = (*size > 0).then_some(*size);
                    let outcome = download_url(&url, &target, limit, cancel)
                        .and_then(|()| verify_downloaded_size(&target, *size));
                    if let Err(error) = outcome {
                        if let Ok(mut slot) = failure.lock() {
                            *slot = Some(error);
                        }
                        return;
                    }
                }
                if tx.send(()).is_err() {
                    return;
                }
            });
        }
        drop(tx);
        // Keep receiving until every worker has dropped its sender. This is
        // also what lets the mutable progress callback stay single-threaded.
        let mut done = 0;
        while rx.recv().is_ok() {
            done += 1;
            progress(done);
        }
    });
    if let Ok(mut slot) = failure.lock() {
        if let Some(error) = slot.take() {
            return Err(error);
        }
    }
    check_cancel(cancel)
}

/// Extracts a natives jar next to the client. Only plain file names are used,
/// and the library's declared exclusions are honoured.
fn extract_natives(jar: &Path, target: &Path, exclude: &[String]) -> Result<(), String> {
    let file = fs::File::open(jar)
        .map_err(|error| format!("could not read {}: {error}", jar.display()))?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|error| format!("{} is not a valid natives archive: {error}", jar.display()))?;
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|error| format!("could not read a natives entry: {error}"))?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().to_string();
        if name.starts_with("META-INF/") || name.starts_with("META-INF\\") {
            continue;
        }
        if exclude.iter().any(|prefix| name.starts_with(prefix)) {
            continue;
        }
        let Some(file_name) = Path::new(&name)
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
        else {
            continue;
        };
        let mut bytes = Vec::new();
        entry
            .read_to_end(&mut bytes)
            .map_err(|error| format!("could not extract {name}: {error}"))?;
        fs::write(target.join(file_name), bytes)
            .map_err(|error| format!("could not write the native {file_name}: {error}"))?;
    }
    Ok(())
}

/// Opens the provisioned client with its output captured to a log file, so a
/// crash has a real reason to show instead of a bare exit code.
pub fn spawn_client(plan: &LaunchPlan, dir: &Path) -> Result<(Child, PathBuf), String> {
    let log_path = dir.join("client.log");
    let log = fs::File::create(&log_path)
        .map_err(|error| format!("could not open {}: {error}", log_path.display()))?;
    let errors = log
        .try_clone()
        .map_err(|error| format!("could not prepare the client log: {error}"))?;
    // A launcher resolves its own relative paths from its install folder, not
    // from Crafthost's data folder. The captured log stays in `dir`.
    let working_dir = plan
        .program
        .parent()
        .filter(|parent| parent.is_dir())
        .unwrap_or(dir);
    let child = Command::new(&plan.program)
        .args(&plan.args)
        .current_dir(working_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(errors))
        .spawn()
        .map_err(|error| format!("Could not start {}: {error}", plan.label))?;
    Ok((child, log_path))
}

/// The last informative lines of a client log, for a persistent error.
pub fn log_tail(path: &Path) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    const TAIL_BYTES: u64 = 16 * 1024;
    let mut file = fs::File::open(path).ok()?;
    let length = file.metadata().ok()?.len();
    if length > TAIL_BYTES {
        file.seek(SeekFrom::Start(length - TAIL_BYTES)).ok()?;
    }
    let mut text = String::new();
    file.read_to_string(&mut text).ok()?;
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let start = lines.len().saturating_sub(8);
    let tail = lines[start..].join("\n");
    (!tail.is_empty()).then_some(tail)
}

#[derive(Clone, Debug, Default)]
pub struct Placeholders {
    pub server: String,
    pub port: u16,
    pub address: String,
    pub version: String,
    pub player: String,
}

impl Placeholders {
    pub fn new(server: &str, port: u16, address: &str, version: &str) -> Self {
        Self {
            server: server.to_string(),
            port,
            address: address.to_string(),
            version: version.to_string(),
            player: PLAYER_NAME.to_string(),
        }
    }
}

/// Replaces `{server}`, `{port}`, `{address}`, `{version}` and `{player}`. Any
/// other braces are left untouched, so an argument can contain `{` literally.
pub fn expand_placeholders(template: &str, values: &Placeholders) -> String {
    template
        .replace("{address}", &values.address)
        .replace("{server}", &values.server)
        .replace("{port}", &values.port.to_string())
        .replace("{version}", &values.version)
        .replace("{player}", &values.player)
}

/// Splits a command-line template into arguments. Quotes group spaces. A
/// backslash only escapes a quote, another backslash or whitespace, so an
/// ordinary Windows path (`C:\Games\Prism`) keeps its separators.
pub fn split_arguments(input: &str) -> Result<Vec<String>, String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        match quote {
            Some(q) => {
                if ch == q {
                    quote = None;
                } else if ch == '\\' && q == '"' {
                    match chars.peek() {
                        Some('"') | Some('\\') => {
                            current.push(chars.next().unwrap_or('\\'));
                        }
                        _ => current.push('\\'),
                    }
                } else {
                    current.push(ch);
                }
            }
            None => match ch {
                '"' | '\'' => quote = Some(ch),
                c if c.is_whitespace() => {
                    if !current.is_empty() {
                        args.push(std::mem::take(&mut current));
                    }
                }
                '\\' => match chars.peek() {
                    Some('"') | Some('\'') | Some('\\') => {
                        current.push(chars.next().unwrap_or('\\'));
                    }
                    Some(c) if c.is_whitespace() => {
                        current.push(chars.next().unwrap_or('\\'));
                    }
                    _ => current.push('\\'),
                },
                c => current.push(c),
            },
        }
    }
    if quote.is_some() {
        return Err("The client arguments have an unclosed quote.".to_string());
    }
    if !current.is_empty() {
        args.push(current);
    }
    Ok(args)
}

/// Builds the owner's custom client command. A path that does not exist is an
/// error here, before anything is started.
pub fn custom_plan(
    program: &str,
    template: &str,
    values: &Placeholders,
) -> Result<LaunchPlan, String> {
    let program = program.trim();
    if program.is_empty() {
        return Err(
            "Set a test client executable in Crafthost settings, or use Crafthost's own client."
                .to_string(),
        );
    }
    let path = Path::new(program);
    if !path.is_file() {
        return Err(format!(
            "The configured test client does not exist: {program}. Update it in Crafthost settings."
        ));
    }
    let expanded = expand_placeholders(template, values);
    let args = split_arguments(&expanded)?;
    Ok(LaunchPlan {
        program: path.to_path_buf(),
        args,
        label: format!(
            "{} - custom client",
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| program.to_string())
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "crafthost-client-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|time| time.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn version_folders_stay_under_the_client_root() {
        let root = PathBuf::from(r"C:\data\Crafthost\test-clients");
        assert_eq!(version_dir(&root, "1.21.4").unwrap(), root.join("1.21.4"));
        assert_eq!(version_dir(&root, " 24w14a ").unwrap(), root.join("24w14a"));
        for bad in ["", " ", ".", "..", "../escape", r"..\escape", "a/b", "a:b"] {
            assert!(
                version_dir(&root, bad).is_err(),
                "{bad:?} must not resolve to a folder"
            );
        }
    }

    #[test]
    fn one_worker_owns_a_version_folder_at_a_time() {
        let root = temp_dir("slot");
        let dir = version_dir(&root, "1.21.4").unwrap();
        let cancel = AtomicBool::new(false);
        let slot = acquire_slot(&dir, &cancel, &mut |_, _| {}).unwrap();
        assert!(is_provisioning(&root, "1.21.4"));
        drop(slot);
        assert!(!is_provisioning(&root, "1.21.4"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_folder_with_only_the_game_dir_can_still_be_deleted() {
        let root = temp_dir("game-only");
        let dir = version_dir(&root, "1.21.4").unwrap();
        fs::create_dir_all(dir.join("game")).unwrap();
        assert!(has_files(&root, "1.21.4"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_present_file_with_the_right_size_is_not_downloaded_again() {
        let dir = temp_dir("cache");
        let file = dir.join("client.jar");
        fs::write(&file, b"1234567890").unwrap();
        assert!(cached_file(&file, 10));
        assert!(!cached_file(&file, 11), "a short file must be replaced");
        assert!(!cached_file(&dir.join("missing.jar"), 0));
        fs::write(&file, b"short").unwrap();
        assert!(!cached_file(&file, 10));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_client_jar_that_is_not_a_real_archive_is_rejected() {
        let dir = temp_dir("bad-jar");
        let jar = dir.join("client.jar");
        assert!(!jar_is_valid(&jar), "a missing jar is not valid");
        fs::write(&jar, b"not a zip archive").unwrap();
        assert!(!jar_is_valid(&jar), "a truncated file must be refused");
        fs::write(&jar, zip_bytes(&[])).unwrap();
        assert!(!jar_is_valid(&jar), "an empty archive has no client");
        fs::write(&jar, zip_bytes(&[("Main.class", b"main")])).unwrap();
        assert!(jar_is_valid(&jar));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ready_requires_the_marker_and_the_client_jar() {
        let root = temp_dir("ready");
        let dir = version_dir(&root, "1.21.4").unwrap();
        fs::create_dir_all(&dir).unwrap();
        assert!(!is_ready(&root, "1.21.4"));
        let provisioned = Provisioned {
            version: "1.21.4".to_string(),
            main_class: "net.minecraft.client.main.Main".to_string(),
            classpath: Vec::new(),
            client_jar: "client.jar".to_string(),
            asset_index: "17".to_string(),
            java_major: 21,
            has_natives: false,
        };
        fs::write(
            Provisioned::ready_path(&dir),
            serde_json::to_string(&provisioned).unwrap(),
        )
        .unwrap();
        fs::create_dir_all(dir.join("assets/indexes")).unwrap();
        fs::write(dir.join("assets/indexes/17.json"), br#"{"objects":{}}"#).unwrap();
        assert!(!is_ready(&root, "1.21.4"), "no client jar means not ready");
        fs::write(dir.join("client.jar"), b"jar").unwrap();
        assert_eq!(read_ready(&dir), Some(provisioned));
        assert!(is_ready(&root, "1.21.4"));
        assert!(has_files(&root, "1.21.4"));
        assert!(!has_files(&root, "1.21.5"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_nested_stale_folder_is_still_deletable() {
        let root = temp_dir("nested-stale");
        let dir = version_dir(&root, "26.3").unwrap();
        fs::create_dir_all(dir.join("26.3")).unwrap();
        fs::write(dir.join("26.3/client.jar"), b"jar").unwrap();
        assert!(
            has_files(&root, "26.3"),
            "the old release's nested folder must still expose the delete action"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn ready_requires_the_asset_index_and_natives_folder() {
        let dir = temp_dir("ready-missing-index-natives");
        let provisioned = Provisioned {
            version: "1.21.4".to_string(),
            main_class: "net.minecraft.client.main.Main".to_string(),
            classpath: Vec::new(),
            client_jar: "client.jar".to_string(),
            asset_index: "17".to_string(),
            java_major: 21,
            has_natives: true,
        };
        fs::write(dir.join("client.jar"), b"jar").unwrap();
        fs::write(
            Provisioned::ready_path(&dir),
            serde_json::to_string(&provisioned).unwrap(),
        )
        .unwrap();
        assert!(matches!(
            ready_state(&dir),
            ReadyState::Incomplete(ref error) if error.contains("asset index missing")
        ));
        fs::create_dir_all(dir.join("assets/indexes")).unwrap();
        fs::write(dir.join("assets/indexes/17.json"), b"{}").unwrap();
        assert!(matches!(
            ready_state(&dir),
            ReadyState::Incomplete(ref error) if error.contains("natives missing")
        ));
        fs::create_dir_all(dir.join("natives")).unwrap();
        assert!(matches!(ready_state(&dir), ReadyState::Ready(_)));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ready_is_false_when_a_listed_library_is_missing() {
        let dir = temp_dir("ready-missing-library");
        let provisioned = Provisioned {
            version: "1.21.4".to_string(),
            main_class: "net.minecraft.client.main.Main".to_string(),
            classpath: vec!["libraries/missing.jar".to_string()],
            client_jar: "client.jar".to_string(),
            asset_index: "17".to_string(),
            java_major: 21,
            has_natives: false,
        };
        fs::write(
            Provisioned::ready_path(&dir),
            serde_json::to_string(&provisioned).unwrap(),
        )
        .unwrap();
        fs::write(dir.join("client.jar"), b"jar").unwrap();
        fs::create_dir_all(dir.join("assets/indexes")).unwrap();
        fs::write(dir.join("assets/indexes/17.json"), br#"{"objects":{}}"#).unwrap();
        assert!(
            read_ready(&dir).is_none(),
            "a marker naming a missing library must not be ready"
        );
        fs::create_dir_all(dir.join("libraries")).unwrap();
        fs::write(dir.join("libraries/missing.jar"), b"lib").unwrap();
        assert_eq!(read_ready(&dir), Some(provisioned));
        let _ = fs::remove_dir_all(&dir);
    }

    /// End-to-end provisioning without the internet or a real Minecraft
    /// install: every URL points at a loopback HTTP server started by this
    /// test, and the asset CDN is redirected there too. Covers download, the
    /// ready marker, native extraction and the skip-when-present path.
    #[test]
    fn a_complete_install_reuses_every_downloaded_part() {
        use std::collections::HashMap;
        use std::net::TcpListener;
        use std::sync::Arc;

        let root = temp_dir("full-install");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        // Use the version from the real report so the fixture follows the
        // modern folder and classpath shape that failed.
        let address = listener.local_addr().unwrap();
        let base = format!("http://{address}");
        let client_jar = zip_bytes(&[("Main.class", b"main")]);
        let native_file = if cfg!(windows) {
            "lwjgl.dll"
        } else {
            "liblwjgl.so"
        };
        let natives_jar = zip_bytes(&[(native_file, b"native")]);
        let asset_index = br#"{"objects":{"icon.png":{"hash":"abcdef0123","size":5}}}"#.to_vec();
        let version_json = format!(
            r#"{{
                "mainClass":"net.minecraft.client.main.Main",
                "assetIndex":{{"id":"17","url":"{base}/assets/index.json"}},
                "downloads":{{"client":{{"url":"{base}/client.jar","size":{client_size}}}}},
                "libraries":[
                    {{"name":"org.example:lib:1.0","downloads":{{"artifact":{{"path":"org/example/lib/1.0/lib-1.0.jar","url":"{base}/lib.jar","size":3}}}}}},
                    {{"name":"org.example:lwjgl:1.0","natives":{{"windows":"natives-windows","linux":"natives-linux"}},"downloads":{{"artifact":null,"classifiers":{{"natives-windows":{{"path":"org/example/lwjgl/1.0/lwjgl-1.0-natives-windows.jar","url":"{base}/natives.jar","size":{natives_size}}},"natives-linux":{{"path":"org/example/lwjgl/1.0/lwjgl-1.0-natives-linux.jar","url":"{base}/natives.jar","size":{natives_size}}}}}}}}},
                    {{"name":"org.example:not-for-this-os:1.0","rules":[{{"action":"allow","os":{{"name":"plan9"}}}}],"downloads":{{"artifact":{{"path":"not/used.jar","url":"{base}/not-used.jar","size":0}}}}}}
                ]
            }}"#,
            client_size = client_jar.len(),
            natives_size = natives_jar.len()
        );
        let version = "26.3";
        let mut routes = HashMap::new();
        routes.insert("/version.json".to_string(), version_json.into_bytes());
        routes.insert("/client.jar".to_string(), client_jar);
        routes.insert("/lib.jar".to_string(), b"lib".to_vec());
        routes.insert("/natives.jar".to_string(), natives_jar);
        routes.insert("/assets/index.json".to_string(), asset_index);
        routes.insert("/ab/abcdef0123".to_string(), b"asset".to_vec());
        let stop = Arc::new(AtomicBool::new(false));
        let hits = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let server = {
            let stop = stop.clone();
            let hits = hits.clone();
            std::thread::spawn(move || serve_http(listener, routes, stop, hits))
        };
        std::env::set_var("CRAFTHOST_ASSET_BASE", &base);

        let cancel = AtomicBool::new(false);
        let dir = version_dir(&root, version).unwrap();
        // This is the app's path: resolve the instance folder once and hand
        // that exact folder to provisioning. It must not add another version
        // folder underneath it.
        let provisioned = provision_into(
            version,
            Some(&format!("{base}/version.json")),
            &dir,
            &cancel,
            &mut |_, _| {},
        )
        .expect("a complete provisioning run");
        assert!(
            !dir.join(version).exists(),
            "provisioning must not nest the version folder a second time"
        );
        assert_eq!(provisioned.main_class, "net.minecraft.client.main.Main");
        assert_eq!(provisioned.asset_index, "17");
        assert!(provisioned
            .classpath
            .contains(&"org/example/lib/1.0/lib-1.0.jar".to_string()));
        assert!(!provisioned.classpath.contains(&"not/used.jar".to_string()));
        assert!(dir.join("client.jar").is_file());
        let native_platform = if cfg!(windows) { "windows" } else { "linux" };
        assert!(dir
            .join(format!(
                "org/example/lwjgl/1.0/lwjgl-1.0-natives-{native_platform}.jar"
            ))
            .is_file());
        assert!(dir.join("assets/objects/ab/abcdef0123").is_file());
        assert_eq!(
            fs::read(dir.join("natives").join(native_file)).unwrap(),
            b"native"
        );
        assert!(is_ready(&root, version));

        // Delete only the asset object, then run again. The client jar, library
        // and natives must not be requested a second time; the missing object
        // must be.
        fs::remove_file(dir.join("assets/objects/ab/abcdef0123")).unwrap();
        provision_into(
            version,
            Some(&format!("{base}/version.json")),
            &dir,
            &cancel,
            &mut |_, _| {},
        )
        .expect("a resumed provisioning run");
        assert!(dir.join("assets/objects/ab/abcdef0123").is_file());
        let hits = hits.lock().unwrap();
        assert_eq!(
            hits.iter()
                .filter(|path| path.as_str() == "/client.jar")
                .count(),
            1,
            "the client jar must be reused"
        );
        assert_eq!(
            hits.iter()
                .filter(|path| path.as_str() == "/lib.jar")
                .count(),
            1,
            "libraries must be reused"
        );
        assert_eq!(
            hits.iter()
                .filter(|path| path.as_str() == "/natives.jar")
                .count(),
            1,
            "natives must be reused"
        );
        assert_eq!(
            hits.iter()
                .filter(|path| path.as_str() == "/ab/abcdef0123")
                .count(),
            2,
            "the deleted asset must be downloaded again"
        );
        drop(hits);
        stop.store(true, Ordering::SeqCst);
        server.join().unwrap();
        std::env::remove_var("CRAFTHOST_ASSET_BASE");
        let _ = fs::remove_dir_all(&root);
    }

    fn zip_bytes(files: &[(&str, &[u8])]) -> Vec<u8> {
        use std::io::{Cursor, Write};
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default();
        for (name, body) in files {
            zip.start_file(*name, options).unwrap();
            zip.write_all(body).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    fn serve_http(
        listener: std::net::TcpListener,
        routes: std::collections::HashMap<String, Vec<u8>>,
        stop: std::sync::Arc<AtomicBool>,
        hits: std::sync::Arc<Mutex<Vec<String>>>,
    ) {
        use std::io::Write;
        use std::sync::Arc;
        listener.set_nonblocking(true).unwrap();
        let routes = Arc::new(routes);
        while !stop.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    // Each connection is independent: a stalled or aborted one
                    // must not block the requests that follow it.
                    let routes = routes.clone();
                    let hits = hits.clone();
                    std::thread::spawn(move || {
                        // A socket accepted from a nonblocking listener inherits
                        // that mode on Windows; make it blocking again before
                        // waiting for a request.
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                        // Serve keep-alive requests on one connection: ureq
                        // pools successfully completed sockets, and a mock that
                        // closes under a pooled socket would abort the next
                        // download.
                        loop {
                            let mut raw = Vec::new();
                            let mut buffer = [0u8; 1024];
                            loop {
                                match stream.read(&mut buffer) {
                                    Ok(0) => break,
                                    Ok(read) => {
                                        raw.extend_from_slice(&buffer[..read]);
                                        if raw.windows(4).any(|window| window == b"\r\n\r\n") {
                                            break;
                                        }
                                    }
                                    Err(_) => break,
                                }
                            }
                            if raw.is_empty() {
                                return;
                            }
                            let request = String::from_utf8_lossy(&raw);
                            let path = request
                                .lines()
                                .next()
                                .and_then(|line| line.split_whitespace().nth(1))
                                .unwrap_or("/")
                                .to_string();
                            hits.lock().unwrap().push(path.clone());
                            let body = routes.get(&path);
                            let (status, body) = match body {
                                Some(body) => ("200 OK", body.as_slice()),
                                None => ("404 Not Found", &[][..]),
                            };
                            let _ = write!(
                                stream,
                                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n",
                                body.len()
                            );
                            let _ = stream.write_all(body);
                            let _ = stream.flush();
                        }
                    });
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    }

    #[test]
    fn a_downloaded_file_is_reused_without_a_second_request() {
        use std::io::Write;
        use std::net::TcpListener;
        use std::sync::atomic::AtomicUsize;
        use std::sync::Arc;

        let dir = temp_dir("skip-download");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let server_hits = hits.clone();
        let server = std::thread::spawn(move || {
            for stream in listener.incoming().take(1) {
                let mut stream = stream.unwrap();
                let mut buffer = [0u8; 1024];
                let _ = stream.read(&mut buffer);
                server_hits.fetch_add(1, Ordering::SeqCst);
                let body = b"payload";
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .unwrap();
                stream.write_all(body).unwrap();
            }
        });
        let file = RemoteFile {
            path: "cache.bin".to_string(),
            url: format!("http://{address}/cache.bin"),
            size: 7,
        };
        let cancel = AtomicBool::new(false);
        download_file(&file, &dir, &cancel, &mut |_, _| {}).unwrap();
        assert!(cached_file(&dir.join("cache.bin"), 7));
        // The recorded size already matches, so this call must not connect at
        // all; the listener above only accepts one request.
        download_file(&file, &dir, &cancel, &mut |_, _| {}).unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        server.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    /// The server advertises the Mojang size but sends a shorter body. The
    /// download must be removed instead of becoming a ready client.
    #[test]
    fn a_short_client_download_is_removed_and_never_marked_ready() {
        use std::collections::HashMap;
        use std::net::TcpListener;
        use std::sync::Arc;

        let root = temp_dir("short-client");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let base = format!("http://{address}");
        let version_json = format!(
            r#"{{
                "mainClass":"Main",
                "assetIndex":{{"id":"17","url":"{base}/assets/index.json"}},
                "downloads":{{"client":{{"url":"{base}/client.jar","size":100}}}},
                "libraries":[]
            }}"#
        );
        let mut routes = HashMap::new();
        routes.insert("/version.json".to_string(), version_json.into_bytes());
        routes.insert("/client.jar".to_string(), b"short".to_vec());
        let stop = Arc::new(AtomicBool::new(false));
        let hits = Arc::new(Mutex::new(Vec::<String>::new()));
        let server = {
            let stop = stop.clone();
            let hits = hits.clone();
            std::thread::spawn(move || serve_http(listener, routes, stop, hits))
        };

        let cancel = AtomicBool::new(false);
        let dir = version_dir(&root, "1.21.4").unwrap();
        let error = provision_into(
            "1.21.4",
            Some(&format!("{base}/version.json")),
            &dir,
            &cancel,
            &mut |_, _| {},
        )
        .expect_err("a short client download must fail");
        assert!(error.contains("metadata says 100"), "{error}");
        assert!(
            !dir.join("client.jar").exists(),
            "the short file must not be kept for reuse"
        );
        assert!(!is_ready(&root, "1.21.4"));
        stop.store(true, Ordering::SeqCst);
        server.join().unwrap();
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn placeholders_replace_known_keys_and_keep_unknown_braces() {
        let values = Placeholders::new("127.0.0.1", 25565, "127.0.0.1:25565", "1.21.4");
        assert_eq!(
            expand_placeholders(
                "--server {server} --port {port} --quickPlay {address} --version {version} --name {player} {unknown}",
                &values
            ),
            "--server 127.0.0.1 --port 25565 --quickPlay 127.0.0.1:25565 --version 1.21.4 --name CrafthostTest {unknown}"
        );
    }

    #[test]
    fn custom_arguments_keep_quoted_paths_as_one_argument() {
        let args =
            split_arguments(r#"--dir "C:\My Games\Prism" --launch Vanilla --server {server}"#)
                .unwrap();
        assert_eq!(
            args,
            vec![
                "--dir",
                r"C:\My Games\Prism",
                "--launch",
                "Vanilla",
                "--server",
                "{server}",
            ]
        );
        assert_eq!(
            split_arguments(r"--dir C:\Games\Prism --name CrafthostTest").unwrap(),
            vec!["--dir", r"C:\Games\Prism", "--name", "CrafthostTest"],
            "a plain Windows path must keep its backslashes"
        );
        assert_eq!(
            split_arguments(r"--motd My\ Server").unwrap(),
            vec!["--motd", "My Server"]
        );
        assert!(split_arguments("--dir \"unclosed").is_err());
    }

    #[test]
    fn custom_plan_needs_a_real_executable() {
        let dir = temp_dir("custom");
        let exe = dir.join("client.exe");
        fs::write(&exe, b"test").unwrap();
        let values = Placeholders::new("127.0.0.1", 25566, "127.0.0.1:25566", "1.21.4");
        let plan = custom_plan(
            &exe.to_string_lossy(),
            "--server {server} --port {port}",
            &values,
        )
        .unwrap();
        assert_eq!(plan.args, vec!["--server", "127.0.0.1", "--port", "25566"]);
        assert!(custom_plan("", "", &values).is_err());
        assert!(custom_plan(&dir.join("missing.exe").to_string_lossy(), "", &values).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn launch_plan_contains_the_client_jar_and_every_library() {
        let dir = temp_dir("launch classpath with spaces");
        let provisioned = Provisioned {
            version: "1.20.4".to_string(),
            main_class: "net.minecraft.client.main.Main".to_string(),
            classpath: vec!["libraries/a.jar".to_string(), "libraries/b.jar".to_string()],
            client_jar: "client.jar".to_string(),
            asset_index: "12".to_string(),
            java_major: 21,
            has_natives: true,
        };
        fs::write(
            dir.join("client.jar"),
            zip_bytes(&[("Main.class", b"main")]),
        )
        .unwrap();
        fs::create_dir_all(dir.join("libraries")).unwrap();
        fs::write(dir.join("libraries/a.jar"), b"a").unwrap();
        fs::write(dir.join("libraries/b.jar"), b"b").unwrap();
        fs::create_dir_all(dir.join("natives")).unwrap();
        fs::create_dir_all(dir.join("assets/indexes")).unwrap();
        fs::write(dir.join("assets/indexes/12.json"), br#"{"objects":{}}"#).unwrap();
        let plan = provisioned
            .launch_plan(
                &dir,
                Path::new("javaw.exe"),
                Some(21),
                "127.0.0.1:25566",
                PLAYER_NAME,
            )
            .expect("a complete instance must launch");
        let args = plan.args.join(" ");
        assert!(args.contains("--assetIndex 12"), "{args}");
        assert!(
            args.contains("--quickPlayMultiplayer 127.0.0.1:25566"),
            "{args}"
        );
        assert!(
            args.contains("--uuid 00000000-0000-0000-0000-000000000000"),
            "{args}"
        );
        assert!(args.contains("--accessToken 0"), "{args}");
        assert!(args.contains("--username CrafthostTest"), "{args}");
        assert!(args.contains("-Djava.library.path="), "{args}");
        assert_eq!(plan.program, PathBuf::from("javaw.exe"));
        assert!(
            args.contains(minecraft::NATIVE_ACCESS_FLAG),
            "Java 21 must hide the native-access warning: {args}"
        );
        let java17 = provisioned
            .launch_plan(
                &dir,
                Path::new("javaw.exe"),
                Some(17),
                "127.0.0.1:25566",
                PLAYER_NAME,
            )
            .expect("a complete instance must launch");
        assert!(
            !java17
                .args
                .iter()
                .any(|arg| arg == minecraft::NATIVE_ACCESS_FLAG),
            "Java 17 rejects the flag"
        );

        let cp_index = plan.args.iter().position(|arg| arg == "-cp").unwrap();
        let classpath = &plan.args[cp_index + 1];
        let separator = if cfg!(windows) { ';' } else { ':' };
        let entries: Vec<PathBuf> = classpath.split(separator).map(PathBuf::from).collect();
        assert_eq!(entries.len(), 3, "one jar and two libraries: {classpath}");
        assert_eq!(entries[0], dir.join("client.jar"));
        assert_eq!(entries[1], dir.join("libraries/a.jar"));
        assert_eq!(entries[2], dir.join("libraries/b.jar"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn launch_refuses_missing_client_or_library_before_the_jvm() {
        let dir = temp_dir("launch-missing");
        let mut provisioned = Provisioned {
            version: "1.21.4".to_string(),
            main_class: "net.minecraft.client.main.Main".to_string(),
            classpath: Vec::new(),
            client_jar: "client.jar".to_string(),
            asset_index: "17".to_string(),
            java_major: 21,
            has_natives: false,
        };
        let error = provisioned
            .launch_plan(
                &dir,
                Path::new("javaw.exe"),
                Some(21),
                "127.0.0.1:25566",
                PLAYER_NAME,
            )
            .expect_err("a missing client jar must not produce a launch plan");
        assert!(error.contains("client jar missing"), "{error}");

        fs::write(
            dir.join("client.jar"),
            zip_bytes(&[("Main.class", b"main")]),
        )
        .unwrap();
        provisioned.classpath = vec!["libraries/missing.jar".to_string()];
        let error = provisioned
            .launch_plan(
                &dir,
                Path::new("javaw.exe"),
                Some(21),
                "127.0.0.1:25566",
                PLAYER_NAME,
            )
            .expect_err("a missing library must not produce a launch plan");
        assert!(error.contains("library missing"), "{error}");
        assert!(
            !dir.join("client.log").exists(),
            "launch validation must run before a JVM log is opened"
        );

        provisioned.classpath.clear();
        fs::create_dir_all(dir.join("assets/indexes")).unwrap();
        fs::write(dir.join("assets/indexes/17.json"), br#"{"objects":{}}"#).unwrap();
        fs::write(dir.join("client.jar"), b"not a zip archive").unwrap();
        let error = provisioned
            .launch_plan(
                &dir,
                Path::new("javaw.exe"),
                Some(21),
                "127.0.0.1:25566",
                PLAYER_NAME,
            )
            .expect_err("a corrupt client jar must not produce a launch plan");
        assert!(error.contains("client jar is damaged"), "{error}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_legacy_jar_name_and_asset_index_are_kept() {
        let json: VersionMetaJson = serde_json::from_str(
            r#"{"jar":"1.5.2","assets":"pre-1.6","mainClass":"net.minecraft.launchwrapper.Launch","assetIndex":{"id":"pre-1.6","url":"https://example.invalid/index.json"},"downloads":{"client":{"url":"https://example.invalid/client.jar","size":1}},"libraries":[]}"#,
        )
        .unwrap();
        let meta = plan_from_meta(&json);
        assert_eq!(meta.client_jar, "1.5.2.jar");
        assert_eq!(meta.asset_index, "pre-1.6");
        assert_eq!(meta.client.unwrap().path, "1.5.2.jar");
    }

    /// A legacy profile names its client jar separately from the version id.
    /// Provisioning must download to that name and launch with it, while the
    /// legacy asset index remains the one passed to the client.
    #[test]
    fn a_legacy_jar_name_is_provisioned_and_launched() {
        use std::collections::HashMap;
        use std::net::TcpListener;
        use std::sync::Arc;

        let root = temp_dir("legacy-install");
        let dir = version_dir(&root, "1.6.4").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let base = format!("http://{address}");
        let client_jar = zip_bytes(&[("Main.class", b"main")]);
        let version_json = format!(
            r#"{{
                "jar":"1.5.2",
                "assets":"legacy",
                "mainClass":"net.minecraft.client.main.Main",
                "assetIndex":{{"id":"legacy","url":"{base}/assets/legacy.json"}},
                "downloads":{{"client":{{"url":"{base}/client.jar","size":{client_size}}}}},
                "libraries":[
                    {{"name":"org.example:lib:1.0","downloads":{{"artifact":{{"path":"org/example/lib/1.0/lib-1.0.jar","url":"{base}/lib.jar","size":3}}}}}}
                ]
            }}"#,
            client_size = client_jar.len()
        );
        let mut routes = HashMap::new();
        routes.insert("/version.json".to_string(), version_json.into_bytes());
        routes.insert("/client.jar".to_string(), client_jar);
        routes.insert("/lib.jar".to_string(), b"lib".to_vec());
        routes.insert(
            "/assets/legacy.json".to_string(),
            br#"{"objects":{}}"#.to_vec(),
        );
        let stop = Arc::new(AtomicBool::new(false));
        let hits = Arc::new(Mutex::new(Vec::<String>::new()));
        let server = {
            let stop = stop.clone();
            let hits = hits.clone();
            std::thread::spawn(move || serve_http(listener, routes, stop, hits))
        };

        let cancel = AtomicBool::new(false);
        let provisioned = provision_into(
            "1.6.4",
            Some(&format!("{base}/version.json")),
            &dir,
            &cancel,
            &mut |_, _| {},
        )
        .expect("a legacy layout install");
        assert_eq!(provisioned.client_jar, "1.5.2.jar");
        assert_eq!(provisioned.asset_index, "legacy");
        assert!(dir.join("1.5.2.jar").is_file());
        assert!(!dir.join("client.jar").exists());
        assert!(!dir.join("1.6.4").exists(), "no nested version folder");
        let plan = provisioned
            .launch_plan(
                &dir,
                Path::new("java"),
                Some(21),
                "127.0.0.1:25565",
                PLAYER_NAME,
            )
            .expect("the legacy install must launch");
        let cp_index = plan.args.iter().position(|arg| arg == "-cp").unwrap();
        let classpath = &plan.args[cp_index + 1];
        let separator = if cfg!(windows) { ';' } else { ':' };
        let entries: Vec<PathBuf> = classpath.split(separator).map(PathBuf::from).collect();
        assert_eq!(entries[0], dir.join("1.5.2.jar"));
        assert_eq!(entries[1], dir.join("org/example/lib/1.0/lib-1.0.jar"));
        assert!(plan.args.contains(&"--assetIndex".to_string()));
        assert!(plan.args.contains(&"legacy".to_string()));

        stop.store(true, Ordering::SeqCst);
        server.join().unwrap();
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn only_versions_with_a_modern_client_are_offered() {
        assert!(launchable_version("1.6.4"));
        assert!(launchable_version("1.12.2"));
        assert!(launchable_version("1.21.4"));
        assert!(!launchable_version("1.5.2"));
        assert!(!launchable_version("1.2.5"));
        assert!(launchable_version("24w14a"));
        assert!(!launchable_version(""));
    }

    #[test]
    fn older_versions_use_server_and_port_instead_of_quick_play() {
        assert!(supports_quick_play("1.20"));
        assert!(supports_quick_play("1.21.4"));
        assert!(!supports_quick_play("1.19.4"));
        let dir = temp_dir("older-launch");
        fs::write(
            dir.join("client.jar"),
            zip_bytes(&[("Main.class", b"main")]),
        )
        .unwrap();
        fs::create_dir_all(dir.join("assets/indexes")).unwrap();
        fs::write(dir.join("assets/indexes/1.12.json"), br#"{"objects":{}}"#).unwrap();
        let plan = Provisioned {
            version: "1.12.2".to_string(),
            main_class: "Main".to_string(),
            classpath: Vec::new(),
            client_jar: "client.jar".to_string(),
            asset_index: "1.12".to_string(),
            java_major: 8,
            has_natives: false,
        }
        .launch_plan(
            &dir,
            Path::new("java"),
            Some(21),
            "127.0.0.1:25565",
            PLAYER_NAME,
        )
        .unwrap();
        let args = plan.args.join(" ");
        assert!(args.contains("--server 127.0.0.1 --port 25565"), "{args}");
        assert!(!args.contains("--quickPlayMultiplayer"), "{args}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn address_splitting_handles_ipv6() {
        assert_eq!(
            split_address("[::1]:25565"),
            Some(("[::1]".to_string(), "25565".to_string()))
        );
        assert_eq!(
            split_address("play.example.com:25566"),
            Some(("play.example.com".to_string(), "25566".to_string()))
        );
        assert_eq!(split_address("no-port"), None);
    }

    #[test]
    fn the_last_matching_rule_decides_like_the_official_launcher() {
        let allow_all = Rule {
            action: "allow".to_string(),
            os: None,
            features: None,
        };
        let deny_current = Rule {
            action: "disallow".to_string(),
            os: Some(OsRule {
                name: Some(current_os_name().to_string()),
                arch: None,
            }),
            features: None,
        };
        assert!(
            !rules_allow(&[allow_all, deny_current]),
            "a later disallow must override an earlier allow-all"
        );
        let deny_all = Rule {
            action: "disallow".to_string(),
            os: None,
            features: None,
        };
        let allow_current = Rule {
            action: "allow".to_string(),
            os: Some(OsRule {
                name: Some(current_os_name().to_string()),
                arch: None,
            }),
            features: None,
        };
        assert!(!rules_allow(&[allow_current, deny_all]));
        let deny_all_first = Rule {
            action: "disallow".to_string(),
            os: None,
            features: None,
        };
        let final_allow = Rule {
            action: "allow".to_string(),
            os: None,
            features: None,
        };
        assert!(rules_allow(&[deny_all_first, final_allow]));
    }

    #[test]
    fn rules_allow_windows_x64_and_reject_other_platforms() {
        let windows = Rule {
            action: "allow".to_string(),
            os: Some(OsRule {
                name: Some("windows".to_string()),
                arch: None,
            }),
            features: None,
        };
        let linux = Rule {
            action: "allow".to_string(),
            os: Some(OsRule {
                name: Some("linux".to_string()),
                arch: None,
            }),
            features: None,
        };
        assert!(rules_allow(&[]));
        assert_eq!(rules_allow(std::slice::from_ref(&windows)), cfg!(windows));
        assert_eq!(
            rules_allow(std::slice::from_ref(&linux)),
            cfg!(not(windows))
        );
    }

    #[test]
    fn natives_are_extracted_without_meta_entries() {
        let dir = temp_dir("natives");
        let jar = dir.join("natives.jar");
        {
            let file = fs::File::create(&jar).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default();
            zip.start_file("META-INF/MANIFEST.MF", options).unwrap();
            zip.write_all(b"meta").unwrap();
            zip.start_file("lwjgl.dll", options).unwrap();
            zip.write_all(b"native").unwrap();
            zip.finish().unwrap();
        }
        let target = dir.join("out");
        fs::create_dir_all(&target).unwrap();
        extract_natives(&jar, &target, &[]).unwrap();
        assert_eq!(fs::read(target.join("lwjgl.dll")).unwrap(), b"native");
        assert!(!target.join("MANIFEST.MF").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn maven_names_map_to_library_paths() {
        assert_eq!(
            maven_path("org.lwjgl:lwjgl:3.3.3").as_deref(),
            Some("org/lwjgl/lwjgl/3.3.3/lwjgl-3.3.3.jar")
        );
        assert_eq!(
            maven_path("org.lwjgl:lwjgl:3.3.3:natives-windows").as_deref(),
            Some("org/lwjgl/lwjgl/3.3.3/lwjgl-3.3.3-natives-windows.jar")
        );
    }

    #[test]
    fn a_version_without_a_client_download_is_refused() {
        let json: VersionMetaJson =
            serde_json::from_str(r#"{"mainClass":"Main","assetIndex":{"id":"1"},"libraries":[]}"#)
                .unwrap();
        let meta = plan_from_meta(&json);
        assert!(meta.client.is_none());
    }
}
