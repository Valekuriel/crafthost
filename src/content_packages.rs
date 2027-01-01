//! Signed downloadable content packages from the Crafthost site.
//!
//! The binary stays the core; themes, guides, translations, loader lists and
//! the feature-flag definitions travel in a signed `.crafthostpack` file. A
//! package is only used when its ECDSA P-256 signature, manifest, channel,
//! minimum app version and every file SHA-256 check pass. Anything else is
//! rejected and the last valid package (or the built-in content) stays in use.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use base64::Engine as _;
use egui::Color32;
use ring::signature::{UnparsedPublicKey, ECDSA_P256_SHA256_FIXED};
use serde::{Deserialize, Serialize};

use crate::feature_flags::{ALG, FEATURE_PUBLIC_KEY, KEY_ID};
use crate::theme::Palette;
use crate::update::Channel;

pub const MAGIC: &[u8; 8] = b"CFHPACK1";
pub const FORMAT: u32 = 1;
pub const REQUIRED_PATHS: [&str; 5] = [
    "data/feature_flags.json",
    "data/guides.json",
    "data/loaders.json",
    "data/themes.json",
    "data/translations.json",
];
const MAX_MANIFEST_BYTES: usize = 512 * 1024;
const MAX_FILE_BYTES: u64 = 1024 * 1024;
const MAX_PACKAGE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_META_BYTES: u64 = 128 * 1024;
const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const HTTP_RECV_TIMEOUT: Duration = Duration::from_secs(30);
const HTTP_GLOBAL_TIMEOUT: Duration = Duration::from_secs(180);
const USER_AGENT: &str = concat!("Crafthost/", env!("CARGO_PKG_VERSION"));

// ---------------------------------------------------------------- wire types

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
struct Envelope {
    #[serde(default)]
    alg: String,
    #[serde(default)]
    key_id: String,
    #[serde(default)]
    payload: String,
    #[serde(default)]
    signature: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct PackageFile {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct PackagePayload {
    pub kind: String,
    pub format: u32,
    pub name: String,
    pub version: String,
    pub channel: String,
    pub min_app_version: String,
    pub created_at: String,
    pub files: Vec<PackageFile>,
    pub total_size: u64,
    pub files_sha256: String,
}

#[derive(Clone, Debug, Deserialize)]
struct MetaManifest {
    #[serde(default)]
    v: u32,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    channel: String,
    #[serde(default)]
    app_version: String,
    package: MetaPackage,
}

#[derive(Clone, Debug, Deserialize)]
struct MetaPackage {
    name: String,
    version: String,
    channel: String,
    format: u32,
    min_app_version: String,
    filename: String,
    url: String,
    size: u64,
    sha256: String,
    total_size: u64,
    files_sha256: String,
    created_at: String,
}

/// What the app shows about the installed package. Stored next to the package
/// as `active.json` / `previous.json`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ContentInfo {
    pub name: String,
    pub version: String,
    pub channel: String,
    pub format: u32,
    pub min_app_version: String,
    pub filename: String,
    pub size: u64,
    pub sha256: String,
    pub total_size: u64,
    pub files_sha256: String,
    pub created_at: String,
    pub files_count: usize,
    /// "server" or "saved copy".
    pub source: String,
    pub installed_at: String,
}

// -------------------------------------------------------------- content data

#[derive(Clone, Debug, Deserialize)]
struct ThemesFile {
    themes: Vec<ThemeEntry>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ThemeEntry {
    pub id: String,
    pub label: String,
    pub colors: HashMap<String, [u8; 3]>,
}

#[derive(Clone, Debug, Deserialize)]
struct LoadersFile {
    loaders: Vec<LoaderEntry>,
    #[serde(default)]
    proxy_versions: HashMap<String, Vec<String>>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct LoaderEntry {
    pub id: String,
    pub label: String,
    pub software: String,
    pub description: String,
}

#[derive(Clone, Debug, Deserialize)]
struct TranslationsFile {
    default_locale: String,
    locales: HashMap<String, HashMap<String, String>>,
}

#[derive(Clone, Debug, Deserialize)]
struct FlagsFile {
    flags: Vec<FlagDefinition>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct FlagDefinition {
    pub key: String,
    pub title: String,
    pub description: String,
    pub stage: String,
    pub enabled: bool,
}

#[derive(Clone, Debug, Deserialize)]
struct GuidesFile {
    page: serde_json::Value,
}

/// Optional Discord bot manifest from `data/discord_bot.json`. The manifest
/// carries only commands and switches; a bot token never belongs in a package.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct DiscordBotContent {
    pub schema: u32,
    pub name: String,
    pub description: String,
    pub commands: Vec<DiscordBotCommand>,
    #[serde(default)]
    pub features: DiscordBotFeatures,
    #[serde(default)]
    pub application_id: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct DiscordBotCommand {
    pub name: String,
    pub description: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct DiscordBotFeatures {
    #[serde(default)]
    pub status_message: bool,
    #[serde(default)]
    pub webhook_events: bool,
}

#[derive(Clone, Debug, Default)]
pub struct ContentData {
    pub themes: Vec<ThemeEntry>,
    pub loaders: Vec<LoaderEntry>,
    pub proxy_versions: HashMap<String, Vec<String>>,
    pub default_locale: String,
    pub translations: HashMap<String, String>,
    pub flags: Vec<FlagDefinition>,
    pub guides_title: String,
    pub guides_blocks: usize,
    pub discord_bot: Option<DiscordBotContent>,
}

#[derive(Clone, Debug)]
pub struct ParsedPackage {
    pub payload: PackagePayload,
    pub content: ContentData,
    pub size: u64,
    pub sha256: String,
}

// -------------------------------------------------------------- runtime state

struct LoaderRuntime {
    label: &'static str,
    description: &'static str,
}

struct Runtime {
    themes: HashMap<String, &'static Palette>,
    loaders: HashMap<String, LoaderRuntime>,
    proxy_versions: HashMap<String, &'static [&'static str]>,
    translations: HashMap<String, &'static str>,
    flags: Vec<FlagDefinition>,
    guides_title: String,
    guides_blocks: usize,
    discord_bot: Option<DiscordBotContent>,
}

static ACTIVE: RwLock<Option<Runtime>> = RwLock::new(None);

fn leak_string(text: &str) -> &'static str {
    Box::leak(text.to_string().into_boxed_str())
}

fn apply_content(data: &ContentData) {
    let mut themes = HashMap::new();
    for entry in &data.themes {
        if let Ok(palette) = palette_from_colors(&entry.colors) {
            themes.insert(entry.id.clone(), &*Box::leak(Box::new(palette)));
        }
    }
    let mut loaders = HashMap::new();
    for entry in &data.loaders {
        loaders.insert(
            entry.id.clone(),
            LoaderRuntime {
                label: leak_string(&entry.label),
                description: leak_string(&entry.description),
            },
        );
    }
    let mut proxy_versions = HashMap::new();
    for (id, versions) in &data.proxy_versions {
        let list: Vec<&'static str> = versions.iter().map(|v| leak_string(v)).collect();
        proxy_versions.insert(id.clone(), &*Box::leak(list.into_boxed_slice()));
    }
    let mut translations = HashMap::new();
    for (key, value) in &data.translations {
        translations.insert(key.clone(), leak_string(value));
    }
    let runtime = Runtime {
        themes,
        loaders,
        proxy_versions,
        translations,
        flags: data.flags.clone(),
        guides_title: data.guides_title.clone(),
        guides_blocks: data.guides_blocks,
        discord_bot: data.discord_bot.clone(),
    };
    if let Ok(mut guard) = ACTIVE.write() {
        *guard = Some(runtime);
    }
}

/// Drops every override; the built-in themes, loaders and labels apply again.
pub fn clear_active() {
    if let Ok(mut guard) = ACTIVE.write() {
        *guard = None;
    }
}

pub fn theme_palette(id: &str) -> Option<&'static Palette> {
    ACTIVE
        .read()
        .ok()
        .and_then(|guard| guard.as_ref().and_then(|rt| rt.themes.get(id).copied()))
}

pub fn translate(key: &str) -> Option<&'static str> {
    ACTIVE.read().ok().and_then(|guard| {
        guard
            .as_ref()
            .and_then(|rt| rt.translations.get(key).copied())
    })
}

pub fn loader_label(id: &str) -> Option<&'static str> {
    ACTIVE.read().ok().and_then(|guard| {
        guard
            .as_ref()
            .and_then(|rt| rt.loaders.get(id).map(|entry| entry.label))
    })
}

pub fn loader_description(id: &str) -> Option<&'static str> {
    ACTIVE.read().ok().and_then(|guard| {
        guard
            .as_ref()
            .and_then(|rt| rt.loaders.get(id).map(|entry| entry.description))
    })
}

pub fn loader_proxy_versions(id: &str) -> Option<&'static [&'static str]> {
    ACTIVE.read().ok().and_then(|guard| {
        guard
            .as_ref()
            .and_then(|rt| rt.proxy_versions.get(id).copied())
    })
}

/// Flag definitions from the active content package, if one is installed.
/// They describe the flags for the UI; a feature still needs the server-signed
/// feature flag before it is enabled.
pub fn active_flag_definitions() -> Vec<FlagDefinition> {
    ACTIVE
        .read()
        .ok()
        .and_then(|guard| guard.as_ref().map(|rt| rt.flags.clone()))
        .unwrap_or_default()
}

/// Discord bot manifest from the active content package, if installed.
pub fn active_discord_bot() -> Option<DiscordBotContent> {
    ACTIVE
        .read()
        .ok()
        .and_then(|guard| guard.as_ref().and_then(|rt| rt.discord_bot.clone()))
}

pub fn active_guides_title() -> Option<String> {
    ACTIVE
        .read()
        .ok()
        .and_then(|guard| guard.as_ref().map(|rt| rt.guides_title.clone()))
}

/// Number of guide blocks in the active content package, if installed.
pub fn active_guides_blocks() -> usize {
    ACTIVE
        .read()
        .ok()
        .and_then(|guard| guard.as_ref().map(|rt| rt.guides_blocks))
        .unwrap_or(0)
}

// ----------------------------------------------------------------- helpers

fn decode_base64url(text: &str) -> Result<Vec<u8>, String> {
    let trimmed = text.trim();
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(trimmed.trim_end_matches('='))
        .map_err(|_| "invalid base64url".to_string())
}

fn valid_sha256(text: &str) -> bool {
    text.len() == 64
        && text
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

/// Accepts 3 or 4 numeric parts and an optional `-pre` / `+build` suffix.
pub fn valid_version(text: &str) -> bool {
    if text.is_empty() || text.len() > 64 {
        return false;
    }
    let core = text.split(['-', '+']).next().unwrap_or("").to_string();
    let parts: Vec<&str> = core.split('.').collect();
    if parts.len() != 3 && parts.len() != 4 {
        return false;
    }
    if parts
        .iter()
        .any(|part| part.is_empty() || part.len() > 9 || !part.chars().all(|c| c.is_ascii_digit()))
    {
        return false;
    }
    if let Some((_, suffix)) = text.split_once(['-', '+']) {
        if suffix.is_empty()
            || !suffix
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
        {
            return false;
        }
    }
    true
}

/// Compares numeric versions; missing parts count as zero. A pre-release sorts
/// before the plain release; build metadata is ignored.
pub fn compare_versions(left: &str, right: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    fn parts(text: &str) -> (Vec<u64>, Vec<String>) {
        let (core, pre) = match text.split_once('-') {
            Some((core, rest)) => (core, rest.split('+').next().unwrap_or("")),
            None => (text.split('+').next().unwrap_or(text), ""),
        };
        let mut nums: Vec<u64> = core
            .split('.')
            .map(|part| part.parse::<u64>().unwrap_or(0))
            .collect();
        while nums.len() < 4 {
            nums.push(0);
        }
        let pre = if pre.is_empty() {
            Vec::new()
        } else {
            pre.split('.').map(|s| s.to_string()).collect()
        };
        (nums, pre)
    }
    let (left_nums, left_pre) = parts(left);
    let (right_nums, right_pre) = parts(right);
    match left_nums.cmp(&right_nums) {
        Ordering::Equal => {}
        other => return other,
    }
    match (left_pre.is_empty(), right_pre.is_empty()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        (false, false) => {
            for (a, b) in left_pre.iter().zip(right_pre.iter()) {
                let ord = match (a.parse::<u64>(), b.parse::<u64>()) {
                    (Ok(x), Ok(y)) => x.cmp(&y),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    (Err(_), Err(_)) => a.cmp(b),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            left_pre.len().cmp(&right_pre.len())
        }
    }
}

fn valid_path(path: &str) -> bool {
    if path.len() > 160 || !path.starts_with("data/") || path.contains("..") {
        return false;
    }
    path.split('/').all(|seg| {
        !seg.is_empty()
            && seg != "."
            && seg
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.')
    })
}

fn files_digest(files: &[PackageFile]) -> String {
    let mut text = String::new();
    for file in files {
        text.push_str(&file.path);
        text.push('\0');
        text.push_str(&file.sha256);
        text.push('\n');
    }
    crate::minecraft::sha256_hex(text.as_bytes())
}

fn decode_envelope(envelope_json: &str) -> Result<Vec<u8>, String> {
    let envelope: Envelope =
        serde_json::from_str(envelope_json).map_err(|_| "answer is not valid JSON".to_string())?;
    if envelope.alg != ALG || envelope.key_id != KEY_ID {
        return Err("answer uses an unknown signature".to_string());
    }
    let payload_bytes = decode_base64url(&envelope.payload)?;
    let signature = decode_base64url(&envelope.signature)?;
    if signature.len() != 64 {
        return Err("signature has the wrong length".to_string());
    }
    let public_key = decode_base64url(FEATURE_PUBLIC_KEY)?;
    UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, public_key)
        .verify(&payload_bytes, &signature)
        .map_err(|_| "signature is not valid".to_string())?;
    Ok(payload_bytes)
}

fn validate_manifest_payload(
    payload: &PackagePayload,
    expected_channel: &str,
    app_version: &str,
) -> Result<(), String> {
    if payload.kind != "crafthost-content-package" {
        return Err("unknown package kind".to_string());
    }
    if payload.format != FORMAT {
        return Err(format!("unsupported package format {}", payload.format));
    }
    if payload.name.trim().is_empty() || payload.name.len() > 120 {
        return Err("invalid package name".to_string());
    }
    if !valid_version(&payload.version) {
        return Err("invalid package version".to_string());
    }
    if !["stable", "beta", "dev"].contains(&payload.channel.as_str()) {
        return Err("unknown package channel".to_string());
    }
    if payload.channel != expected_channel {
        return Err("package is for another channel".to_string());
    }
    if !valid_version(&payload.min_app_version) {
        return Err("invalid minimum app version".to_string());
    }
    if compare_versions(&payload.min_app_version, app_version) == std::cmp::Ordering::Greater {
        return Err(format!(
            "package needs app version {} or newer; this app is {app_version}",
            payload.min_app_version
        ));
    }
    if payload.created_at.trim().is_empty() || payload.created_at.len() > 64 {
        return Err("invalid created_at".to_string());
    }
    if payload.files.is_empty() || payload.files.len() > 64 {
        return Err("invalid file list".to_string());
    }
    let mut previous = String::new();
    let mut total: u64 = 0;
    for file in &payload.files {
        if !valid_path(&file.path) {
            return Err(format!("unsafe file path {}", file.path));
        }
        if file.path <= previous {
            return Err("file list is not sorted or has duplicates".to_string());
        }
        previous = file.path.clone();
        if file.size > MAX_FILE_BYTES {
            return Err(format!("file {} is too large", file.path));
        }
        if !valid_sha256(&file.sha256) {
            return Err(format!("file {} has an invalid SHA-256", file.path));
        }
        total = total
            .checked_add(file.size)
            .ok_or_else(|| "package size overflow".to_string())?;
    }
    for required in REQUIRED_PATHS {
        if !payload.files.iter().any(|f| f.path == required) {
            return Err(format!("package is missing {required}"));
        }
    }
    if total != payload.total_size {
        return Err("package total size does not match its files".to_string());
    }
    if total > MAX_PACKAGE_BYTES {
        return Err("package is too large".to_string());
    }
    if !valid_sha256(&payload.files_sha256) || files_digest(&payload.files) != payload.files_sha256
    {
        return Err("package file checksum total is not valid".to_string());
    }
    Ok(())
}

fn palette_from_colors(colors: &HashMap<String, [u8; 3]>) -> Result<Palette, String> {
    let get = |name: &str| -> Result<Color32, String> {
        let rgb = colors
            .get(name)
            .ok_or_else(|| format!("theme is missing color {name}"))?;
        Ok(Color32::from_rgb(rgb[0], rgb[1], rgb[2]))
    };
    Ok(Palette {
        sidebar: get("sidebar")?,
        bg: get("bg")?,
        panel: get("panel")?,
        card: get("card")?,
        card_hover: get("card_hover")?,
        card_selected: get("card_selected")?,
        input: get("input")?,
        line: get("line")?,
        line_strong: get("line_strong")?,
        text: get("text")?,
        text_strong: get("text_strong")?,
        muted: get("muted")?,
        label_muted: get("label_muted")?,
        accent: get("accent")?,
        accent_hover: get("accent_hover")?,
        accent_dim: get("accent_dim")?,
        on_accent: get("on_accent")?,
        red: get("red")?,
        red_dim: get("red_dim")?,
        blue: get("blue")?,
        scroll_track: get("scroll_track")?,
        scroll_handle: get("scroll_handle")?,
        scroll_handle_hover: get("scroll_handle_hover")?,
    })
}

fn parse_content(files: &HashMap<&str, &[u8]>) -> Result<ContentData, String> {
    let read_json = |name: &str| -> Result<&[u8], String> {
        let bytes = files
            .get(name)
            .ok_or_else(|| format!("package is missing {name}"))?;
        Ok(*bytes)
    };
    let mut content = ContentData::default();

    let themes: ThemesFile = serde_json::from_slice(read_json("data/themes.json")?)
        .map_err(|_| "data/themes.json is not valid".to_string())?;
    if themes.themes.is_empty() || themes.themes.len() > 32 {
        return Err("themes list is empty or too long".to_string());
    }
    let mut seen = HashSet::new();
    for entry in &themes.themes {
        if entry.id.is_empty()
            || entry.id.len() > 40
            || !entry
                .id
                .chars()
                .all(|c| c.is_ascii_lowercase() || c == '_' || c.is_ascii_digit())
            || !seen.insert(entry.id.clone())
        {
            return Err("theme has an invalid or duplicate id".to_string());
        }
        if entry.label.trim().is_empty() || entry.label.len() > 80 {
            return Err("theme has an invalid label".to_string());
        }
        palette_from_colors(&entry.colors)
            .map_err(|error| format!("theme {} is not valid: {error}", entry.id))?;
    }
    content.themes = themes.themes;

    let loaders: LoadersFile = serde_json::from_slice(read_json("data/loaders.json")?)
        .map_err(|_| "data/loaders.json is not valid".to_string())?;
    if loaders.loaders.is_empty() || loaders.loaders.len() > 64 {
        return Err("loader list is empty or too long".to_string());
    }
    let valid_id = |id: &str| {
        !id.is_empty()
            && id.len() <= 40
            && id
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    };
    let mut loader_ids = HashSet::new();
    for entry in &loaders.loaders {
        if !valid_id(&entry.id) || !loader_ids.insert(entry.id.clone()) {
            return Err("loader has an invalid or duplicate id".to_string());
        }
        if entry.label.trim().is_empty()
            || entry.label.len() > 80
            || entry.software.trim().is_empty()
            || entry.software.len() > 80
            || entry.description.len() > 2000
        {
            return Err(format!("loader {} is not valid", entry.id));
        }
    }
    for (id, versions) in &loaders.proxy_versions {
        if !valid_id(id) || versions.is_empty() || versions.len() > 20 {
            return Err("proxy version list is not valid".to_string());
        }
        if versions
            .iter()
            .any(|v| v.is_empty() || v.len() > 40 || v.chars().any(char::is_whitespace))
        {
            return Err("proxy version entry is not valid".to_string());
        }
    }
    content.loaders = loaders.loaders;
    content.proxy_versions = loaders.proxy_versions;

    let translations: TranslationsFile =
        serde_json::from_slice(read_json("data/translations.json")?)
            .map_err(|_| "data/translations.json is not valid".to_string())?;
    if translations.default_locale.is_empty() || translations.default_locale.len() > 20 {
        return Err("translations have no default locale".to_string());
    }
    let default_map = translations
        .locales
        .get(&translations.default_locale)
        .ok_or_else(|| "translations are missing the default locale".to_string())?;
    if default_map.is_empty() || default_map.len() > 2000 {
        return Err("default translation table is empty or too long".to_string());
    }
    for (key, value) in default_map {
        if key.is_empty() || key.len() > 120 || value.len() > 4000 {
            return Err("translation entry is not valid".to_string());
        }
    }
    content.default_locale = translations.default_locale;
    content.translations = default_map.clone();

    let flags: FlagsFile = serde_json::from_slice(read_json("data/feature_flags.json")?)
        .map_err(|_| "data/feature_flags.json is not valid".to_string())?;
    if flags.flags.len() > 200 {
        return Err("feature flag definition list is too long".to_string());
    }
    let mut keys = HashSet::new();
    for flag in &flags.flags {
        if flag.key.is_empty()
            || flag.key.len() > 80
            || !keys.insert(flag.key.clone())
            || flag.title.len() > 200
            || flag.description.len() > 2000
            || !["stable", "beta", "dev"].contains(&flag.stage.as_str())
        {
            return Err("feature flag definition is not valid".to_string());
        }
    }
    content.flags = flags.flags;

    let guides: GuidesFile = serde_json::from_slice(read_json("data/guides.json")?)
        .map_err(|_| "data/guides.json is not valid".to_string())?;
    let page = guides
        .page
        .as_object()
        .ok_or_else(|| "data/guides.json has no page".to_string())?;
    for field in ["eyebrow", "title", "lead_html", "aside_html"] {
        if !page.get(field).is_some_and(|v| v.is_string()) {
            return Err(format!("data/guides.json is missing {field}"));
        }
    }
    let blocks = page
        .get("blocks")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "data/guides.json has no blocks".to_string())?;
    if blocks.is_empty() || blocks.len() > 32 {
        return Err("data/guides.json blocks are empty or too long".to_string());
    }
    for block in blocks {
        let Some(obj) = block.as_object() else {
            return Err("data/guides.json block is not an object".to_string());
        };
        if !obj.get("id").is_some_and(|v| v.is_string())
            || !obj.get("title").is_some_and(|v| v.is_string())
            || !obj.get("html").is_some_and(|v| v.is_string())
        {
            return Err("data/guides.json block is incomplete".to_string());
        }
    }
    content.guides_title = page
        .get("title")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    content.guides_blocks = blocks.len();

    if let Some(bytes) = files.get("data/discord_bot.json") {
        content.discord_bot = parse_discord_bot(bytes)?;
    }

    Ok(content)
}

fn has_forbidden_token_key(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Array(items) => items.iter().any(has_forbidden_token_key),
        serde_json::Value::Object(map) => map.iter().any(|(key, child)| {
            let key = key.to_ascii_lowercase();
            matches!(key.as_str(), "token" | "bot_token" | "discord_token")
                || has_forbidden_token_key(child)
        }),
        _ => false,
    }
}

/// Reads the optional Discord bot manifest. An unknown schema is ignored so a
/// newer package still works in an older app; a token field is rejected.
fn parse_discord_bot(bytes: &[u8]) -> Result<Option<DiscordBotContent>, String> {
    let value: serde_json::Value = serde_json::from_slice(bytes)
        .map_err(|_| "data/discord_bot.json is not valid".to_string())?;
    if has_forbidden_token_key(&value) {
        return Err("data/discord_bot.json must not contain a bot token".to_string());
    }
    let schema = value
        .get("schema")
        .and_then(|schema| schema.as_u64())
        .ok_or_else(|| "data/discord_bot.json has no schema".to_string())?;
    if schema != 1 {
        return Ok(None);
    }
    let bot: DiscordBotContent = serde_json::from_value(value)
        .map_err(|_| "data/discord_bot.json is not valid".to_string())?;
    if bot.name.trim().is_empty() || bot.name.len() > 80 {
        return Err("data/discord_bot.json has an invalid name".to_string());
    }
    if bot.description.len() > 400 {
        return Err("data/discord_bot.json has an invalid description".to_string());
    }
    if bot.commands.is_empty() || bot.commands.len() > 20 {
        return Err("data/discord_bot.json has an invalid command list".to_string());
    }
    if !bot.application_id.is_empty()
        && (bot.application_id.len() > 25
            || !bot.application_id.chars().all(|c| c.is_ascii_digit()))
    {
        return Err("data/discord_bot.json has an invalid application id".to_string());
    }
    let mut seen = HashSet::new();
    for command in &bot.commands {
        let name_ok = !command.name.is_empty()
            && command.name.len() <= 32
            && command
                .name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
            && seen.insert(command.name.clone());
        if !name_ok || command.description.trim().is_empty() || command.description.len() > 100 {
            return Err("data/discord_bot.json has an invalid command".to_string());
        }
    }
    Ok(Some(bot))
}

/// Verifies a package container completely: signature, manifest, channel,
/// minimum app version, every file SHA-256 and every content file.
pub fn parse_package(
    bytes: &[u8],
    expected_channel: &str,
    app_version: &str,
) -> Result<ParsedPackage, String> {
    if bytes.len() < 12 {
        return Err("package is truncated".to_string());
    }
    if bytes.len() as u64 > MAX_PACKAGE_BYTES {
        return Err("package is too large".to_string());
    }
    if &bytes[..8] != MAGIC {
        return Err("package has an unknown format".to_string());
    }
    let manifest_len = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
    if manifest_len == 0 || manifest_len > MAX_MANIFEST_BYTES || 12 + manifest_len > bytes.len() {
        return Err("package manifest has the wrong size".to_string());
    }
    let manifest_json = std::str::from_utf8(&bytes[12..12 + manifest_len])
        .map_err(|_| "package manifest is not text".to_string())?;
    let payload_bytes = decode_envelope(manifest_json)?;
    let payload: PackagePayload = serde_json::from_slice(&payload_bytes)
        .map_err(|_| "package manifest payload is not valid JSON".to_string())?;
    validate_manifest_payload(&payload, expected_channel, app_version)?;
    let data = &bytes[12 + manifest_len..];
    if data.len() as u64 != payload.total_size {
        return Err("package data has the wrong size".to_string());
    }
    let mut offset = 0usize;
    let mut slices: HashMap<&str, &[u8]> = HashMap::new();
    for file in &payload.files {
        let end = offset
            .checked_add(file.size as usize)
            .ok_or_else(|| "package data is too large".to_string())?;
        if end > data.len() {
            return Err("package data is truncated".to_string());
        }
        let slice = &data[offset..end];
        let actual = crate::minecraft::sha256_hex(slice);
        if actual != file.sha256 {
            return Err(format!("checksum mismatch for {}", file.path));
        }
        slices.insert(file.path.as_str(), slice);
        offset = end;
    }
    if offset != data.len() {
        return Err("package has extra data".to_string());
    }
    let content = parse_content(&slices)?;
    Ok(ParsedPackage {
        payload,
        content,
        size: bytes.len() as u64,
        sha256: crate::minecraft::sha256_hex(bytes),
    })
}

fn verify_meta_envelope(
    envelope_json: &str,
    expected_channel: &str,
    app_version: &str,
) -> Result<MetaManifest, String> {
    let payload_bytes = decode_envelope(envelope_json)?;
    let meta: MetaManifest = serde_json::from_slice(&payload_bytes)
        .map_err(|_| "content manifest payload is not valid JSON".to_string())?;
    if meta.v != 1 || meta.kind != "crafthost-content-manifest" {
        return Err("content manifest has an unknown version".to_string());
    }
    if meta.channel != expected_channel || meta.package.channel != expected_channel {
        return Err("content manifest is for another channel".to_string());
    }
    if meta.app_version != app_version {
        return Err("content manifest is for another app version".to_string());
    }
    let pkg = &meta.package;
    if pkg.name.trim().is_empty()
        || pkg.name.len() > 120
        || !valid_version(&pkg.version)
        || pkg.format != FORMAT
        || !valid_version(&pkg.min_app_version)
        || pkg.created_at.trim().is_empty()
    {
        return Err("content manifest package metadata is not valid".to_string());
    }
    if compare_versions(&pkg.min_app_version, app_version) == std::cmp::Ordering::Greater {
        return Err("content package needs a newer app version".to_string());
    }
    if pkg.filename.is_empty()
        || pkg.filename.len() > 120
        || !pkg.filename.ends_with(".crafthostpack")
        || pkg.filename.contains(['/', '\\', ' '])
    {
        return Err("content manifest file name is not valid".to_string());
    }
    if pkg.size == 0
        || pkg.size > MAX_PACKAGE_BYTES
        || pkg.total_size > MAX_PACKAGE_BYTES
        || !valid_sha256(&pkg.sha256)
        || !valid_sha256(&pkg.files_sha256)
    {
        return Err("content manifest checksums are not valid".to_string());
    }
    if !pkg.url.starts_with("/api/content/package?")
        || pkg.url.len() > 300
        || pkg.url.chars().any(char::is_whitespace)
    {
        return Err("content manifest download path is not valid".to_string());
    }
    Ok(meta)
}

fn site_origin(manifest_url: &str) -> String {
    let base = manifest_url.trim().trim_end_matches('/');
    base.strip_suffix("/updates.json")
        .or_else(|| base.rsplit_once('/').map(|(head, _)| head))
        .unwrap_or(base)
        .trim_end_matches('/')
        .to_string()
}

fn validate_url(url: &str) -> Result<(), String> {
    if url.len() > 2048 || url.chars().any(char::is_whitespace) {
        return Err("content URL is not valid".to_string());
    }
    if url.starts_with("https://") && url.len() > "https://".len() {
        return Ok(());
    }
    let local = url.starts_with("http://127.0.0.1:")
        || url.starts_with("http://localhost:")
        || url.starts_with("http://[::1]:");
    #[cfg(debug_assertions)]
    let local = local || url.starts_with("http://10.0.2.2:");
    if local {
        return Ok(());
    }
    Err("content URL must use HTTPS (or loopback in tests)".to_string())
}

fn manifest_url(manifest_url: &str, channel: Channel, app_version: &str) -> Result<String, String> {
    let url = format!(
        "{}/api/content/manifest?channel={}&app_version={app_version}",
        site_origin(manifest_url),
        channel.as_str()
    );
    validate_url(&url)?;
    Ok(url)
}

fn fetch_meta(
    manifest_url_text: &str,
    channel: Channel,
    app_version: &str,
) -> Result<Option<MetaManifest>, String> {
    let url = manifest_url(manifest_url_text, channel, app_version)?;
    let response = ureq::get(&url)
        .config()
        .timeout_connect(Some(HTTP_CONNECT_TIMEOUT))
        .timeout_recv_response(Some(HTTP_RECV_TIMEOUT))
        .timeout_global(Some(HTTP_GLOBAL_TIMEOUT))
        .build()
        .header("User-Agent", USER_AGENT)
        .call();
    let mut response = match response {
        Ok(response) => response,
        Err(ureq::Error::StatusCode(404)) => return Ok(None),
        Err(error) => return Err(format!("could not reach the Crafthost site: {error}")),
    };
    let text = response
        .body_mut()
        .with_config()
        .limit(MAX_META_BYTES)
        .read_to_string()
        .map_err(|error| format!("could not read the content manifest: {error}"))?;
    verify_meta_envelope(&text, channel.as_str(), app_version)
        .map(Some)
        .map_err(|error| format!("content manifest rejected: {error}"))
}

// --------------------------------------------------------------- storage

fn channel_dir(dir: &Path, channel: Channel) -> PathBuf {
    dir.join("content").join(channel.as_str())
}

fn active_path(dir: &Path, channel: Channel) -> PathBuf {
    channel_dir(dir, channel).join("active.crafthostpack")
}

fn previous_path(dir: &Path, channel: Channel) -> PathBuf {
    channel_dir(dir, channel).join("previous.crafthostpack")
}

fn meta_path(dir: &Path, channel: Channel, slot: &str) -> PathBuf {
    channel_dir(dir, channel).join(format!("{slot}.json"))
}

fn now_iso() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

fn read_meta(path: &Path) -> Option<ContentInfo> {
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

fn write_meta(path: &Path, info: &ContentInfo) -> Result<(), String> {
    let text = serde_json::to_string_pretty(info).map_err(|e| e.to_string())?;
    write_atomic(path, text.as_bytes())
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    }
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, bytes)
        .map_err(|error| format!("could not write {}: {error}", tmp.display()))?;
    if path.exists() {
        let _ = fs::remove_file(path);
    }
    fs::rename(&tmp, path).map_err(|error| format!("could not finish {}: {error}", path.display()))
}

fn info_from_parsed(parsed: &ParsedPackage, filename: &str, source: &str) -> ContentInfo {
    ContentInfo {
        name: parsed.payload.name.clone(),
        version: parsed.payload.version.clone(),
        channel: parsed.payload.channel.clone(),
        format: parsed.payload.format,
        min_app_version: parsed.payload.min_app_version.clone(),
        filename: filename.to_string(),
        size: parsed.size,
        sha256: parsed.sha256.clone(),
        total_size: parsed.payload.total_size,
        files_sha256: parsed.payload.files_sha256.clone(),
        created_at: parsed.payload.created_at.clone(),
        files_count: parsed.payload.files.len(),
        source: source.to_string(),
        installed_at: now_iso(),
    }
}

/// Loads and fully verifies the saved package for a channel. A damaged active
/// package falls back to the last valid previous package. No valid package
/// means the built-in content applies.
pub fn load_installed(dir: &Path, channel: Channel) -> Option<ContentInfo> {
    load_installed_version(dir, channel, crate::version::VERSION)
}

fn load_installed_version(dir: &Path, channel: Channel, app_version: &str) -> Option<ContentInfo> {
    let active = active_path(dir, channel);
    let previous = previous_path(dir, channel);
    let candidates = [(&active, false), (&previous, true)];
    for (path, promote) in candidates {
        let Ok(bytes) = fs::read(path) else {
            continue;
        };
        let Ok(parsed) = parse_package(&bytes, channel.as_str(), app_version) else {
            continue;
        };
        let slot = if promote { "previous" } else { "active" };
        let mut info = read_meta(&meta_path(dir, channel, slot))
            .filter(|m| m.sha256 == parsed.sha256 && m.version == parsed.payload.version)
            .unwrap_or_else(|| info_from_parsed(&parsed, &path_name(path), "saved copy"));
        info.source = "saved copy".to_string();
        apply_content(&parsed.content);
        if promote {
            let _ = write_atomic(&active, &bytes);
            let _ = write_meta(&meta_path(dir, channel, "active"), &info);
        }
        return Some(info);
    }
    clear_active();
    None
}

fn path_name(path: &Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("content.crafthostpack")
        .to_string()
}

/// Removes the installed and previous package and restores built-in content.
pub fn remove_installed(dir: &Path, channel: Channel) -> Result<(), String> {
    let folder = channel_dir(dir, channel);
    if folder.exists() {
        fs::remove_dir_all(&folder)
            .map_err(|error| format!("could not remove {}: {error}", folder.display()))?;
    }
    clear_active();
    Ok(())
}

// --------------------------------------------------------------- download

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ContentProgress {
    /// "checking", "downloading" or "done".
    pub phase: String,
    pub downloaded: u64,
    pub total: u64,
    pub version: String,
}

impl ContentProgress {
    pub fn fraction(&self) -> f32 {
        match self.phase.as_str() {
            "downloading" if self.total > 0 => {
                (self.downloaded as f32 / self.total as f32).clamp(0.0, 1.0)
            }
            "done" => 1.0,
            _ => 0.0,
        }
    }
}

#[derive(Clone, Debug)]
pub enum RefreshOutcome {
    Installed(ContentInfo),
    Unchanged(ContentInfo),
    /// The server has no compatible active package for this channel and app.
    NoPackage,
}

/// Fetches the signed content manifest for the channel, downloads the offered
/// package with progress, verifies everything and installs it atomically. Any
/// failure leaves the installed package untouched.
pub fn refresh(
    dir: &Path,
    manifest_url_text: &str,
    channel: Channel,
    progress: &Arc<Mutex<ContentProgress>>,
) -> Result<RefreshOutcome, String> {
    let set_progress = |phase: &str, downloaded: u64, total: u64, version: &str| {
        if let Ok(mut guard) = progress.lock() {
            guard.phase = phase.to_string();
            guard.downloaded = downloaded;
            guard.total = total;
            guard.version = version.to_string();
        }
    };
    set_progress("checking", 0, 0, "");
    let meta = fetch_meta(manifest_url_text, channel, crate::version::VERSION)?;
    let Some(meta) = meta else {
        set_progress("done", 0, 0, "");
        return Ok(RefreshOutcome::NoPackage);
    };
    let pkg = &meta.package;
    let folder = channel_dir(dir, channel);
    let active = active_path(dir, channel);
    if let Some(existing) = read_meta(&meta_path(dir, channel, "active")) {
        if existing.sha256 == pkg.sha256
            && existing.version == pkg.version
            && fs::read(&active).ok().is_some_and(|bytes| {
                parse_package(&bytes, channel.as_str(), crate::version::VERSION).is_ok()
            })
        {
            set_progress("done", 0, 0, &pkg.version);
            let mut info = existing;
            info.source = "server".to_string();
            return Ok(RefreshOutcome::Unchanged(info));
        }
    }
    fs::create_dir_all(&folder)
        .map_err(|error| format!("could not create {}: {error}", folder.display()))?;
    let staging = folder.join("staging.crafthostpack");
    let _ = fs::remove_file(&staging);
    let url = format!("{}{}", site_origin(manifest_url_text), pkg.url);
    validate_url(&url)?;
    let result = (|| -> Result<(ContentInfo, ParsedPackage), String> {
        let mut response = ureq::get(&url)
            .config()
            .timeout_connect(Some(HTTP_CONNECT_TIMEOUT))
            .timeout_recv_response(Some(HTTP_RECV_TIMEOUT))
            .timeout_global(Some(HTTP_GLOBAL_TIMEOUT))
            .build()
            .header("User-Agent", USER_AGENT)
            .call()
            .map_err(|error| format!("could not download the content package: {error}"))?;
        if let Some(length) = response
            .headers()
            .get("content-length")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<u64>().ok())
        {
            if length != pkg.size {
                return Err(format!(
                    "download size {length} does not match the manifest size {}",
                    pkg.size
                ));
            }
        }
        set_progress("downloading", 0, pkg.size, &pkg.version);
        let mut reader = response.body_mut().as_reader();
        let mut file = fs::File::create(&staging)
            .map_err(|error| format!("could not write {}: {error}", staging.display()))?;
        let mut buffer = vec![0u8; 16 * 1024];
        let mut downloaded: u64 = 0;
        loop {
            let read = reader
                .read(&mut buffer)
                .map_err(|error| format!("content download interrupted: {error}"))?;
            if read == 0 {
                break;
            }
            downloaded += read as u64;
            if downloaded > pkg.size {
                return Err("content download is larger than the manifest says".to_string());
            }
            file.write_all(&buffer[..read])
                .map_err(|error| format!("could not save content package: {error}"))?;
            set_progress("downloading", downloaded, pkg.size, &pkg.version);
        }
        file.sync_all().ok();
        drop(file);
        if downloaded != pkg.size {
            return Err(format!(
                "content download is {downloaded} bytes; the manifest says {}",
                pkg.size
            ));
        }
        let bytes = fs::read(&staging)
            .map_err(|error| format!("could not read downloaded package: {error}"))?;
        let actual = crate::minecraft::sha256_hex(&bytes);
        if actual != pkg.sha256 {
            return Err(format!(
                "package SHA-256 mismatch: expected {}, found {actual}",
                pkg.sha256
            ));
        }
        let parsed = parse_package(&bytes, channel.as_str(), crate::version::VERSION)
            .map_err(|error| format!("package rejected: {error}"))?;
        let payload = &parsed.payload;
        if payload.name != pkg.name
            || payload.version != pkg.version
            || payload.channel != pkg.channel
            || payload.format != pkg.format
            || payload.min_app_version != pkg.min_app_version
            || payload.total_size != pkg.total_size
            || payload.files_sha256 != pkg.files_sha256
            || payload.created_at != pkg.created_at
        {
            return Err("package contents do not match the signed manifest".to_string());
        }
        let info = ContentInfo {
            filename: pkg.filename.clone(),
            source: "server".to_string(),
            ..info_from_parsed(&parsed, &pkg.filename, "server")
        };
        Ok((info, parsed))
    })();
    let (info, parsed) = match result {
        Ok(value) => value,
        Err(error) => {
            let _ = fs::remove_file(&staging);
            set_progress("", 0, 0, "");
            return Err(error);
        }
    };
    // Keep the current active package as previous only when it still verifies.
    let previous = previous_path(dir, channel);
    let _ = fs::remove_file(&previous);
    let _ = fs::remove_file(meta_path(dir, channel, "previous"));
    if let Ok(current) = fs::read(&active) {
        if parse_package(&current, channel.as_str(), crate::version::VERSION).is_ok() {
            if fs::rename(&active, &previous).is_ok() {
                if let Some(old_meta) = read_meta(&meta_path(dir, channel, "active")) {
                    let _ = write_meta(&meta_path(dir, channel, "previous"), &old_meta);
                }
            }
        } else {
            let _ = fs::remove_file(&active);
            let _ = fs::remove_file(meta_path(dir, channel, "active"));
        }
    }
    fs::rename(&staging, &active)
        .map_err(|error| format!("could not install content package: {error}"))?;
    write_meta(&meta_path(dir, channel, "active"), &info)?;
    apply_content(&parsed.content);
    set_progress("done", pkg.size, pkg.size, &pkg.version);
    Ok(RefreshOutcome::Installed(info))
}

/// Human readable byte size for the settings card.
pub fn format_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_payload() -> PackagePayload {
        let file = |path: &str, content: &[u8]| PackageFile {
            path: path.to_string(),
            size: content.len() as u64,
            sha256: crate::minecraft::sha256_hex(content),
        };
        let files = vec![
            file("data/feature_flags.json", b"{\"flags\":[]}"),
            file("data/guides.json", b"{\"page\":{}}"),
            file("data/loaders.json", b"{\"loaders\":[]}"),
            file("data/themes.json", b"{\"themes\":[]}"),
            file("data/translations.json", b"{}"),
        ];
        let total = files.iter().map(|f| f.size).sum();
        let digest = files_digest(&files);
        PackagePayload {
            kind: "crafthost-content-package".to_string(),
            format: 1,
            name: "Test".to_string(),
            version: "2026.12.31.1".to_string(),
            channel: "beta".to_string(),
            min_app_version: "0.5.0".to_string(),
            created_at: "2026-12-31T12:00:00Z".to_string(),
            files,
            total_size: total,
            files_sha256: digest,
        }
    }

    #[test]
    fn manifest_validation_checks_channel_version_format_paths_and_sizes() {
        let payload = sample_payload();
        assert!(validate_manifest_payload(&payload, "beta", "0.5.0").is_ok());
        assert!(validate_manifest_payload(&payload, "stable", "0.5.0").is_err());
        assert!(validate_manifest_payload(&payload, "beta", "0.4.9").is_err());
        let mut wrong_format = payload.clone();
        wrong_format.format = 2;
        assert!(validate_manifest_payload(&wrong_format, "beta", "0.5.0").is_err());
        let mut wrong_total = payload.clone();
        wrong_total.total_size += 1;
        assert!(validate_manifest_payload(&wrong_total, "beta", "0.5.0").is_err());
        let mut wrong_digest = payload.clone();
        wrong_digest.files_sha256 = "0".repeat(64);
        assert!(validate_manifest_payload(&wrong_digest, "beta", "0.5.0").is_err());
        let mut traversal = payload.clone();
        traversal.files[0].path = "data/../secret".to_string();
        assert!(validate_manifest_payload(&traversal, "beta", "0.5.0").is_err());
        let mut unsorted = payload.clone();
        unsorted.files.swap(0, 1);
        assert!(validate_manifest_payload(&unsorted, "beta", "0.5.0").is_err());
        let mut bad_hash = payload.clone();
        bad_hash.files[0].sha256 = "XYZ".to_string();
        assert!(validate_manifest_payload(&bad_hash, "beta", "0.5.0").is_err());
    }

    #[test]
    fn versions_compare_numeric_parts_and_prerelease() {
        assert_eq!(
            compare_versions("0.5.0", "0.5.0"),
            std::cmp::Ordering::Equal
        );
        assert_eq!(compare_versions("0.5.0", "0.5.1"), std::cmp::Ordering::Less);
        assert_eq!(
            compare_versions("2026.12.31.2", "2026.12.31.1"),
            std::cmp::Ordering::Greater
        );
        assert_eq!(
            compare_versions("0.5.1-beta.1", "0.5.1"),
            std::cmp::Ordering::Less
        );
        assert!(valid_version("2026.12.31.1"));
        assert!(valid_version("0.5.0"));
        assert!(!valid_version("0.5"));
        assert!(!valid_version("abc"));
        assert!(!valid_version("0.5.0 "));
    }

    #[test]
    fn size_format_is_compact() {
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(2048), "2.0 KB");
        assert_eq!(format_size(3 * 1024 * 1024), "3.00 MB");
    }

    #[test]
    fn discord_bot_manifest_reads_commands_and_features() {
        let bytes = br#"{
            "schema": 1,
            "name": "Crafthost",
            "description": "Shows server status.",
            "commands": [
                {"name": "status", "description": "Show status."},
                {"name": "start", "description": "Start a server."}
            ],
            "features": {"status_message": true, "webhook_events": false}
        }"#;
        let bot = parse_discord_bot(bytes).unwrap().expect("schema 1");
        assert_eq!(bot.name, "Crafthost");
        assert_eq!(bot.commands.len(), 2);
        assert_eq!(bot.commands[1].name, "start");
        assert!(bot.features.status_message);
        assert!(!bot.features.webhook_events);
    }

    #[test]
    fn discord_bot_manifest_reads_optional_application_id_and_rejects_bad_values() {
        let with_id = br#"{
            "schema": 1,
            "name": "Crafthost",
            "description": "Shows server status.",
            "application_id": "123456789012345678",
            "commands": [{"name": "status", "description": "Show status."}]
        }"#;
        let bot = parse_discord_bot(with_id).unwrap().expect("schema 1");
        assert_eq!(bot.application_id, "123456789012345678");
        let without_id = br#"{
            "schema": 1,
            "name": "Crafthost",
            "description": "Shows server status.",
            "commands": [{"name": "status", "description": "Show status."}]
        }"#;
        assert!(parse_discord_bot(without_id)
            .unwrap()
            .expect("schema 1")
            .application_id
            .is_empty());
        for bad in ["abc", "12345678901234567890123456", "12 34", "-123"] {
            let bytes = format!(
                r#"{{"schema":1,"name":"Bot","description":"","application_id":"{bad}","commands":[{{"name":"status","description":"Status"}}]}}"#
            );
            let error = parse_discord_bot(bytes.as_bytes()).unwrap_err();
            assert!(error.contains("invalid application id"), "{bad}: {error}");
        }
        // A token field is still rejected when an application id is present.
        let token = br#"{"schema":1,"name":"Bot","description":"","application_id":"123","bot_token":"secret","commands":[{"name":"status","description":"Status"}]}"#;
        assert!(parse_discord_bot(token)
            .unwrap_err()
            .contains("must not contain a bot token"));
    }

    #[test]
    fn discord_bot_manifest_rejects_tokens_and_bad_commands_and_ignores_new_schemas() {
        let with_token = br#"{"schema":1,"name":"Bot","description":"","token":"secret","commands":[{"name":"status","description":"Status"}]}"#;
        let error = parse_discord_bot(with_token).unwrap_err();
        assert!(error.contains("must not contain a bot token"));
        let nested_token = br#"{"schema":1,"name":"Bot","description":"","commands":[{"name":"status","description":"Status"}],"features":{"bot_token":"x"}}"#;
        assert!(parse_discord_bot(nested_token).is_err());
        let unknown = br#"{"schema":2,"name":"Future bot"}"#;
        assert!(parse_discord_bot(unknown).unwrap().is_none());
        let bad_name = br#"{"schema":1,"name":"Bot","description":"","commands":[{"name":"Status Now","description":"Status"}]}"#;
        assert!(parse_discord_bot(bad_name).is_err());
        let duplicate = br#"{"schema":1,"name":"Bot","description":"","commands":[{"name":"status","description":"A"},{"name":"status","description":"B"}]}"#;
        assert!(parse_discord_bot(duplicate).is_err());
    }
}
