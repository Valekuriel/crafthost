use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::model;

use crate::version::USER_AGENT as UA;
// A large server JAR or mod may legitimately take a while, but a stalled
// socket must not hold a folder job and Start forever.
const DOWNLOAD_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const DOWNLOAD_TOTAL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60 * 60);

/// Fetches and parses JSON metadata with one shared implementation, so the
/// client provisioner does not carry its own copy of the HTTP boilerplate.
pub(crate) fn fetch_json<T: for<'de> Deserialize<'de>>(url: &str) -> Result<T> {
    let mut response = ureq::get(url)
        .config()
        .timeout_connect(Some(std::time::Duration::from_secs(20)))
        .timeout_recv_response(Some(std::time::Duration::from_secs(30)))
        .timeout_recv_body(Some(std::time::Duration::from_secs(30)))
        .timeout_global(Some(std::time::Duration::from_secs(60)))
        .build()
        .header("User-Agent", UA)
        .call()
        .with_context(|| format!("request failed: {url}"))?;
    response
        .body_mut()
        .read_json()
        .with_context(|| format!("unexpected response format from {url}"))
}

/// Java Edition 26.3 changed the server-side default for `white-list` from
/// false to true. A missing key therefore does not always mean "off".
pub fn whitelist_default(version: &str) -> bool {
    let mut parts = version.split(['.', '-']);
    let major = parts.next().and_then(|part| part.parse::<u32>().ok());
    let minor = parts.next().and_then(|part| part.parse::<u32>().ok());
    matches!((major, minor), (Some(major), Some(minor)) if (major, minor) >= (26, 3))
}

/// Player names from the server's own `whitelist.json`. This is read-only.
/// A missing file means an empty list; a present but unreadable or malformed
/// file returns `None`, so callers keep the names they already know instead of
/// treating a transient parse failure as an empty whitelist. Duplicates that
/// differ only in case are collapsed.
pub fn whitelist_names(dir: &Path) -> Option<Vec<String>> {
    let text = match fs::read_to_string(dir.join("whitelist.json")) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Some(Vec::new()),
        Err(_) => return None,
    };
    parse_whitelist_names(&text)
}

/// Parses whitelist.json text, including text read from a remote node.
pub fn parse_whitelist_names(text: &str) -> Option<Vec<String>> {
    let entries = serde_json::from_str::<Vec<serde_json::Value>>(text).ok()?;
    let mut names: Vec<String> = Vec::new();
    for name in entries
        .iter()
        .filter_map(|entry| entry.get("name").and_then(|name| name.as_str()))
        .map(str::trim)
        .filter(|name| !name.is_empty() && !name.chars().any(char::is_whitespace))
    {
        if !names
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(name))
        {
            names.push(name.to_string());
        }
    }
    Some(names)
}

/// The UUID Java computes for an offline player: UUID v3 of
/// `OfflinePlayer:<name>` in UTF-8, with the RFC 4122 version and variant bits.
pub fn offline_uuid(name: &str) -> String {
    let mut bytes = md5(format!("OfflinePlayer:{name}").as_bytes());
    bytes[6] = (bytes[6] & 0x0f) | 0x30;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let mut hex = String::with_capacity(32);
    for byte in bytes {
        hex.push_str(&format!("{byte:02x}"));
    }
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

fn valid_whitelist_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('@')
        && !name.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn read_whitelist_entries(path: &Path) -> Result<Vec<serde_json::Value>, String> {
    match fs::read_to_string(path) {
        Ok(text) if text.trim().is_empty() => Ok(Vec::new()),
        Ok(text) => serde_json::from_str(&text).map_err(|error| {
            format!("whitelist.json is not valid JSON: {error}. Fix or remove it first.")
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(format!("could not read whitelist.json: {error}")),
    }
}

fn write_whitelist_entries(dir: &Path, entries: &[serde_json::Value]) -> Result<(), String> {
    let path = dir.join("whitelist.json");
    let text = serde_json::to_string_pretty(entries)
        .map_err(|error| format!("could not encode whitelist.json: {error}"))?;
    let tmp = dir.join(format!(".whitelist-{}.tmp", std::process::id()));
    if let Err(error) = fs::write(&tmp, text) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("could not write whitelist.json: {error}"));
    }
    if let Err(error) = fs::rename(&tmp, &path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("could not replace whitelist.json: {error}"));
    }
    Ok(())
}

fn entry_has_name(entry: &serde_json::Value, name: &str) -> bool {
    entry
        .get("name")
        .and_then(|value| value.as_str())
        .is_some_and(|existing| existing.eq_ignore_ascii_case(name))
}

/// Add one name to `whitelist.json` for an offline-mode server. The server's
/// own `whitelist add` asks Mojang for a profile even when online mode is off,
/// so a name with no account fails there. This keeps every other entry and
/// writes only the `name` and offline `uuid` fields the server itself writes.
/// A name that differs only in case is replaced with the exact spelling, so the
/// offline UUID matches and no duplicate case variant remains. Returns `true`
/// when the file changed and `false` when the exact name was already there.
pub fn whitelist_add_offline(dir: &Path, name: &str) -> Result<bool, String> {
    let name = name.trim();
    if !valid_whitelist_name(name) {
        return Err("That name cannot be written to the whitelist.".to_string());
    }
    let path = dir.join("whitelist.json");
    let mut entries = read_whitelist_entries(&path)?;
    let matching: Vec<&serde_json::Value> = entries
        .iter()
        .filter(|entry| entry_has_name(entry, name))
        .collect();
    if matching.len() == 1 && matching[0].get("name").and_then(|value| value.as_str()) == Some(name)
    {
        return Ok(false);
    }
    entries.retain(|entry| !entry_has_name(entry, name));
    entries.push(serde_json::json!({
        "uuid": offline_uuid(name),
        "name": name
    }));
    write_whitelist_entries(dir, &entries)?;
    Ok(true)
}

/// Remove every case-insensitive match from `whitelist.json` for an
/// offline-mode server. Returns `true` when an entry was removed.
pub fn whitelist_remove_offline(dir: &Path, name: &str) -> Result<bool, String> {
    let name = name.trim();
    if !valid_whitelist_name(name) {
        return Err("That name cannot be written to the whitelist.".to_string());
    }
    let path = dir.join("whitelist.json");
    let mut entries = read_whitelist_entries(&path)?;
    let before = entries.len();
    entries.retain(|entry| !entry_has_name(entry, name));
    if entries.len() == before {
        return Ok(false);
    }
    write_whitelist_entries(dir, &entries)?;
    Ok(true)
}

/// Small, dependency-free MD5. It is used only for the offline UUID, whose
/// input is one short name; the app's downloads use SHA-256 elsewhere.
fn md5(input: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];
    let mut data = input.to_vec();
    let bit_len = (input.len() as u64).wrapping_mul(8);
    data.push(0x80);
    while data.len() % 64 != 56 {
        data.push(0);
    }
    data.extend_from_slice(&bit_len.to_le_bytes());
    let (mut a0, mut b0, mut c0, mut d0) =
        (0x67452301u32, 0xefcdab89u32, 0x98badcfeu32, 0x10325476u32);
    for chunk in data.chunks(64) {
        let mut word = [0u32; 16];
        for (index, part) in chunk.chunks(4).enumerate() {
            word[index] = u32::from_le_bytes([part[0], part[1], part[2], part[3]]);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for index in 0..64 {
            let (f, g) = match index {
                0..=15 => ((b & c) | (!b & d), index),
                16..=31 => ((d & b) | (!d & c), (5 * index + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * index + 5) % 16),
                _ => (c ^ (b | !d), (7 * index) % 16),
            };
            let f = f
                .wrapping_add(a)
                .wrapping_add(K[index])
                .wrapping_add(word[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f.rotate_left(S[index]));
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }
    let mut out = [0u8; 16];
    out[..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..].copy_from_slice(&d0.to_le_bytes());
    out
}

/// Finds the running APK path from the process memory map, which lists the
/// mapped `base.apk` of this app.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn apk_path_from_maps(text: &str) -> Option<PathBuf> {
    text.lines().find_map(|line| {
        let path = line.split_whitespace().last()?;
        (path.starts_with('/') && path.ends_with(".apk")).then(|| PathBuf::from(path))
    })
}

/// Extracts `libc++_shared.so` for one ABI from the APK into an app data folder.
/// The Android OpenJDK runtime needs that library but its archive does not
/// ship it. Keeping it outside the runtime tree leaves the verified Java
/// runtime checksum intact.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn extract_cxx_shared(apk: &Path, abi: &str, dest: &Path) -> Result<PathBuf, String> {
    let target = dest.join("libc++_shared.so");
    if fs::metadata(&target)
        .map(|meta| meta.len() > 0)
        .unwrap_or(false)
    {
        return Ok(target);
    }
    fs::create_dir_all(dest).map_err(|error| format!("{}: {error}", dest.display()))?;
    let file = fs::File::open(apk).map_err(|error| format!("{}: {error}", apk.display()))?;
    let mut zip =
        zip::ZipArchive::new(file).map_err(|error| format!("{}: {error}", apk.display()))?;
    let name = format!("lib/{abi}/libc++_shared.so");
    let mut entry = zip
        .by_name(&name)
        .map_err(|error| format!("APK {apk:?} has no {name}: {error}"))?;
    let temp = dest.join("libc++_shared.so.tmp");
    let result = (|| -> std::io::Result<()> {
        let mut out = fs::File::create(&temp)?;
        std::io::copy(&mut entry, &mut out)?;
        Ok(())
    })();
    if let Err(error) = result {
        let _ = fs::remove_file(&temp);
        return Err(format!("{}: {error}", temp.display()));
    }
    fs::rename(&temp, &target).map_err(|error| {
        let _ = fs::remove_file(&temp);
        format!("{}: {error}", target.display())
    })?;
    Ok(target)
}

/// The app folder that carries `libc++_shared.so` for the managed Java runtime.
#[cfg(target_os = "android")]
fn ensure_android_cxx_shared() -> Option<PathBuf> {
    let dest = model::data_dir().join("native-libs");
    let outcome = (|| -> Result<PathBuf, String> {
        let maps = fs::read_to_string("/proc/self/maps")
            .map_err(|error| format!("/proc/self/maps: {error}"))?;
        let apk = apk_path_from_maps(&maps)
            .ok_or_else(|| "the app APK path was not found in /proc/self/maps".to_string())?;
        let arch = crate::platform::java::android_jre_arch()
            .ok_or_else(|| "this CPU architecture has no bundled libc++_shared.so".to_string())?;
        let abi = if arch == "arm64" { "arm64-v8a" } else { arch };
        extract_cxx_shared(&apk, abi, &dest)
    })();
    match outcome {
        Ok(_) => Some(dest),
        Err(error) => {
            crate::applog::info(&format!(
                "Could not extract libc++_shared.so for the Java runtime: {error}"
            ));
            None
        }
    }
}

/// Builds `LD_LIBRARY_PATH` for a Java process on Android: the managed runtime
/// `lib` folder first, then the app native library folder with
/// `libc++_shared.so`, then any inherited value. Empty parts are left out.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn android_library_path(
    runtime_lib: Option<&Path>,
    native_dir: Option<&Path>,
    existing: Option<std::ffi::OsString>,
) -> String {
    let mut parts = Vec::new();
    if let Some(dir) = runtime_lib {
        parts.push(dir.to_string_lossy().into_owned());
    }
    if let Some(dir) = native_dir {
        let text = dir.to_string_lossy().into_owned();
        if !parts.contains(&text) {
            parts.push(text);
        }
    }
    if let Some(existing) = existing {
        let text = existing.to_string_lossy().into_owned();
        if !text.is_empty() && !parts.contains(&text) {
            parts.push(text);
        }
    }
    parts.join(":")
}

pub fn command(exe: &str) -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut cmd = Command::new(exe);
        cmd.creation_flags(CREATE_NO_WINDOW);
        cmd
    }
    #[cfg(target_os = "android")]
    {
        let mut cmd = Command::new(exe);
        // Android's Java launcher finds libjli.so and libjvm.so next to its
        // own bin/java, so point the dynamic linker at the runtime lib folder.
        // The Android OpenJDK build links its binaries against the NDK's
        // libc++_shared.so and does not ship that library, so also add the app
        // native library folder that carries it in the APK. Without it the
        // linker stops with: CANNOT LINK EXECUTABLE "java": library
        // "libc++_shared.so" not found.
        let lib = Path::new(exe)
            .parent()
            .and_then(Path::parent)
            .map(|root| root.join("lib"))
            .filter(|lib| lib.is_dir());
        let native = ensure_android_cxx_shared().filter(|dir| dir.is_dir());
        if lib.is_some() || native.is_some() {
            let value = android_library_path(
                lib.as_deref(),
                native.as_deref(),
                std::env::var_os("LD_LIBRARY_PATH"),
            );
            cmd.env("LD_LIBRARY_PATH", value);
        }
        cmd
    }
    #[cfg(all(not(windows), not(target_os = "android")))]
    {
        Command::new(exe)
    }
}

// ---------------------------------------------------------------- properties

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum PropLine {
    Comment(String),
    Entry(String, String),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Properties {
    pub lines: Vec<PropLine>,
}

impl Properties {
    pub fn load(dir: &Path) -> Self {
        let properties = dir.join("server.properties");
        let text = fs::read_to_string(&properties).unwrap_or_default();
        let mut parsed = Self::from_text(&text);
        if !properties.exists() {
            // Proxies do not have server.properties. Read their bind address so
            // the app's port reservation and duplicate-port checks still work.
            if let Some(port) = proxy_port(dir) {
                parsed
                    .lines
                    .push(PropLine::Entry("server-port".to_string(), port.to_string()));
            }
        }
        parsed
    }

    /// Parses server.properties text read from a file or a remote node.
    pub fn from_text(text: &str) -> Self {
        let mut lines = Vec::new();
        for raw in text.lines() {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('!') {
                lines.push(PropLine::Comment(raw.to_string()));
            } else if let Some((key, value)) = trimmed.split_once('=') {
                lines.push(PropLine::Entry(
                    key.trim().to_string(),
                    value.trim().to_string(),
                ));
            } else {
                lines.push(PropLine::Comment(raw.to_string()));
            }
        }
        Self { lines }
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.lines.iter().find_map(|line| match line {
            PropLine::Entry(k, v) if k == key => Some(v.as_str()),
            _ => None,
        })
    }

    pub fn get_or(&self, key: &str, fallback: &str) -> String {
        self.get(key).unwrap_or(fallback).to_string()
    }

    pub fn get_bool(&self, key: &str, fallback: bool) -> bool {
        match self.get(key) {
            Some(v) => v.eq_ignore_ascii_case("true"),
            None => fallback,
        }
    }

    pub fn get_u32(&self, key: &str, fallback: u32) -> u32 {
        self.get(key)
            .and_then(|v| v.parse().ok())
            .unwrap_or(fallback)
    }

    pub fn set(&mut self, key: &str, value: impl Into<String>) {
        let value = value.into();
        for line in self.lines.iter_mut() {
            if let PropLine::Entry(k, v) = line {
                if k == key {
                    *v = value;
                    return;
                }
            }
        }
        self.lines.push(PropLine::Entry(key.to_string(), value));
    }

    pub fn set_bool(&mut self, key: &str, value: bool) {
        self.set(key, if value { "true" } else { "false" });
    }

    pub fn port(&self) -> u16 {
        self.get_u32("server-port", 25565) as u16
    }

    pub fn level_name(&self) -> String {
        self.get_or("level-name", "world")
    }

    pub fn save(&self, dir: &Path) -> Result<()> {
        fs::create_dir_all(dir)?;
        let mut text = String::new();
        for line in &self.lines {
            match line {
                PropLine::Comment(c) => text.push_str(c),
                PropLine::Entry(k, v) => {
                    text.push_str(k);
                    text.push('=');
                    text.push_str(v);
                }
            }
            text.push('\n');
        }
        let path = dir.join("server.properties");
        let tmp = dir.join("server.properties.tmp");
        fs::write(&tmp, text)?;
        fs::rename(&tmp, &path)?;
        Ok(())
    }
}

fn proxy_port(dir: &Path) -> Option<u16> {
    if let Ok(velocity) = fs::read_to_string(dir.join("velocity.toml")) {
        if let Some(bind) = velocity
            .lines()
            .find_map(|line| line.trim().strip_prefix("bind ="))
        {
            if let Some(port) = bind.rsplit(':').next() {
                if let Ok(port) = port.trim_matches(['"', '\'', ' ']).parse() {
                    return Some(port);
                }
            }
        }
    }
    if let Ok(bungee) = fs::read_to_string(dir.join("config.yml")) {
        return bungee.lines().find_map(|line| {
            let host = line.trim().trim_start_matches("- ").strip_prefix("host:")?;
            let port = host.rsplit(':').next()?;
            port.trim_matches(['"', '\'', ' ']).parse().ok()
        });
    }
    None
}

// ----------------------------------------------------------------------- eula

pub fn eula_accepted(dir: &Path) -> bool {
    fs::read_to_string(dir.join("eula.txt"))
        .map(|text| {
            text.lines().any(|line| {
                let line = line.trim();
                line.starts_with("eula=") && line.ends_with("true")
            })
        })
        .unwrap_or(false)
}

pub fn accept_eula(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir)?;
    let path = dir.join("eula.txt");
    let text = fs::read_to_string(&path).unwrap_or_default();
    let mut found = false;
    let mut out = String::new();
    for line in text.lines() {
        if line.trim_start().starts_with("eula=") {
            out.push_str("eula=true\n");
            found = true;
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    if !found {
        if out.is_empty() {
            out.push_str(
                "# eula.txt - by setting eula=true you agree to https://aka.ms/MinecraftEULA\n",
            );
        }
        out.push_str("eula=true\n");
    }
    fs::write(&path, out)?;
    Ok(())
}

// ----------------------------------------------------------------------- java

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JavaInstall {
    pub path: String,
    pub version: Option<String>,
}

impl JavaInstall {
    pub fn label(&self) -> String {
        match &self.version {
            Some(v) => format!("Java {v}"),
            None => "Java (unknown version)".to_string(),
        }
    }

    pub fn major(&self) -> Option<u32> {
        self.version
            .as_ref()?
            .split('.')
            .next()
            .and_then(|v| v.parse().ok())
    }
}

/// The option that hides the JDK native-access warning on Java 21 and newer.
pub const NATIVE_ACCESS_FLAG: &str = "--enable-native-access=ALL-UNNAMED";

/// Java 8 and 17 reject `--enable-native-access`, so a launch adds it only
/// for a selected runtime whose detected major is 21 or newer.
pub fn supports_native_access(java_major: Option<u32>) -> bool {
    java_major.is_some_and(|major| major >= 21)
}

fn exe_name() -> &'static str {
    crate::platform::java::executable_name()
}

/// Java class-file major version to Java release (65 -> 21, 69 -> 25).
fn class_file_java_major(header: &[u8]) -> Option<u32> {
    if header.get(0..4) != Some(b"\xCA\xFE\xBA\xBE") {
        return None;
    }
    let major = u16::from_be_bytes([*header.get(6)?, *header.get(7)?]);
    (major >= 45).then(|| u32::from(major) - 44)
}

/// The Java release a server jar needs, read from its bundler/server main class
/// instead of guessing from the Minecraft version. Repackaged jars without those
/// entry points use their highest base class version (multi-release overrides are
/// ignored). Returns None for an older jar or a file that is not a zip.
pub fn required_java_major(jar: &Path) -> Option<u32> {
    let file = fs::File::open(jar).ok()?;
    let mut archive = zip::ZipArchive::new(file).ok()?;
    for name in [
        "net/minecraft/bundler/Main.class",
        "net/minecraft/server/Main.class",
    ] {
        let Ok(mut entry) = archive.by_name(name) else {
            continue;
        };
        let mut header = [0u8; 8];
        if entry.read_exact(&mut header).is_ok() {
            if let Some(major) = class_file_java_major(&header) {
                return Some(major);
            }
        }
    }

    // Paper and its forks ship the exact Java release in version.json; their
    // paperclip bootstrap classes are deliberately older than the server.
    #[derive(Deserialize)]
    struct ServerVersion {
        java_version: Option<u32>,
    }
    if let Ok(mut entry) = archive.by_name("version.json") {
        let mut text = String::new();
        if entry.read_to_string(&mut text).is_ok() {
            if let Ok(version) = serde_json::from_str::<ServerVersion>(&text) {
                if let Some(java) = version.java_version {
                    return Some(java);
                }
            }
        }
    }

    // Repackaged jars without that metadata do not use the vanilla entry
    // points. Their highest base class version is the best available signal.
    let mut highest = None;
    for index in 0..archive.len() {
        let Ok(mut entry) = archive.by_index(index) else {
            continue;
        };
        if !entry.name().ends_with(".class") || entry.name().starts_with("META-INF/versions/") {
            continue;
        }
        let mut header = [0u8; 8];
        if entry.read_exact(&mut header).is_ok() {
            if let Some(major) = class_file_java_major(&header) {
                highest = Some(highest.map_or(major, |current: u32| current.max(major)));
            }
        }
    }
    highest
}

pub fn java_version(exe: &str) -> Option<String> {
    let output = command(exe)
        .arg("-version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stderr);
    let line = text.lines().next().unwrap_or("");
    let start = line.find('"')? + 1;
    let rest = &line[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

/// Scan only runtimes Crafthost itself downloaded into its shared cache.
///
/// This intentionally does **not** inspect `JAVA_HOME`, `PATH`, Program Files
/// or any other system location. Server launches use a runtime copied into the
/// server folder (see `java_runtime`); this cache is only a download source and
/// the place where Settings/New Server discovers an already downloaded major.
pub fn detect_java() -> Vec<JavaInstall> {
    let mut installs = Vec::new();
    let Ok(read) = fs::read_dir(model::java_cache_dir()) else {
        return installs;
    };
    for entry in read.flatten() {
        let root = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            // Hidden staging folders are never registered.
            continue;
        }
        let Some(java) = find_java_exe(&root) else {
            continue;
        };
        let version = java_version(&java.to_string_lossy());
        installs.push(JavaInstall {
            path: java.to_string_lossy().into_owned(),
            version,
        });
    }
    installs
}

/// Removes hidden staging folders left by a process that died mid-install.
/// Detection already ignores them; doing this at startup also reclaims the
/// disk instead of leaving a half-downloaded archive forever.
pub fn cleanup_stale_java_staging() {
    let Ok(read) = fs::read_dir(model::java_cache_dir()) else {
        return;
    };
    for entry in read.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with(".incoming-temurin-") {
            let _ = fs::remove_dir_all(entry.path());
        } else if let Some(rest) = name.strip_prefix(".temurin-") {
            if let Some((major, _)) = rest.split_once("-old-") {
                let final_root = model::java_cache_dir().join(format!("temurin-{major}"));
                if !final_root.exists() {
                    // A crash between moving the old runtime aside and moving
                    // the new one in: restore the only usable runtime.
                    let _ = fs::rename(entry.path(), final_root);
                    continue;
                }
            }
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// True when a Minecraft server could bind this TCP port.
///
/// Windows provides its listener table, so the app inspects that table without
/// opening a listening socket. The loopback bind is the fallback and also
/// catches sockets the table could not report; it never binds a LAN interface
/// or the wildcard address as a side effect of opening New Server.
pub fn port_is_available(port: u16) -> bool {
    if port == 0 {
        return false;
    }
    #[cfg(windows)]
    if let Some(listeners) = windows_tcp_listeners() {
        if listeners.iter().any(|listener| listener.port == port) {
            return false;
        }
    }
    std::net::TcpListener::bind(("127.0.0.1", port)).is_ok()
}

/// One IPv4 listening endpoint from the Windows TCP table. The app only needs
/// the port and owning PID, never the addresses or connection state.
#[cfg(windows)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WindowsTcpListener {
    port: u16,
    pid: u32,
}

/// Reads the IPv4 listener table with `GetExtendedTcpTable`. This is a plain
/// in-process API call: no helper executable, no subprocess and no socket.
/// `None` means the query failed and the caller should use the loopback bind.
#[cfg(windows)]
fn windows_tcp_listeners() -> Option<Vec<WindowsTcpListener>> {
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCPROW_OWNER_PID, MIB_TCPTABLE_OWNER_PID,
        TCP_TABLE_OWNER_PID_LISTENER,
    };
    use windows_sys::Win32::Networking::WinSock::AF_INET;

    const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
    let mut size = 0u32;
    let first = unsafe {
        GetExtendedTcpTable(
            std::ptr::null_mut(),
            &mut size,
            0,
            AF_INET as u32,
            TCP_TABLE_OWNER_PID_LISTENER,
            0,
        )
    };
    if first == 0 {
        return Some(Vec::new());
    }
    if first != ERROR_INSUFFICIENT_BUFFER || size == 0 {
        return None;
    }

    // The table starts with a u32 count, so a u32 buffer is correctly aligned
    // for the row array and any padding Windows includes.
    let mut buffer = vec![0u32; (size as usize).div_ceil(std::mem::size_of::<u32>())];
    loop {
        let mut length = (buffer.len() * std::mem::size_of::<u32>()) as u32;
        let result = unsafe {
            GetExtendedTcpTable(
                buffer.as_mut_ptr().cast(),
                &mut length,
                0,
                AF_INET as u32,
                TCP_TABLE_OWNER_PID_LISTENER,
                0,
            )
        };
        if result == ERROR_INSUFFICIENT_BUFFER {
            buffer.resize((length as usize).div_ceil(std::mem::size_of::<u32>()), 0);
            continue;
        }
        if result != 0 {
            return None;
        }
        break;
    }

    let table = buffer.as_ptr().cast::<MIB_TCPTABLE_OWNER_PID>();
    let count = unsafe { (*table).dwNumEntries as usize };
    let rows = unsafe { std::ptr::addr_of!((*table).table) }.cast::<MIB_TCPROW_OWNER_PID>();
    let mut listeners = Vec::with_capacity(count);
    for index in 0..count {
        let row = unsafe { &*rows.add(index) };
        // dwLocalPort is stored in network byte order in the low 16 bits.
        let port = u16::from_be((row.dwLocalPort & 0xffff) as u16);
        listeners.push(WindowsTcpListener {
            port,
            pid: row.dwOwningPid,
        });
    }
    Some(listeners)
}

/// The executable name behind a PID, read through the process API. This keeps
/// the busy-port hint useful without running `tasklist`.
#[cfg(windows)]
fn windows_process_name(pid: u32) -> Option<String> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return None;
    }
    let mut buffer = vec![0u16; 32_768];
    let mut length = buffer.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(handle, 0, buffer.as_mut_ptr(), &mut length) };
    unsafe { CloseHandle(handle) };
    if ok == 0 || length == 0 {
        return None;
    }
    let path = String::from_utf16_lossy(&buffer[..length as usize]);
    std::path::Path::new(&path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
}

/// Picks the first free port at or after `preferred`, skipping ports already
/// claimed by another configured server. The search is deliberately bounded so
/// a machine with an unusual port policy reports a clear error instead of
/// hanging the dialog.
pub fn choose_free_port(preferred: u16, excluded: &[u16]) -> Option<u16> {
    choose_free_port_with(preferred, excluded, port_is_available)
}

/// The selection rule of [`choose_free_port`] with the port check supplied by
/// the caller, for tests and other pure callers.
pub fn choose_free_port_with(
    preferred: u16,
    excluded: &[u16],
    is_free: impl Fn(u16) -> bool,
) -> Option<u16> {
    let start = preferred.max(1024);
    (start..=u16::MAX)
        .take(1000)
        .find(|port| !excluded.contains(port) && is_free(*port))
}

/// Best-effort owner lookup for a busy port. On Windows the listener table
/// supplies the PID and the process image name; elsewhere it returns None
/// rather than guessing. No command or helper executable is started.
pub fn port_owner(port: u16) -> Option<String> {
    #[cfg(windows)]
    {
        let listener = windows_tcp_listeners()?
            .into_iter()
            .find(|listener| listener.port == port)?;
        Some(match windows_process_name(listener.pid) {
            Some(name) => format!("{name} (PID {})", listener.pid),
            None => format!("process (PID {})", listener.pid),
        })
    }
    #[cfg(not(windows))]
    {
        let _ = port;
        None
    }
}

// ---------------------------------------------------------------- downloads

pub(crate) fn download_to(
    url: &str,
    dest: &Path,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<()> {
    download_to_limited(url, dest, None, progress)
}

/// Downloads a file while refusing to grow it past `max_bytes`. The catalog
/// uses this so an advertised-size lie cannot fill the disk before the install
/// plan is checked.
pub(crate) fn download_to_limited(
    url: &str,
    dest: &Path,
    max_bytes: Option<u64>,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<()> {
    download_to_limited_with_timeout(
        url,
        dest,
        max_bytes,
        DOWNLOAD_READ_TIMEOUT,
        DOWNLOAD_TOTAL_TIMEOUT,
        None,
        progress,
    )
}

/// The loader download path can be cancelled between chunks. The read itself
/// is still bounded by `read_timeout`; this stops an active, flowing download
/// promptly instead of waiting for the whole artifact.
pub(crate) fn download_to_limited_cancellable(
    url: &str,
    dest: &Path,
    max_bytes: Option<u64>,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<()> {
    download_to_limited_with_timeout(
        url,
        dest,
        max_bytes,
        DOWNLOAD_READ_TIMEOUT,
        DOWNLOAD_TOTAL_TIMEOUT,
        Some(cancel),
        progress,
    )
}

fn download_to_limited_with_timeout(
    url: &str,
    dest: &Path,
    max_bytes: Option<u64>,
    read_timeout: std::time::Duration,
    total_timeout: std::time::Duration,
    cancel: Option<&AtomicBool>,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<()> {
    let mut response = ureq::get(url)
        .config()
        .timeout_per_read(Some(read_timeout))
        .timeout_recv_response(Some(read_timeout))
        .timeout_connect(Some(read_timeout))
        .timeout_global(Some(total_timeout))
        .build()
        .header("User-Agent", UA)
        .call()
        .with_context(|| format!("request failed: {url}"))?;

    let total: Option<u64> = response
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok());
    if let (Some(limit), Some(total)) = (max_bytes, total) {
        if total > limit {
            return Err(anyhow!(
                "download is {}; the limit is {} MiB",
                human_bytes(total),
                limit / (1024 * 1024)
            ));
        }
    }

    let mut reader = response.body_mut().as_reader();
    let mut file =
        fs::File::create(dest).with_context(|| format!("could not write {}", dest.display()))?;
    let mut buf = vec![0u8; 64 * 1024];
    let mut received: u64 = 0;
    let mut last = Instant::now();
    loop {
        if cancel
            .map(|cancel| cancel.load(Ordering::SeqCst))
            .unwrap_or(false)
        {
            return Err(anyhow!("download cancelled"));
        }
        let read = reader.read(&mut buf).context("download interrupted")?;
        if read == 0 {
            break;
        }
        file.write_all(&buf[..read])?;
        received += read as u64;
        if let Some(limit) = max_bytes {
            if received > limit {
                return Err(anyhow!(
                    "download exceeded the {} MiB install limit",
                    limit / (1024 * 1024)
                ));
            }
        }
        if last.elapsed().as_millis() > 120 {
            let fraction = total
                .map(|t| (received as f32 / t.max(1) as f32).min(0.99))
                .unwrap_or(0.0);
            progress(
                fraction,
                &format!(
                    "{} / {}",
                    human_bytes(received),
                    human_bytes(total.unwrap_or(0))
                ),
            );
            last = Instant::now();
        }
    }
    file.flush()?;
    progress(0.99, &human_bytes(received));
    Ok(())
}

pub fn human_bytes(bytes: u64) -> String {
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

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct VersionEntry {
    pub id: String,
    pub kind: String,
    pub url: String,
}

#[derive(Deserialize)]
struct Manifest {
    versions: Vec<ManifestVersion>,
}

#[derive(Deserialize)]
struct ManifestVersion {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    url: String,
}

pub fn fetch_versions() -> Result<Vec<VersionEntry>> {
    // A first run has no cached catalog, so this is the first network step in
    // the New Server dialog. Without a bound, a dropped connection left Create
    // disabled behind a spinner forever with no error or Retry.
    let mut response = ureq::get("https://piston-meta.mojang.com/mc/game/version_manifest_v2.json")
        .config()
        .timeout_connect(Some(std::time::Duration::from_secs(15)))
        .timeout_recv_response(Some(std::time::Duration::from_secs(30)))
        .timeout_recv_body(Some(std::time::Duration::from_secs(30)))
        .timeout_global(Some(std::time::Duration::from_secs(45)))
        .build()
        .header("User-Agent", UA)
        .call()
        .context("could not reach the Minecraft version list")?;
    let manifest: Manifest = response
        .body_mut()
        .read_json()
        .context("unexpected version list format")?;
    Ok(manifest
        .versions
        .into_iter()
        // Mojang's manifest includes alpha, beta and the first six releases,
        // but those predate server JAR downloads. Offering them would make a
        // one-click Create fail after the folder was prepared.
        .filter(|v| v.kind == "snapshot" || (v.kind == "release" && release_has_server(&v.id)))
        .map(|v| VersionEntry {
            id: v.id,
            kind: v.kind,
            url: v.url,
        })
        .collect())
}

fn release_has_server(id: &str) -> bool {
    let parts: Vec<u64> = id.split('.').filter_map(|part| part.parse().ok()).collect();
    !parts.is_empty() && parts.as_slice() >= &[1, 2, 5][..]
}

#[derive(Deserialize)]
struct VersionDetail {
    downloads: Downloads,
}

#[derive(Deserialize)]
struct Downloads {
    server: Option<ServerDownload>,
}

#[derive(Deserialize)]
struct ServerDownload {
    url: String,
}

/// A server jar is a zip archive; a saved error page must never become server.jar.
fn is_zip_archive(path: &Path) -> bool {
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic).is_ok() && magic == *b"PK"
}

/// Downloads the official server jar for `entry` into `target`.
pub fn download_server_to(
    entry: &VersionEntry,
    target: &Path,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<()> {
    download_server_to_cancellable(entry, target, None, progress)
}

pub fn download_server_to_cancellable(
    entry: &VersionEntry,
    target: &Path,
    cancel: Option<&AtomicBool>,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<()> {
    if cancel
        .map(|cancel| cancel.load(Ordering::SeqCst))
        .unwrap_or(false)
    {
        return Err(anyhow!("download cancelled"));
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    progress(0.02, "Reading version metadata");
    let mut response = ureq::get(&entry.url)
        .config()
        .timeout_global(Some(std::time::Duration::from_secs(15)))
        .timeout_connect(Some(std::time::Duration::from_secs(15)))
        .timeout_recv_response(Some(std::time::Duration::from_secs(15)))
        .build()
        .header("User-Agent", UA)
        .call()
        .context("could not read version metadata")?;
    let detail: VersionDetail = response
        .body_mut()
        .read_json()
        .context("unexpected version metadata")?;
    if cancel
        .map(|cancel| cancel.load(Ordering::SeqCst))
        .unwrap_or(false)
    {
        return Err(anyhow!("download cancelled"));
    }
    let server = detail
        .downloads
        .server
        .ok_or_else(|| anyhow!("{} has no server download", entry.id))?;

    let tmp = target.with_file_name(format!(
        "{}.download",
        target
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| "server.jar".to_string())
    ));
    let _ = fs::remove_file(&tmp);
    let downloaded = match cancel {
        Some(cancel) => {
            download_to_limited_cancellable(&server.url, &tmp, None, cancel, &mut |frac, note| {
                progress(0.04 + frac * 0.94, note)
            })
        }
        None => download_to(&server.url, &tmp, &mut |frac, note| {
            progress(0.04 + frac * 0.94, note)
        }),
    };
    if let Err(error) = downloaded {
        let _ = fs::remove_file(&tmp);
        return Err(error);
    }
    validate_downloaded_jar(&tmp)?;
    let _ = fs::remove_file(target);
    fs::rename(&tmp, target)?;
    progress(1.0, "Server jar ready");
    Ok(())
}

/// Downloads the official server jar into `dir/server.jar`.
pub fn download_server(
    dir: &Path,
    entry: &VersionEntry,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<PathBuf> {
    let target = dir.join("server.jar");
    download_server_to(entry, &target, progress)?;
    Ok(target)
}

pub(crate) fn validate_server_jar(path: &Path) -> Result<()> {
    validate_downloaded_jar(path)
}

/// Quilt's official installer writes a tiny (under 1 KiB) generated launcher
/// that only contains a manifest with `Main-Class` and `Class-Path`. It is a
/// valid JAR, so it must not be rejected by the server-jar download size floor.
pub(crate) fn validate_generated_launcher(path: &Path) -> Result<()> {
    let Ok(file) = fs::File::open(path) else {
        return Err(anyhow!("the generated loader launcher is missing"));
    };
    let Ok(mut archive) = zip::ZipArchive::new(file) else {
        return Err(anyhow!(
            "the generated loader launcher is not a valid JAR archive"
        ));
    };
    if archive.is_empty() {
        return Err(anyhow!("the generated loader launcher is empty"));
    }
    let mut manifest = String::new();
    let Ok(mut entry) = archive.by_name("META-INF/MANIFEST.MF") else {
        return Err(anyhow!("the generated loader launcher has no manifest"));
    };
    entry
        .read_to_string(&mut manifest)
        .context("could not read the generated loader manifest")?;
    if !manifest.lines().any(|line| line.starts_with("Main-Class:")) {
        return Err(anyhow!("the generated loader launcher has no main class"));
    }
    Ok(())
}

fn validate_downloaded_jar(path: &Path) -> Result<()> {
    if path.metadata().map(|m| m.len()).unwrap_or(0) < 1024 {
        let _ = fs::remove_file(path);
        return Err(anyhow!("the downloaded server jar looks incomplete"));
    }
    if !is_zip_archive(path) {
        let _ = fs::remove_file(path);
        return Err(anyhow!(
            "the downloaded file is not a server jar (not a zip archive)"
        ));
    }
    // The four-byte magic is not enough: a truncated download can still start
    // with PK. Reading the central directory catches that before it replaces a
    // working server jar.
    let valid = fs::File::open(path)
        .ok()
        .and_then(|file| zip::ZipArchive::new(file).ok())
        .map(|archive| !archive.is_empty())
        .unwrap_or(false);
    if !valid {
        let _ = fs::remove_file(path);
        return Err(anyhow!(
            "the downloaded server jar is corrupt or incomplete"
        ));
    }
    Ok(())
}

pub const SOFTWARE_VANILLA: &str = "Vanilla";
pub const SOFTWARE_PAPER: &str = "Paper";
pub const SOFTWARE_SPIGOT: &str = "Spigot";
pub const SOFTWARE_BUKKIT: &str = "Bukkit";
pub const SOFTWARE_PURPUR: &str = "Purpur";
pub const SOFTWARE_PUFFERFISH: &str = "Pufferfish";
pub const SOFTWARE_LEAF: &str = "Leaf";
pub const SOFTWARE_FOLIA: &str = "Folia";
pub const SOFTWARE_FORGE: &str = "Forge";
pub const SOFTWARE_FABRIC: &str = "Fabric";
pub const SOFTWARE_QUILT: &str = "Quilt";
pub const SOFTWARE_NEOFORGE: &str = "NeoForge";
pub const SOFTWARE_VELOCITY: &str = "Velocity";
pub const SOFTWARE_BUNGEECORD: &str = "BungeeCord";
pub const SOFTWARE_SPONGEVANILLA: &str = "SpongeVanilla";
pub const SOFTWARE_PUMPKIN: &str = "Pumpkin";
pub const SOFTWARE_UNKNOWN: &str = "Unknown";

/// Best-effort software name for a jar, used when importing a folder and for
/// choosing migration defaults. Loader jars are labelled so migration can warn
/// instead of silently replacing them with Vanilla; anything else is Unknown.
pub fn detect_server_software(jar: &Path) -> Option<&'static str> {
    let file_name = jar
        .file_name()
        .map(|name| name.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    for (needle, label) in [
        // NeoForge must be tested before Forge: "neoforge" contains "forge".
        ("neoforge", SOFTWARE_NEOFORGE),
        ("spongevanilla", SOFTWARE_SPONGEVANILLA),
        ("pumpkin", SOFTWARE_PUMPKIN),
        ("fabric", SOFTWARE_FABRIC),
        ("quilt", SOFTWARE_QUILT),
        ("forge", SOFTWARE_FORGE),
    ] {
        if file_name.contains(needle) {
            return Some(label);
        }
    }

    let file = fs::File::open(jar).ok()?;
    let mut archive = zip::ZipArchive::new(file).ok()?;
    if let Ok(mut manifest) = archive.by_name("META-INF/MANIFEST.MF") {
        let mut text = String::new();
        if manifest.read_to_string(&mut text).is_ok() {
            let text = text.to_ascii_lowercase();
            if text.contains("fabricmc") {
                return Some(SOFTWARE_FABRIC);
            }
            if text.contains("quiltmc") {
                return Some(SOFTWARE_QUILT);
            }
            if text.contains("neoforged") {
                return Some(SOFTWARE_NEOFORGE);
            }
            if text.contains("minecraftforge") {
                return Some(SOFTWARE_FORGE);
            }
        }
    }
    let names: Vec<String> = archive.file_names().map(str::to_string).collect();
    if names.iter().any(|name| name.starts_with("net/neoforged/")) {
        return Some(SOFTWARE_NEOFORGE);
    }
    if names
        .iter()
        .any(|name| name.starts_with("io/papermc/paperclip/"))
        || (names.iter().any(|name| name == "version.json")
            && names.iter().any(|name| name.contains("paperclip")))
    {
        return Some(SOFTWARE_PAPER);
    }
    if names.iter().any(|name| {
        name == "net/minecraft/bundler/Main.class" || name == "net/minecraft/server/Main.class"
    }) {
        return Some(SOFTWARE_VANILLA);
    }
    None
}

#[derive(Deserialize)]
struct PaperBuild {
    channel: Option<String>,
    downloads: std::collections::HashMap<String, PaperFile>,
}

#[derive(Deserialize)]
struct PaperFile {
    url: String,
    name: String,
}

/// Downloads a Paper server jar for a Minecraft release. Paperclip downloads
/// the actual server on first start, so this is only the bootstrap jar.
pub fn download_paper_server(
    target: &Path,
    version: &str,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<()> {
    download_paper_server_cancellable(target, version, None, progress)
}

pub fn download_paper_server_cancellable(
    target: &Path,
    version: &str,
    cancel: Option<&AtomicBool>,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<()> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    progress(0.02, "Reading Paper builds");
    let url = format!("https://fill.papermc.io/v3/projects/paper/versions/{version}/builds");
    let mut response = ureq::get(&url)
        .config()
        .timeout_global(Some(std::time::Duration::from_secs(15)))
        .timeout_connect(Some(std::time::Duration::from_secs(15)))
        .timeout_recv_response(Some(std::time::Duration::from_secs(15)))
        .build()
        .header("User-Agent", UA)
        .call()
        .with_context(|| format!("Paper has no build for Minecraft {version}"))?;
    let builds: Vec<PaperBuild> = response
        .body_mut()
        .read_json()
        .context("unexpected Paper build format")?;
    let build = builds
        .iter()
        .find(|build| {
            build.channel.as_deref() == Some("STABLE")
                && build.downloads.contains_key("server:default")
        })
        .or_else(|| {
            builds
                .iter()
                .find(|build| build.downloads.contains_key("server:default"))
        })
        .ok_or_else(|| anyhow!("Paper has no downloadable build for Minecraft {version}"))?;
    let file = build
        .downloads
        .get("server:default")
        .ok_or_else(|| anyhow!("Paper build has no server download."))?;

    if cancel
        .map(|cancel| cancel.load(Ordering::SeqCst))
        .unwrap_or(false)
    {
        return Err(anyhow!("download cancelled"));
    }
    let tmp = target.with_file_name(".crafthost-paper.download");
    let _ = fs::remove_file(&tmp);
    progress(0.05, &format!("Downloading {}", file.name));
    let downloaded = match cancel {
        Some(cancel) => {
            download_to_limited_cancellable(&file.url, &tmp, None, cancel, &mut |frac, note| {
                progress(0.05 + frac * 0.94, note)
            })
        }
        None => download_to(&file.url, &tmp, &mut |frac, note| {
            progress(0.05 + frac * 0.94, note)
        }),
    };
    if let Err(error) = downloaded {
        let _ = fs::remove_file(&tmp);
        return Err(error);
    }
    validate_downloaded_jar(&tmp)?;
    let _ = fs::remove_file(target);
    fs::rename(&tmp, target).context("could not keep the Paper server jar")?;
    progress(1.0, "Paper server jar ready");
    Ok(())
}

// ------------------------------------------------------------------- java jre

#[cfg(not(target_os = "android"))]
fn adoptium_platform() -> (&'static str, &'static str) {
    crate::platform::java::adoptium_platform()
}

pub fn install_java(major: u32, progress: &mut dyn FnMut(f32, &str)) -> Result<PathBuf> {
    install_java_from(
        major,
        "https://api.adoptium.net/v3",
        &AtomicBool::new(false),
        progress,
    )
}

/// A verified Adoptium release selected from the official API. `checksum` is
/// the SHA-256 of the downloaded archive, not a value supplied by the caller.
#[derive(Clone, Debug)]
pub struct JavaPackage {
    pub url: String,
    pub checksum: String,
    pub size: u64,
    pub version: String,
}

#[cfg(not(target_os = "android"))]
#[derive(Deserialize)]
struct AdoptiumAsset {
    binary: AdoptiumBinary,
    #[serde(default)]
    release_name: String,
}

#[cfg(not(target_os = "android"))]
#[derive(Deserialize)]
struct AdoptiumBinary {
    package: AdoptiumPackage,
}

#[cfg(not(target_os = "android"))]
#[derive(Deserialize)]
struct AdoptiumPackage {
    link: String,
    checksum: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    name: String,
}

#[cfg(target_os = "android")]
pub fn fetch_java_package(major: u32, _api_base: &str) -> Result<JavaPackage> {
    let arch = crate::platform::java::android_jre_arch()
        .ok_or_else(|| anyhow!("this Android CPU architecture has no Java runtime build"))?;
    let (url, checksum, version) = crate::platform::java::android_jre_asset(major, arch)
        .ok_or_else(|| anyhow!("Android Java runtime is available for Java 8, 17, 21 and 25"))?;
    Ok(JavaPackage {
        url: url.to_string(),
        checksum: checksum.to_string(),
        size: 0,
        version: version.to_string(),
    })
}

#[cfg(not(target_os = "android"))]
pub fn fetch_java_package(major: u32, api_base: &str) -> Result<JavaPackage> {
    let (os, arch) = adoptium_platform();
    let base = api_base.trim_end_matches('/');
    let url =
        format!("{base}/assets/latest/{major}/hotspot?os={os}&architecture={arch}&image_type=jdk");
    let mut response = ureq::get(&url)
        .config()
        .timeout_global(Some(std::time::Duration::from_secs(15)))
        .timeout_connect(Some(std::time::Duration::from_secs(15)))
        .build()
        .header("User-Agent", UA)
        .call()
        .with_context(|| format!("could not reach the Java download API at {url}"))?;
    let assets: Vec<AdoptiumAsset> = response
        .body_mut()
        .read_json()
        .context("the Java download API returned an unexpected response")?;
    let asset = assets
        .into_iter()
        .find(|asset| {
            !asset.binary.package.link.trim().is_empty()
                && asset.binary.package.checksum.trim().len() == 64
        })
        .ok_or_else(|| anyhow!("Adoptium has no verified Java {major} JDK for {os}/{arch}"))?;
    let package = asset.binary.package;
    if package.size > 300 * 1024 * 1024 {
        return Err(anyhow!(
            "the Java {major} download is larger than the 300 MiB limit"
        ));
    }
    Ok(JavaPackage {
        url: package.link,
        checksum: package.checksum.trim().to_ascii_lowercase(),
        size: package.size,
        version: if asset.release_name.trim().is_empty() {
            package.name
        } else {
            asset.release_name
        },
    })
}

/// Downloads and installs a managed Temurin JDK into the shared download
/// cache. Everything is written into a hidden sibling of the final directory; a
/// failed checksum, cancellation or unpack error removes that sibling and
/// leaves an existing runtime untouched. This is the only download path; a
/// caller copies the verified result into each server that needs the major.
pub fn install_java_from(
    major: u32,
    api_base: &str,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<PathBuf> {
    if cancel.load(Ordering::SeqCst) {
        return Err(anyhow!("Java installation was cancelled"));
    }
    let cache = model::java_cache_dir();
    install_java_into(major, api_base, &cache, cancel, progress)
}

/// The cache root is a parameter so the complete download/checksum/extract/
/// replace path can be exercised against a loopback API without touching the
/// developer's real managed Java folder.
/// Windows antivirus scanners can briefly lock freshly unpacked files, so a
/// directory rename may fail with PermissionDenied for a moment. Retry a few
/// times before reporting the failure with a next step.
fn rename_with_retry(source: &Path, target: &Path) -> std::io::Result<()> {
    let mut last_error = None;
    for attempt in 0..5 {
        match fs::rename(source, target) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied && attempt < 4 => {
                last_error = Some(error);
                std::thread::sleep(std::time::Duration::from_millis(250 * (attempt + 1)));
            }
            Err(error) => return Err(error),
        }
    }
    Err(last_error.unwrap_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "the Java runtime folder stayed locked",
        )
    }))
}

fn install_java_into(
    major: u32,
    api_base: &str,
    cache: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<PathBuf> {
    if cancel.load(Ordering::SeqCst) {
        return Err(anyhow!("Java installation was cancelled"));
    }
    progress(
        0.01,
        &format!(
            "Looking up {} Java {major}",
            crate::platform::java::provider_label()
        ),
    );
    let package = fetch_java_package(major, api_base)?;
    fs::create_dir_all(cache)?;
    let id = format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0)
    );
    let staging = cache.join(format!(".incoming-temurin-{major}-{id}"));
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging)?;
    let _cleanup = JavaStaging {
        path: staging.clone(),
    };

    let archive = staging.join(crate::platform::java::archive_name());
    let limit = 300 * 1024 * 1024;
    progress(0.03, "Downloading the Java runtime");
    download_to_limited_cancellable(
        &package.url,
        &archive,
        Some(limit),
        cancel,
        &mut |fraction, note| progress(0.03 + fraction * 0.62, note),
    )
    .context("Java runtime download failed")?;
    if cancel.load(Ordering::SeqCst) {
        return Err(anyhow!("Java installation was cancelled"));
    }
    progress(0.68, "Verifying the downloaded checksum");
    let actual_size = fs::metadata(&archive)
        .context("could not read the downloaded Java archive metadata")?
        .len();
    if package.size > 0 && actual_size != package.size {
        return Err(anyhow!(
            "Java runtime size mismatch: the API advertised {} bytes, downloaded {actual_size}",
            package.size
        ));
    }
    let bytes = fs::read(&archive).context("could not read the downloaded Java archive")?;
    let actual = sha256_hex(&bytes);
    if actual != package.checksum {
        return Err(anyhow!(
            "Java runtime checksum mismatch: expected {}, downloaded {actual}",
            package.checksum
        ));
    }

    progress(0.73, "Unpacking the Java runtime");
    let unpacked = staging.join("unpacked");
    fs::create_dir_all(&unpacked)?;
    extract_java_archive(&archive, &unpacked, cancel)?;
    let payload = if unpacked.is_dir() {
        unpacked
    } else {
        bail!("the Java archive did not contain an unpacked folder")
    };
    if cancel.load(Ordering::SeqCst) {
        return Err(anyhow!("Java installation was cancelled"));
    }
    progress(0.94, "Looking for the java executable");
    let java = find_java_exe(&payload)
        .ok_or_else(|| anyhow!("the Java runtime was unpacked but no java executable was found"))?;
    let final_root = cache.join(format!("temurin-{major}"));
    let backup = cache.join(format!(".temurin-{major}-old-{id}"));
    let had_old = final_root.exists();
    if had_old {
        rename_with_retry(&final_root, &backup)
            .context("could not replace the previous Java runtime")?;
    }
    // `find_java_exe` may return a root/bin/java.exe or root/<jdk>/bin/java.exe.
    // Keep the directory that contains the actual distribution root.
    let source_root = if payload.join("bin").join(exe_name()).is_file()
        || java.parent().and_then(Path::parent) == Some(payload.as_path())
    {
        payload.clone()
    } else {
        java.parent()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .unwrap_or_else(|| payload.clone())
    };
    if let Err(error) = rename_with_retry(&source_root, &final_root) {
        if had_old {
            let _ = rename_with_retry(&backup, &final_root);
        }
        return Err(error).with_context(|| {
            format!(
                "could not install the Java runtime into {}. Close programs that scan this folder, then start the install again, or use Get Java manually from {}",
                final_root.display(),
                crate::platform::java::manual_download_url()
            )
        });
    }
    // The staging folder (and its archive) is removed by `_cleanup` after the
    // payload has been moved into place. Do not leave a hidden half-runtime.
    // Return the final path, not the pre-rename location.
    let relative = java
        .strip_prefix(&source_root)
        .unwrap_or(Path::new(exe_name()));
    let installed = final_root.join(relative);
    if !installed.is_file() {
        let _ = fs::remove_dir_all(&final_root);
        if had_old {
            let _ = fs::rename(&backup, &final_root);
        }
        bail!("the Java runtime was installed but its executable is missing");
    }
    // Record the hash-pinned download and the tree digest. A runtime without
    // this manifest is not offered for per-server reuse. If writing it fails,
    // restore the old runtime rather than leave an unverifiable install.
    if let Err(error) = crate::java_runtime::write_manifest(
        &final_root,
        major,
        &package.version,
        crate::platform::java::managed_origin(),
        None,
        Some(package.checksum.clone()),
    ) {
        let _ = fs::remove_dir_all(&final_root);
        if had_old {
            let _ = fs::rename(&backup, &final_root);
        }
        return Err(anyhow!(
            "could not record the Java runtime checksum: {error}"
        ));
    }
    // Keep the previous runtime until the replacement has been proven usable.
    // A failed final check must restore it instead of leaving no runtime.
    if had_old {
        let _ = fs::remove_dir_all(&backup);
    }
    progress(1.0, &format!("Java {major} is ready"));
    Ok(installed)
}

struct JavaStaging {
    path: PathBuf,
}

impl Drop for JavaStaging {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[cfg(target_os = "android")]
fn extract_java_archive(archive: &Path, root: &Path, cancel: &AtomicBool) -> Result<()> {
    let file = fs::File::open(archive).context("could not open the Android Java archive")?;
    let decoder = xz2::read::XzDecoder::new(file);
    let mut tar = tar::Archive::new(decoder);
    let entries = tar
        .entries()
        .context("could not read the Android Java archive")?;
    for entry in entries {
        if cancel.load(Ordering::SeqCst) {
            bail!("Java installation was cancelled");
        }
        let mut entry = entry.context("could not read the Android Java archive")?;
        entry
            .unpack_in(root)
            .context("could not extract the Android Java archive")?;
    }
    // Some archive managers drop the executable bit; the Java launcher and the
    // tools in bin must stay executable for every server copy.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(bin) = fs::read_dir(root.join("bin")) {
            for entry in bin.flatten() {
                let path = entry.path();
                if path.is_file() {
                    let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o755));
                }
            }
        }
    }
    Ok(())
}

#[cfg(not(target_os = "android"))]
fn extract_java_archive(archive: &Path, root: &Path, cancel: &AtomicBool) -> Result<()> {
    #[cfg(windows)]
    {
        // Windows releases are ZIP files. Keep the established package format.
        extract_java_zip(archive, root, cancel)?;
    }
    #[cfg(target_os = "linux")]
    {
        // Linux releases are tar.gz, while the managed-install tests use a
        // small ZIP fixture. The file signature selects the reader; it does
        // not guess from the download URL or extension.
        let mut file = fs::File::open(archive)?;
        let mut magic = [0u8; 4];
        let read = file.read(&mut magic)?;
        if read >= 2 && &magic[..2] == b"PK" {
            extract_java_zip(archive, root, cancel)?;
        } else {
            crate::platform::java::extract_tar_gz(archive, root, cancel)
                .map_err(|error| anyhow!(error))?;
        }
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        // Leave the existing macOS path unchanged. It uses the system archive
        // tools and is outside this port.
        let tar = archive.with_file_name("jdk.tar");
        let status = Command::new("gzip")
            .args(["-dc", &archive.to_string_lossy()])
            .stdout(Stdio::from(fs::File::create(&tar)?))
            .status()
            .context("could not unpack the Java archive")?;
        if !status.success() {
            bail!("could not decompress the Java archive");
        }
        let status = Command::new("tar")
            .args(["-xf", &tar.to_string_lossy(), "-C", &root.to_string_lossy()])
            .status()
            .context("could not extract the Java archive")?;
        let _ = fs::remove_file(&tar);
        if !status.success() {
            bail!("could not extract the Java archive");
        }
    }
    Ok(())
}

#[cfg(any(windows, target_os = "linux"))]
fn extract_java_zip(archive: &Path, root: &Path, cancel: &AtomicBool) -> Result<()> {
    let file = fs::File::open(archive)?;
    let mut zip = zip::ZipArchive::new(file).context("downloaded runtime is not a zip file")?;
    for index in 0..zip.len() {
        if cancel.load(Ordering::SeqCst) {
            bail!("Java installation was cancelled");
        }
        let mut entry = zip.by_index(index)?;
        let Some(rel) = entry.enclosed_name() else {
            continue;
        };
        let out_path = root.join(rel);
        if entry.is_dir() {
            fs::create_dir_all(&out_path)?;
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut out = fs::File::create(&out_path)?;
            std::io::copy(&mut entry, &mut out)?;
        }
    }
    Ok(())
}

/// Small dependency-free SHA-256 used to verify Adoptium's published package
/// checksum before a JDK is unpacked or registered.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut digest = Sha256::new();
    digest.update(bytes);
    digest.finish_hex()
}

/// Incremental SHA-256, so a large archive can be hashed without holding it in
/// memory. `sha256_hex` is the one-shot form of the same algorithm.
pub struct Sha256 {
    state: [u32; 8],
    buffer: Vec<u8>,
    length: u64,
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256 {
    pub fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buffer: Vec::with_capacity(64),
            length: 0,
        }
    }

    pub fn update(&mut self, bytes: &[u8]) {
        self.length = self.length.wrapping_add(bytes.len() as u64);
        self.buffer.extend_from_slice(bytes);
        let blocks = self.buffer.len() / 64;
        for index in 0..blocks {
            let start = index * 64;
            let block: Result<[u8; 64], _> = self.buffer[start..start + 64].try_into();
            if let Ok(block) = block {
                compress(&mut self.state, &block);
            }
        }
        self.buffer.drain(..blocks * 64);
    }

    pub fn finish_hex(mut self) -> String {
        let bit_len = self.length.wrapping_mul(8);
        self.buffer.push(0x80);
        while self.buffer.len() % 64 != 56 {
            self.buffer.push(0);
        }
        self.buffer.extend_from_slice(&bit_len.to_be_bytes());
        for block in self.buffer.as_chunks::<64>().0 {
            compress(&mut self.state, block);
        }
        self.state
            .iter()
            .map(|word| format!("{word:08x}"))
            .collect()
    }
}

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
    let mut w = [0u32; 64];
    for (i, chunk) in block.as_chunks::<4>().0.iter().enumerate() {
        w[i] = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
    }
    for i in 16..64 {
        let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
        let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16]
            .wrapping_add(s0)
            .wrapping_add(w[i - 7])
            .wrapping_add(s1);
    }
    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = *state;
    for i in 0..64 {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let ch = (e & f) ^ ((!e) & g);
        let t1 = hh
            .wrapping_add(s1)
            .wrapping_add(ch)
            .wrapping_add(K[i])
            .wrapping_add(w[i]);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let maj = (a & b) ^ (a & c) ^ (b & c);
        let t2 = s0.wrapping_add(maj);
        hh = g;
        g = f;
        f = e;
        e = d.wrapping_add(t1);
        d = c;
        c = b;
        b = a;
        a = t1.wrapping_add(t2);
    }
    state[0] = state[0].wrapping_add(a);
    state[1] = state[1].wrapping_add(b);
    state[2] = state[2].wrapping_add(c);
    state[3] = state[3].wrapping_add(d);
    state[4] = state[4].wrapping_add(e);
    state[5] = state[5].wrapping_add(f);
    state[6] = state[6].wrapping_add(g);
    state[7] = state[7].wrapping_add(hh);
}

fn find_java_exe(root: &Path) -> Option<PathBuf> {
    let direct = root.join("bin").join(exe_name());
    if direct.is_file() {
        return Some(direct);
    }
    let read = fs::read_dir(root).ok()?;
    for entry in read.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        for candidate in [
            dir.join("bin").join(exe_name()),
            dir.join("Contents")
                .join("Home")
                .join("bin")
                .join(exe_name()),
            dir.join("jre").join("bin").join(exe_name()),
        ] {
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

// ----------------------------------------------------------------- utilities

pub fn reveal_dir(path: &Path) {
    if !path.exists() {
        return;
    }
    #[cfg(windows)]
    {
        let _ = Command::new("explorer").arg(path).spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("open").arg(path).spawn();
    }
    #[cfg(all(not(windows), not(target_os = "macos"), not(target_os = "android")))]
    {
        let _ = Command::new("xdg-open").arg(path).spawn();
    }
    #[cfg(target_os = "android")]
    {
        // Android has no xdg-open and the folder is app-private; the Files
        // tab inside the app shows the same files.
        let _ = path;
    }
}

pub fn find_server_jars(dir: &Path) -> Vec<String> {
    let Ok(read) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut jars: Vec<String> = read
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            let name = path.file_name()?.to_string_lossy().to_string();
            if path.is_file() && name.to_ascii_lowercase().ends_with(".jar") {
                Some(name)
            } else {
                None
            }
        })
        .collect();
    jars.sort();
    if let Some(index) = jars
        .iter()
        .position(|n| n.eq_ignore_ascii_case("server.jar"))
    {
        let preferred = jars.remove(index);
        jars.insert(0, preferred);
    }
    jars
}

/// The first root jar in preference order. Pro folder import validates every
/// candidate instead of stopping at this name.
pub fn find_server_jar(dir: &Path) -> Option<String> {
    find_server_jars(dir).into_iter().next()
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
    fn apk_path_is_found_in_the_process_memory_map() {
        let maps = "12a-12b r--p 00000000 fd:04 123 /system/bin/app_process64\n\
            12c-12d r--p 00000000 fd:04 456 /data/app/~~x==/com.crafthost.android-y==/base.apk\n\
            12e-12f r--p 00000000 fd:04 789 /system/lib64/libc.so\n";
        assert_eq!(
            apk_path_from_maps(maps),
            Some(PathBuf::from(
                "/data/app/~~x==/com.crafthost.android-y==/base.apk"
            ))
        );
        assert_eq!(apk_path_from_maps("1-2 r--p 0 0 0 [vdso]\n"), None);
    }

    #[test]
    fn bundled_cxx_shared_is_extracted_once_from_the_apk() {
        let dir = scratch("cxx-shared");
        let apk = dir.join("base.apk");
        {
            let file = fs::File::create(&apk).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            zip.start_file(
                "lib/x86_64/libc++_shared.so",
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
            zip.write_all(b"cxx shared payload").unwrap();
            zip.finish().unwrap();
        }
        let dest = dir.join("native-libs");
        let out = extract_cxx_shared(&apk, "x86_64", &dest).unwrap();
        assert_eq!(out, dest.join("libc++_shared.so"));
        assert_eq!(fs::read(&out).unwrap(), b"cxx shared payload");
        // A second call reuses the extracted file without touching the APK.
        fs::remove_file(&apk).unwrap();
        assert_eq!(extract_cxx_shared(&apk, "x86_64", &dest).unwrap(), out);
        // A missing ABI entry gives a clear error and leaves no file behind.
        let other = dir.join("other");
        let arm_apk = dir.join("arm.apk");
        {
            let f = fs::File::create(&arm_apk).unwrap();
            let mut z = zip::ZipWriter::new(f);
            z.start_file(
                "lib/arm64-v8a/libc++_shared.so",
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
            z.write_all(b"arm").unwrap();
            z.finish().unwrap();
        }
        let error = extract_cxx_shared(&arm_apk, "x86_64", &other).unwrap_err();
        assert!(error.contains("lib/x86_64/libc++_shared.so"), "{error}");
        assert!(!other.join("libc++_shared.so").exists());
    }

    #[test]
    fn android_library_path_keeps_runtime_native_and_inherited_folders() {
        let runtime = Path::new("/data/user/0/app/files/server/.crafthost-java/lib");
        let native = Path::new("/data/app/~~x==/app-y==/lib/x86_64");
        assert_eq!(
            android_library_path(Some(runtime), Some(native), None),
            "/data/user/0/app/files/server/.crafthost-java/lib:/data/app/~~x==/app-y==/lib/x86_64"
        );
        assert_eq!(
            android_library_path(Some(runtime), Some(native), Some("/vendor/lib64".into())),
            "/data/user/0/app/files/server/.crafthost-java/lib:/data/app/~~x==/app-y==/lib/x86_64:/vendor/lib64"
        );
        assert_eq!(
            android_library_path(None, Some(native), Some("".into())),
            "/data/app/~~x==/app-y==/lib/x86_64",
            "empty inherited entries must not add an empty path part"
        );
    }

    #[test]
    fn whitelist_default_follows_the_26_3_change() {
        assert!(!whitelist_default("1.21.4"));
        assert!(!whitelist_default(""));
        assert!(whitelist_default("26.3"));
        assert!(whitelist_default("26.3.0"));
        assert!(whitelist_default("26.3-rc-3"));
        assert!(whitelist_default("27.0"));
    }

    #[test]
    fn whitelist_names_reads_only_real_entries() {
        let dir = scratch("whitelist-names");
        fs::write(
            dir.join("whitelist.json"),
            r#"[
                {"uuid":"11111111-1111-1111-1111-111111111111","name":"Steve"},
                {"uuid":"22222222-2222-2222-2222-222222222222","name":"Alex"},
                {"uuid":"33333333-3333-3333-3333-333333333333","name":"steve"},
                {"uuid":"44444444-4444-4444-4444-444444444444"},
                {"uuid":"55555555-5555-5555-5555-555555555555","name":"two words"}
            ]"#,
        )
        .unwrap();
        assert_eq!(
            whitelist_names(&dir),
            Some(vec!["Steve".to_string(), "Alex".to_string()])
        );

        fs::write(dir.join("whitelist.json"), "not json").unwrap();
        assert_eq!(
            whitelist_names(&dir),
            None,
            "a malformed file is unknown, not an empty whitelist"
        );

        fs::remove_file(dir.join("whitelist.json")).unwrap();
        assert_eq!(whitelist_names(&dir), Some(Vec::new()));
    }

    #[test]
    fn versions_without_server_jars_are_not_offered() {
        assert!(!release_has_server("1.0"));
        assert!(!release_has_server("1.2"));
        assert!(!release_has_server("1.2.4"));
        assert!(release_has_server("1.2.5"));
        assert!(release_has_server("1.3"));
        assert!(release_has_server("26.3"));
    }

    #[test]
    fn properties_round_trip() {
        let dir = scratch("properties");
        let mut props = Properties::load(&dir);
        props.set("server-port", "25566");
        props.set_bool("online-mode", false);
        props.set("motd", "Crafthost & friends");
        props.save(&dir).unwrap();

        let reloaded = Properties::load(&dir);
        assert_eq!(reloaded.port(), 25566);
        assert!(!reloaded.get_bool("online-mode", true));
        assert_eq!(reloaded.get_or("motd", ""), "Crafthost & friends");
    }

    #[test]
    fn native_access_flag_is_only_for_java_21_and_newer() {
        let cases = [
            ("8", false),
            ("17", false),
            ("21", true),
            ("25", true),
            ("not-a-version", false),
        ];
        for (version, expected) in cases {
            let java = JavaInstall {
                path: String::new(),
                version: Some(version.to_string()),
            };
            assert_eq!(
                supports_native_access(java.major()),
                expected,
                "Java {version}"
            );
        }
        assert!(!supports_native_access(None));
    }

    #[test]
    fn required_java_is_read_from_the_server_jar_class_header() {
        let dir = scratch("java-major");
        let jar = dir.join("server.jar");
        let file = fs::File::create(&jar).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        zip.start_file(
            "net/minecraft/bundler/Main.class",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        // CAFEBABE, minor 0, major 69 (Java 25).
        zip.write_all(&[0xCA, 0xFE, 0xBA, 0xBE, 0, 0, 0, 69])
            .unwrap();
        zip.finish().unwrap();
        assert_eq!(required_java_major(&jar), Some(25));

        let old = dir.join("old.jar");
        let file = fs::File::create(&old).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        zip.start_file(
            "net/minecraft/server/Main.class",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        zip.write_all(&[0xCA, 0xFE, 0xBA, 0xBE, 0, 0, 0, 61])
            .unwrap();
        zip.finish().unwrap();
        assert_eq!(required_java_major(&old), Some(17));

        let not_a_jar = dir.join("not.jar");
        fs::write(&not_a_jar, b"not a zip").unwrap();
        assert_eq!(required_java_major(&not_a_jar), None);

        // Paperclip classes are Java 17 even when the downloaded server is 25;
        // version.json is authoritative for Paper and its forks.
        let paper = dir.join("paper.jar");
        let file = fs::File::create(&paper).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        zip.start_file(
            "io/papermc/paperclip/Paperclip.class",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        zip.write_all(&[0xCA, 0xFE, 0xBA, 0xBE, 0, 0, 0, 61])
            .unwrap();
        zip.start_file("version.json", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(br#"{"id":"26.3","java_version":25}"#)
            .unwrap();
        zip.finish().unwrap();
        assert_eq!(required_java_major(&paper), Some(25));

        // A repackaged jar with no metadata still falls back to its classes.
        let repacked = dir.join("repacked.jar");
        let file = fs::File::create(&repacked).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        zip.start_file(
            "libraries/newer/Helper.class",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        zip.write_all(&[0xCA, 0xFE, 0xBA, 0xBE, 0, 0, 0, 69])
            .unwrap();
        zip.finish().unwrap();
        assert_eq!(required_java_major(&repacked), Some(25));
    }

    #[test]
    fn repeated_saves_do_not_duplicate_content() {
        let dir = scratch("properties-resave");
        fs::write(
            dir.join("server.properties"),
            "# hand written\nmotd=Hello\n",
        )
        .unwrap();
        let mut props = Properties::load(&dir);
        props.set("server-port", "25566");
        props.save(&dir).unwrap();
        // Saving the same in-memory properties twice must be idempotent.
        props.save(&dir).unwrap();

        let text = fs::read_to_string(dir.join("server.properties")).unwrap();
        assert_eq!(text.matches("# hand written").count(), 1, "{text}");
        assert_eq!(text.matches("motd=Hello").count(), 1, "{text}");
        assert_eq!(text.matches("server-port=25566").count(), 1, "{text}");
    }

    #[test]
    fn properties_keep_unknown_keys_and_comments() {
        let dir = scratch("properties-raw");
        fs::write(
            dir.join("server.properties"),
            "# hand written\nserver-port=25577\nlevel-seed=123456\n",
        )
        .unwrap();
        let mut props = Properties::load(&dir);
        props.set("motd", "hi");
        props.save(&dir).unwrap();

        let text = fs::read_to_string(dir.join("server.properties")).unwrap();
        assert!(text.contains("level-seed=123456"));
        assert!(text.contains("# hand written"));
        assert!(text.contains("motd=hi"));
        assert_eq!(props.level_name(), "world");
    }

    #[test]
    fn eula_is_only_written_on_acceptance() {
        let dir = scratch("eula");
        assert!(!eula_accepted(&dir));
        accept_eula(&dir).unwrap();
        assert!(eula_accepted(&dir));

        fs::write(dir.join("eula.txt"), "eula=false\n").unwrap();
        assert!(!eula_accepted(&dir));
        accept_eula(&dir).unwrap();
        assert!(eula_accepted(&dir));
    }

    #[test]
    fn non_zip_downloads_are_rejected() {
        let dir = scratch("jar-check");
        fs::write(dir.join("page.jar"), b"<html>error</html>").unwrap();
        assert!(!is_zip_archive(&dir.join("page.jar")));
        fs::write(dir.join("server.jar"), b"PKrest").unwrap();
        assert!(is_zip_archive(&dir.join("server.jar")));

        let mut truncated = vec![0u8; 2048];
        truncated[..4].copy_from_slice(b"PK\x03\x04");
        fs::write(dir.join("truncated.jar"), &truncated).unwrap();
        assert!(is_zip_archive(&dir.join("truncated.jar")));
        assert!(
            validate_downloaded_jar(&dir.join("truncated.jar")).is_err(),
            "a magic-only truncated zip must not pass validation"
        );

        let valid = dir.join("valid.jar");
        let file = fs::File::create(&valid).unwrap();
        let mut archive = zip::ZipWriter::new(file);
        archive
            .start_file(
                "META-INF/MANIFEST.MF",
                zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Stored),
            )
            .unwrap();
        archive.write_all(&vec![b'x'; 2048]).unwrap();
        archive.finish().unwrap();
        validate_downloaded_jar(&valid).expect("a valid zip should pass");
    }

    #[test]
    fn loader_jars_are_not_mislabelled_as_vanilla() {
        let dir = scratch("loader-detect");
        let forge = dir.join("forge-1.21.5.jar");
        fs::write(&forge, b"not a zip").unwrap();
        assert_eq!(detect_server_software(&forge), Some(SOFTWARE_FORGE));
        // NeoForge contains "forge"; it must win the filename check without
        // changing the existing Forge result.
        let neoforge = dir.join("neoforge-21.1.0.jar");
        fs::write(&neoforge, b"not a zip").unwrap();
        assert_eq!(detect_server_software(&neoforge), Some(SOFTWARE_NEOFORGE));
        let custom = dir.join("custom-server.jar");
        fs::write(&custom, b"not a zip").unwrap();
        assert_eq!(detect_server_software(&custom), None);
    }

    #[test]
    fn jar_detection_prefers_server_jar() {
        let dir = scratch("jars");
        fs::write(dir.join("paper-1.21.jar"), b"x").unwrap();
        assert_eq!(find_server_jar(&dir).as_deref(), Some("paper-1.21.jar"));
        fs::write(dir.join("server.jar"), b"x").unwrap();
        assert_eq!(find_server_jar(&dir).as_deref(), Some("server.jar"));
    }

    #[test]
    fn a_stalled_download_is_bounded() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::time::{Duration, Instant};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let _stalled = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 1024];
            let _ = stream.read(&mut request);
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: 20\r\nConnection: close\r\n\r\n"
            );
            std::thread::sleep(Duration::from_secs(2));
        });
        let dir = scratch("download-stall");
        let dest = dir.join("download.bin");
        let started = Instant::now();
        let error = download_to_limited_with_timeout(
            &format!("http://127.0.0.1:{port}/file"),
            &dest,
            None,
            Duration::from_millis(100),
            Duration::from_secs(2),
            None,
            &mut |_, _| {},
        )
        .unwrap_err();
        assert!(
            started.elapsed() < Duration::from_millis(1500),
            "a stalled body must be stopped by the read timeout"
        );
        assert!(
            format!("{error:#}").contains("download interrupted"),
            "the stalled read should be reported as an interrupted download: {error:#}"
        );
    }

    #[test]
    fn cancelling_a_server_download_publishes_nothing() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 1024];
            let _ = stream.read(&mut request);
            let metadata = format!(
                "{{\"downloads\":{{\"server\":{{\"url\":\"http://127.0.0.1:{port}/server.jar\"}}}}}}"
            );
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                metadata.len(),
                metadata
            );
            drop(stream);
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 1024];
            let _ = stream.read(&mut request);
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.write_all(b"partial!");
        });
        let dir = scratch("download-cancel");
        let target = dir.join("server.jar");
        let entry = VersionEntry {
            id: "1.21.4".to_string(),
            kind: "release".to_string(),
            url: format!("http://127.0.0.1:{port}/1.21.4.json"),
        };
        let cancel = AtomicBool::new(true);
        let error = download_server_to_cancellable(&entry, &target, Some(&cancel), &mut |_, _| {})
            .unwrap_err();
        // The token is checked before the request, so this test deliberately
        // leaves the loopback listener unused; its detached thread is harmless.
        drop(server);
        assert!(
            format!("{error:#}").contains("cancelled"),
            "the cancellation reason should be explicit: {error:#}"
        );
        assert!(
            !target.exists(),
            "a cancelled download must not publish a jar"
        );
        assert!(
            !dir.join("server.jar.download").exists(),
            "a cancelled download must remove its temporary file"
        );
    }

    #[test]
    fn capped_download_refuses_content_length_and_streamed_overflow() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        for advertised in [true, false] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let server = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0u8; 1024];
                let _ = stream.read(&mut request);
                if advertised {
                    write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: 20\r\nConnection: close\r\n\r\n"
                    )
                    .unwrap();
                } else {
                    write!(stream, "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n").unwrap();
                }
                let _ = stream.write_all(&[b'x'; 20]);
            });
            let dir = scratch(if advertised {
                "download-cap-length"
            } else {
                "download-cap-stream"
            });
            let dest = dir.join("download.bin");
            let error = download_to_limited(
                &format!("http://127.0.0.1:{port}/file"),
                &dest,
                Some(10),
                &mut |_, _| {},
            )
            .unwrap_err();
            assert!(
                format!("{error:#}").to_lowercase().contains("limit"),
                "the limit error should be explicit: {error:#}"
            );
            if advertised {
                assert!(
                    !dest.exists(),
                    "a declared over-limit body must be refused before creating the file"
                );
            } else {
                let written = fs::metadata(&dest).map(|meta| meta.len()).unwrap_or(0);
                assert_eq!(
                    written, 20,
                    "the streamed body is stopped at the first over-limit read"
                );
            }
            server.join().unwrap();
        }
    }
}

#[cfg(test)]
mod network_tests {
    use super::*;

    struct Cleanup(PathBuf);

    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn sha256_matches_known_vectors() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    fn fake_jre_zip() -> Vec<u8> {
        let mut bytes = Vec::new();
        {
            let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut bytes));
            zip.start_file(
                format!("jre/bin/{}", exe_name()),
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
            zip.write_all(b"fake java executable").unwrap();
            zip.finish().unwrap();
        }
        bytes
    }

    /// Serves the Adoptium assets response and then the archive. The tests use
    /// HTTP only so the complete managed-install path can run without a live
    /// Adoptium call or a real JDK.
    fn serve_java(
        major: u32,
        checksum: String,
        archive: Vec<u8>,
        advertised_size: u64,
    ) -> (String, std::thread::JoinHandle<()>) {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let url = format!("http://127.0.0.1:{port}/v3");
        let thread = std::thread::spawn(move || {
            for _ in 0..2 {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let mut request = [0u8; 2048];
                let _ = stream.read(&mut request);
                let text = String::from_utf8_lossy(&request);
                let path = text
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/");
                let body = if path.contains("/assets/latest/") {
                    // Proves the managed download is a JDK, as required by the
                    // per-server runtime feature, not the old global JRE.
                    assert!(
                        text.contains("image_type=jdk"),
                        "Adoptium assets request must ask for a JDK: {}",
                        text.lines().next().unwrap_or("")
                    );
                    serde_json::json!([{
                        "binary": {"package": {
                            "link": format!("http://127.0.0.1:{port}/jre.zip"),
                            "checksum": checksum,
                            "size": advertised_size,
                            "name": format!("temurin-{major}.zip")
                        }},
                        "release_name": format!("jdk-{major}.0.1+1")
                    }])
                    .to_string()
                    .into_bytes()
                } else {
                    archive.clone()
                };
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .unwrap();
                stream.write_all(&body).unwrap();
            }
        });
        (url, thread)
    }

    #[test]
    fn managed_java_install_verifies_and_lands_cleanly() {
        let archive = fake_jre_zip();
        let checksum = sha256_hex(&archive);
        let advertised = archive.len() as u64;
        let (api, server) = serve_java(21, checksum, archive, advertised);
        let root =
            std::env::temp_dir().join(format!("crafthost-java-managed-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let _cleanup = Cleanup(root.clone());
        let cancel = AtomicBool::new(false);
        let mut fractions = Vec::new();
        let exe = install_java_into(21, &api, &root, &cancel, &mut |fraction, _| {
            fractions.push(fraction);
        })
        .expect("managed Java install");
        assert!(exe.is_file());
        assert!(fractions.last().copied().unwrap_or(0.0) >= 0.99);
        assert!(root.join("temurin-21").is_dir());
        assert!(!root.read_dir().unwrap().flatten().any(|entry| entry
            .file_name()
            .to_string_lossy()
            .starts_with(".incoming-")));
        server.join().unwrap();
    }

    #[test]
    fn a_failed_java_reinstall_keeps_the_existing_runtime() {
        let archive = fake_jre_zip();
        let checksum = sha256_hex(&archive);
        let root =
            std::env::temp_dir().join(format!("crafthost-java-existing-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let _cleanup = Cleanup(root.clone());

        let advertised = archive.len() as u64;
        let (api, server) = serve_java(21, checksum, archive.clone(), advertised);
        let old = install_java_into(21, &api, &root, &AtomicBool::new(false), &mut |_, _| {})
            .expect("first Java install");
        server.join().unwrap();
        assert!(old.is_file());

        let advertised = archive.len() as u64;
        let (api, server) = serve_java(21, "0".repeat(64), archive, advertised);
        install_java_into(21, &api, &root, &AtomicBool::new(false), &mut |_, _| {})
            .expect_err("checksum mismatch must fail the replacement");
        server.join().unwrap();
        assert!(
            old.is_file(),
            "a failed replacement must restore/keep the previous runtime"
        );
        assert!(root.join("temurin-21").is_dir());
        assert!(!root.read_dir().unwrap().flatten().any(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            name.starts_with(".incoming-") || name.starts_with(".temurin-")
        }));
    }

    #[test]
    fn managed_java_checksum_mismatch_leaves_no_runtime() {
        let archive = fake_jre_zip();
        let advertised = archive.len() as u64;
        let (api, server) = serve_java(21, "0".repeat(64), archive, advertised);
        let root = std::env::temp_dir().join(format!("crafthost-java-bad-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let _cleanup = Cleanup(root.clone());
        let error = install_java_into(21, &api, &root, &AtomicBool::new(false), &mut |_, _| {})
            .expect_err("a checksum mismatch must fail");
        assert!(error.to_string().contains("checksum mismatch"));
        assert!(!root.join("temurin-21").exists());
        assert_eq!(root.read_dir().unwrap().count(), 0);
        server.join().unwrap();
    }

    #[test]
    fn managed_java_rejects_the_wrong_advertised_size_before_checksum() {
        let archive = fake_jre_zip();
        let checksum = sha256_hex(&archive);
        let advertised = archive.len() as u64 + 1;
        let (api, server) = serve_java(21, checksum, archive, advertised);
        let root = std::env::temp_dir().join(format!("crafthost-java-size-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let _cleanup = Cleanup(root.clone());
        let error = install_java_into(21, &api, &root, &AtomicBool::new(false), &mut |_, _| {})
            .expect_err("an advertised-size mismatch must fail the download");
        assert!(
            error.to_string().contains("size mismatch"),
            "unexpected error: {error:#}"
        );
        assert!(!root.join("temurin-21").exists());
        server.join().unwrap();
    }

    #[test]
    fn managed_java_cancellation_leaves_no_runtime() {
        let root =
            std::env::temp_dir().join(format!("crafthost-java-cancel-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let _cleanup = Cleanup(root.clone());
        let cancel = AtomicBool::new(true);
        let error = install_java_into(21, "http://127.0.0.1:1/v3", &root, &cancel, &mut |_, _| {})
            .expect_err("a cancelled install must fail");
        assert!(error.to_string().contains("cancelled"));
        assert!(!root.join("temurin-21").exists());
    }

    #[test]
    fn busy_ports_are_skipped_and_named_by_the_owner_probe() {
        let before = port_helper_files();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let busy = listener.local_addr().unwrap().port();
        assert!(!port_is_available(busy));
        let loopback = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let loopback_port = loopback.local_addr().unwrap().port();
        assert!(!port_is_available(loopback_port));
        // Under a parallel test run another test can take a free port between
        // the probe and the next check, so only the skipping rules are stable.
        let picked = choose_free_port(busy, &[]).expect("a free port after a busy one");
        assert_ne!(picked, busy);
        assert_ne!(picked, loopback_port);
        let excluded = [picked];
        let next = choose_free_port(picked, &excluded).expect("excluded port skipped");
        assert_ne!(next, picked);
        assert_eq!(
            choose_free_port_with(25565, &[25565], |port| port != 25566),
            Some(25567)
        );
        // The owner lookup is Windows-only, but when it has a result it must at
        // least name this port's process rather than another port's.
        if let Some(owner) = port_owner(busy) {
            assert!(owner.contains(&std::process::id().to_string()), "{owner}");
        }
        // Port checks used to launch a freshly extracted helper from %TEMP%,
        // which made Windows Firewall ask about an unsigned program. Nothing
        // in this path may write one of those probes again.
        assert_eq!(
            before,
            port_helper_files(),
            "port checks must not create a helper executable in %TEMP%"
        );
    }

    fn port_helper_files() -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(std::env::temp_dir())
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| {
                let name = name.to_ascii_lowercase();
                name.contains("checkport")
                    || name.contains("porttest")
                    || name.contains("portprobe")
            })
            .collect();
        names.sort();
        names
    }

    #[test]
    #[ignore = "downloads the server jar from Mojang"]
    fn fetches_versions_and_downloads_server_jar() {
        let versions = fetch_versions().expect("version manifest");
        assert!(versions.len() > 50, "manifest should list many versions");
        let entry = versions
            .iter()
            .find(|v| v.id == "1.21.4")
            .or_else(|| versions.iter().find(|v| v.kind == "release"))
            .cloned()
            .expect("a release version");

        let dir = std::env::temp_dir().join(format!("crafthost-jar-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let _cleanup = Cleanup(dir.clone());

        let mut last = 0.0f32;
        let path = download_server(&dir, &entry, &mut |fraction, _| last = fraction)
            .expect("server jar download");
        assert!(path.is_file());
        assert!(path.metadata().unwrap().len() > 1_000_000);
        assert!(last > 0.9);

        let mut signature = [0u8; 4];
        fs::File::open(&path)
            .unwrap()
            .read_exact(&mut signature)
            .unwrap();
        assert_eq!(
            &signature, b"PK\x03\x04",
            "server jar should be a zip archive"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "downloads a Java 21 runtime"]
    fn installs_java_runtime() {
        let exe = install_java(21, &mut |_, _| {}).expect("java install");
        assert!(exe.is_file(), "java executable should exist");
        let version = java_version(&exe.to_string_lossy()).expect("java -version");
        assert!(
            version.starts_with("21"),
            "unexpected java version: {version}"
        );

        let detected = detect_java();
        assert!(
            detected.iter().any(|j| j.path == exe.to_string_lossy()),
            "provisioned runtime should be detected"
        );
    }

    #[test]
    fn proxy_configs_supply_the_reserved_port_without_server_properties() {
        let root =
            std::env::temp_dir().join(format!("crafthost-proxy-port-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("velocity.toml"), "bind = \"0.0.0.0:25580\"\n").unwrap();
        assert_eq!(Properties::load(&root).port(), 25580);
        fs::remove_file(root.join("velocity.toml")).unwrap();
        fs::write(
            root.join("config.yml"),
            "listeners:\n- host: '0.0.0.0:25581'\n",
        )
        .unwrap();
        assert_eq!(Properties::load(&root).port(), 25581);
        assert!(!root.join("server.properties").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    #[ignore = "downloads the real Paper 1.21.4 clip from PaperMC"]
    fn downloads_a_real_paper_server_jar() {
        let dir = std::env::temp_dir().join(format!("crafthost-paper-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let _cleanup = Cleanup(dir.clone());
        let target = dir.join("server.jar");
        let mut last = 0.0f32;
        download_paper_server(&target, "1.21.4", &mut |fraction, _| last = fraction)
            .expect("Paper download");
        assert!(target.is_file());
        assert!(target.metadata().unwrap().len() > 100_000);
        assert!(last > 0.9);
        assert_eq!(detect_server_software(&target), Some(SOFTWARE_PAPER));
    }

    #[test]
    #[ignore = "downloads a Java 25 runtime"]
    fn installs_java_25_runtime() {
        let exe = install_java(25, &mut |_, _| {}).expect("java 25 install");
        assert!(exe.is_file(), "java executable should exist");
        let version = java_version(&exe.to_string_lossy()).expect("java -version");
        assert!(
            version.starts_with("25"),
            "unexpected java version: {version}"
        );
        let detected = detect_java();
        assert!(
            detected.iter().any(|j| j.path == exe.to_string_lossy()),
            "provisioned Java 25 should be detected"
        );
    }
}

#[cfg(test)]
mod offline_whitelist_tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct Temp(PathBuf);

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn temp(name: &str) -> Temp {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "crafthost-offline-whitelist-{name}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        Temp(path)
    }

    #[test]
    fn md5_matches_the_standard_vectors() {
        assert_eq!(
            md5(b""),
            [
                0xd4, 0x1d, 0x8c, 0xd9, 0x8f, 0x00, 0xb2, 0x04, 0xe9, 0x80, 0x09, 0x98, 0xec, 0xf8,
                0x42, 0x7e
            ]
        );
        assert_eq!(
            md5(b"abc"),
            [
                0x90, 0x01, 0x50, 0x98, 0x3c, 0xd2, 0x4f, 0xb0, 0xd6, 0x96, 0x3f, 0x7d, 0x28, 0xe1,
                0x7f, 0x72
            ]
        );
    }

    #[test]
    fn offline_uuid_matches_java_for_known_names() {
        assert_eq!(
            offline_uuid("crafthosttest"),
            "ce1f29e8-c50a-3e24-84a8-d8ba183930c3"
        );
        assert_eq!(
            offline_uuid("Notch"),
            "b50ad385-829d-3141-a216-7e7d7539ba7f"
        );
    }

    #[test]
    fn offline_add_keeps_other_entries_and_writes_only_name_and_uuid() {
        let temp = temp("keep");
        fs::write(
            temp.0.join("whitelist.json"),
            "[\n  {\n    \"uuid\": \"b50ad385-829d-3141-a216-7e7d7539ba7f\",\n    \"name\": \"Notch\"\n  }\n]\n",
        )
        .unwrap();

        assert!(whitelist_add_offline(&temp.0, "crafthosttest").unwrap());
        let entries: Vec<serde_json::Value> =
            serde_json::from_str(&fs::read_to_string(temp.0.join("whitelist.json")).unwrap())
                .unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0]["name"], "Notch");
        assert_eq!(entries[1]["name"], "crafthosttest");
        assert_eq!(entries[1]["uuid"], "ce1f29e8-c50a-3e24-84a8-d8ba183930c3");
        assert_eq!(entries[1].as_object().unwrap().len(), 2);

        assert!(
            whitelist_add_offline(&temp.0, "CRAFTHOSTTEST").unwrap(),
            "a different casing must replace the stale entry"
        );
        assert!(!whitelist_add_offline(&temp.0, "CRAFTHOSTTEST").unwrap());
        let entries: Vec<serde_json::Value> =
            serde_json::from_str(&fs::read_to_string(temp.0.join("whitelist.json")).unwrap())
                .unwrap();
        assert_eq!(entries.len(), 2, "a duplicate must not be added twice");
        assert_eq!(entries[0]["name"], "Notch");
        assert_eq!(entries[1]["name"], "CRAFTHOSTTEST");
        assert_eq!(entries[1]["uuid"], offline_uuid("CRAFTHOSTTEST"));
    }

    #[test]
    fn offline_add_and_remove_match_case_insensitively_without_duplicates() {
        let temp = temp("case");
        fs::write(
            temp.0.join("whitelist.json"),
            r#"[{"uuid":"ce1f29e8-c50a-3e24-84a8-d8ba183930c3","name":"crafthosttest"}]"#,
        )
        .unwrap();

        assert!(whitelist_add_offline(&temp.0, "CrafthostTest").unwrap());
        let entries: Vec<serde_json::Value> =
            serde_json::from_str(&fs::read_to_string(temp.0.join("whitelist.json")).unwrap())
                .unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["name"], "CrafthostTest");
        assert_eq!(entries[0]["uuid"], offline_uuid("CrafthostTest"));

        assert!(whitelist_remove_offline(&temp.0, "CRAFTHOSTTEST").unwrap());
        let entries: Vec<serde_json::Value> =
            serde_json::from_str(&fs::read_to_string(temp.0.join("whitelist.json")).unwrap())
                .unwrap();
        assert!(entries.is_empty());
        assert!(!whitelist_remove_offline(&temp.0, "CrafthostTest").unwrap());
    }

    #[test]
    fn offline_add_refuses_bad_names_and_bad_json_without_writing() {
        let temp = temp("bad");
        assert!(whitelist_add_offline(&temp.0, "two words").is_err());
        assert!(whitelist_add_offline(&temp.0, "@a").is_err());
        assert!(!temp.0.join("whitelist.json").exists());

        fs::write(temp.0.join("whitelist.json"), "not json").unwrap();
        let error = whitelist_add_offline(&temp.0, "crafthosttest").unwrap_err();
        assert!(error.contains("not valid JSON"), "{error}");
        assert_eq!(
            fs::read_to_string(temp.0.join("whitelist.json")).unwrap(),
            "not json"
        );
    }
}
