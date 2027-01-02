use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::catalog::percent_encode;
use crate::minecraft;
use crate::model::ServerConfig;

const HTTP_TIMEOUT: Duration = Duration::from_secs(12);
const INSTALLER_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const MAX_ARTIFACT_BYTES: u64 = 256 * 1024 * 1024;
use crate::version::USER_AGENT as UA;

/// A loader family the New Server dialog can create. Vanilla uses the original
/// Mojang download path and never enters this module's installer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerFlavor {
    #[default]
    Vanilla,
    Paper,
    Spigot,
    Bukkit,
    Purpur,
    Pufferfish,
    Leaf,
    Folia,
    Fabric,
    Quilt,
    Forge,
    NeoForge,
    Velocity,
    BungeeCord,
    SpongeVanilla,
    Pumpkin,
}

impl ServerFlavor {
    pub const ALL: [Self; 16] = [
        Self::Vanilla,
        Self::Paper,
        Self::Spigot,
        Self::Bukkit,
        Self::Purpur,
        Self::Pufferfish,
        Self::Leaf,
        Self::Folia,
        Self::Fabric,
        Self::Quilt,
        Self::Forge,
        Self::NeoForge,
        Self::Velocity,
        Self::BungeeCord,
        Self::SpongeVanilla,
        Self::Pumpkin,
    ];

    /// Stable id used by content packages and translations.
    pub fn id(self) -> &'static str {
        match self {
            Self::Vanilla => "vanilla",
            Self::Paper => "paper",
            Self::Spigot => "spigot",
            Self::Bukkit => "bukkit",
            Self::Purpur => "purpur",
            Self::Pufferfish => "pufferfish",
            Self::Leaf => "leaf",
            Self::Folia => "folia",
            Self::Fabric => "fabric",
            Self::Quilt => "quilt",
            Self::Forge => "forge",
            Self::NeoForge => "neoforge",
            Self::Velocity => "velocity",
            Self::BungeeCord => "bungee_cord",
            Self::SpongeVanilla => "spongevanilla",
            Self::Pumpkin => "pumpkin",
        }
    }

    pub fn label(self) -> &'static str {
        if let Some(text) = crate::content_packages::loader_label(self.id()) {
            return text;
        }
        match self {
            Self::Vanilla => "Vanilla",
            Self::Paper => "Paper",
            Self::Spigot => "Spigot",
            Self::Bukkit => "Bukkit",
            Self::Purpur => "Purpur",
            Self::Pufferfish => "Pufferfish",
            Self::Leaf => "Leaf",
            Self::Folia => "Folia",
            Self::Fabric => "Fabric",
            Self::Quilt => "Quilt",
            Self::Forge => "Forge",
            Self::NeoForge => "NeoForge",
            Self::Velocity => "Velocity (proxy)",
            Self::BungeeCord => "BungeeCord (proxy)",
            Self::SpongeVanilla => "SpongeVanilla",
            Self::Pumpkin => "Pumpkin",
        }
    }

    pub fn software(self) -> &'static str {
        match self {
            Self::Vanilla => minecraft::SOFTWARE_VANILLA,
            Self::Paper => minecraft::SOFTWARE_PAPER,
            Self::Spigot => minecraft::SOFTWARE_SPIGOT,
            Self::Bukkit => minecraft::SOFTWARE_BUKKIT,
            Self::Purpur => minecraft::SOFTWARE_PURPUR,
            Self::Pufferfish => minecraft::SOFTWARE_PUFFERFISH,
            Self::Leaf => minecraft::SOFTWARE_LEAF,
            Self::Folia => minecraft::SOFTWARE_FOLIA,
            Self::Fabric => minecraft::SOFTWARE_FABRIC,
            Self::Quilt => minecraft::SOFTWARE_QUILT,
            Self::Forge => minecraft::SOFTWARE_FORGE,
            Self::NeoForge => minecraft::SOFTWARE_NEOFORGE,
            Self::Velocity => minecraft::SOFTWARE_VELOCITY,
            Self::BungeeCord => minecraft::SOFTWARE_BUNGEECORD,
            Self::SpongeVanilla => minecraft::SOFTWARE_SPONGEVANILLA,
            Self::Pumpkin => minecraft::SOFTWARE_PUMPKIN,
        }
    }

    pub fn needs_loader(self) -> bool {
        matches!(
            self,
            Self::Fabric | Self::Quilt | Self::Forge | Self::NeoForge
        )
    }

    /// A loader that fits the same mod ecosystem when this one has no build
    /// for the chosen Minecraft version.
    pub fn alternative_loader(self) -> Option<Self> {
        match self {
            Self::Fabric => Some(Self::Quilt),
            Self::Quilt => Some(Self::Fabric),
            Self::Forge => Some(Self::NeoForge),
            Self::NeoForge => Some(Self::Forge),
            _ => None,
        }
    }

    pub fn from_software(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|flavor| flavor.software().eq_ignore_ascii_case(value.trim()))
    }

    pub fn is_paper(self) -> bool {
        self == Self::Paper
    }

    /// Paper-family forks have a direct server JAR and do not use a loader
    /// installer. Their source APIs are handled by `software`.
    pub fn is_direct_fork(self) -> bool {
        matches!(
            self,
            Self::Purpur
                | Self::Pufferfish
                | Self::Leaf
                | Self::Folia
                | Self::SpongeVanilla
                | Self::Pumpkin
        )
    }

    /// True for a standalone server binary that Crafthost starts without Java.
    pub fn is_native_binary(self) -> bool {
        self == Self::Pumpkin
    }

    pub fn is_proxy(self) -> bool {
        matches!(self, Self::Velocity | Self::BungeeCord)
    }

    /// Spigot and Bukkit are built locally with the official BuildTools.
    pub fn is_buildtools(self) -> bool {
        matches!(self, Self::Spigot | Self::Bukkit)
    }

    /// Sources whose picker must be intersected with a live source catalog:
    /// direct forks, Paper, BuildTools revisions, and the four loaders.
    pub fn needs_source_catalog(self) -> bool {
        self.is_direct_fork() || self == Self::Paper || self.is_buildtools() || self.needs_loader()
    }

    /// Creation uses a sibling staging folder for these flavors: either a
    /// direct fork/proxy download or a local BuildTools build.
    pub fn uses_staged_create(self) -> bool {
        self.is_direct_fork() || self.is_proxy() || self.is_buildtools()
    }

    /// Quilt, Forge and NeoForge all have Java installers. Fabric's official
    /// server launcher is a direct JAR and needs Java only when it starts.
    pub fn needs_java_installer(self) -> bool {
        matches!(
            self,
            Self::Quilt | Self::Forge | Self::NeoForge | Self::Spigot | Self::Bukkit
        )
    }

    pub fn description(self) -> &'static str {
        if let Some(text) = crate::content_packages::loader_description(self.id()) {
            return text;
        }
        match self {
            Self::Vanilla => "Official Mojang server. No mods or plugins.",
            Self::Paper => {
                "Paper server with plugin support, downloaded as the official Paper clip."
            }
            Self::Spigot => "Spigot, compiled locally with the official BuildTools. Requires Git and a matching JDK.",
            Self::Bukkit => "CraftBukkit, compiled locally with the official BuildTools. Requires Git and a matching JDK.",
            Self::Purpur => "Purpur, a Paper fork with extra configuration, from the official Purpur API.",
            Self::Pufferfish => "Pufferfish, a high-performance Paper fork, from the official Pufferfish build service.",
            Self::Leaf => "Leaf, a Paper fork focused on performance, from the official Leaf API.",
            Self::Folia => "Folia, Paper's region-threaded server, from the official PaperMC API.",
            Self::Fabric => "Fabric loader. The launcher downloads Minecraft on first start.",
            Self::Quilt => "Quilt loader, installed by the official Quilt installer.",
            Self::Forge => "Forge loader, installed by the official Forge installer.",
            Self::NeoForge => "NeoForge loader, installed by the official NeoForge installer.",
            Self::Velocity => "Velocity proxy. Creates velocity.toml, not a world or server.properties.",
            Self::BungeeCord => "BungeeCord proxy. Creates config.yml, not a world or server.properties.",
            Self::SpongeVanilla => "SpongeVanilla server with Sponge plugins in plugins/. Downloads the official Sponge JAR.",
            Self::Pumpkin => "Pumpkin, a fast standalone server binary. No Java needed; uses pumpkin.toml and plugins/ in .wasm format.",
        }
    }

    /// Stable proxy releases shown in the creation dialog. BungeeCord's CI
    /// publishes one current artifact, so it has a single labelled channel.
    pub fn proxy_versions(self) -> &'static [&'static str] {
        if let Some(list) = crate::content_packages::loader_proxy_versions(self.id()) {
            return list;
        }
        match self {
            // 3.5.0's Fill version exists but has no downloadable build.
            Self::Velocity => &["3.5.1", "3.4.0", "3.1.1"],
            Self::BungeeCord => &["latest"],
            _ => &[],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoaderKey {
    pub flavor: ServerFlavor,
    pub game: String,
}

/// One live loader build. `id` is what the installer expects; `label` is what
/// the dialog shows (Forge's id repeats the game version, so the label is just
/// the loader build).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoaderVersion {
    pub id: String,
    pub label: String,
    pub game: String,
}

#[derive(Clone, Debug, Default)]
pub struct LoaderCatalog {
    pub versions: Vec<LoaderVersion>,
    /// Fabric/Quilt installer version, used by Fabric's launcher URL and
    /// Quilt's Maven artifact.
    pub installer: String,
    pub installer_url: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sources {
    pub fabric: String,
    pub quilt: String,
    pub forge: String,
    pub neoforge: String,
}

impl Default for Sources {
    fn default() -> Self {
        Self {
            fabric: "https://meta.fabricmc.net/v2".to_string(),
            quilt: "https://meta.quiltmc.org/v3".to_string(),
            forge: "https://maven.minecraftforge.net".to_string(),
            neoforge: "https://maven.neoforged.net/releases".to_string(),
        }
    }
}

fn get_json<T: for<'de> Deserialize<'de>>(url: &str) -> Result<T> {
    let mut response = ureq::get(url)
        .config()
        .timeout_global(Some(HTTP_TIMEOUT))
        .timeout_connect(Some(HTTP_TIMEOUT))
        .build()
        .header("User-Agent", UA)
        .call()
        .with_context(|| {
            format!(
                "could not reach {url}; check your internet connection or firewall, then try again"
            )
        })?;
    response
        .body_mut()
        .read_json()
        .with_context(|| format!("unexpected metadata format from {url}; try again"))
}

fn get_json_optional<T: for<'de> Deserialize<'de>>(url: &str) -> Result<Option<T>> {
    let mut response = match ureq::get(url)
        .config()
        .timeout_global(Some(HTTP_TIMEOUT))
        .timeout_connect(Some(HTTP_TIMEOUT))
        .build()
        .header("User-Agent", UA)
        .call()
    {
        Ok(response) => response,
        // Quilt answers 404 when it publishes no loader for a game version.
        // That is a missing build, not a network failure.
        Err(ureq::Error::StatusCode(404)) => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                "could not reach {url}; check your internet connection or firewall, then try again"
            )
            })
        }
    };
    response
        .body_mut()
        .read_json()
        .map(Some)
        .with_context(|| format!("unexpected metadata format from {url}; try again"))
}

fn get_text(url: &str) -> Result<String> {
    let mut response = ureq::get(url)
        .config()
        .timeout_global(Some(HTTP_TIMEOUT))
        .timeout_connect(Some(HTTP_TIMEOUT))
        .build()
        .header("User-Agent", UA)
        .call()
        .with_context(|| {
            format!(
                "could not reach {url}; check your internet connection or firewall, then try again"
            )
        })?;
    response
        .body_mut()
        .read_to_string()
        .with_context(|| format!("unexpected metadata format from {url}; try again"))
}

#[derive(Deserialize)]
struct FabricLoaderEntry {
    loader: FabricLoaderPart,
}

#[derive(Deserialize)]
struct FabricLoaderPart {
    version: String,
    #[serde(default)]
    stable: bool,
}

#[derive(Deserialize)]
struct QuiltLoaderEntry {
    loader: QuiltLoaderPart,
}

#[derive(Deserialize)]
struct QuiltLoaderPart {
    version: String,
}

#[derive(Clone, Deserialize)]
struct InstallerEntry {
    version: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    stable: bool,
}

/// Fetches the loader builds for one exact Minecraft version and the matching
/// installer release. Every choice shown in the dialog comes from these live
/// official endpoints.
pub fn fetch_catalog(flavor: ServerFlavor, game: &str, sources: &Sources) -> Result<LoaderCatalog> {
    if game.trim().is_empty() {
        bail!("Choose a Minecraft version first.");
    }
    match flavor {
        ServerFlavor::Fabric => fetch_fabric(game, sources),
        ServerFlavor::Quilt => fetch_quilt(game, sources),
        ServerFlavor::Forge => fetch_forge(game, sources),
        ServerFlavor::NeoForge => fetch_neoforge(game, sources),
        ServerFlavor::Vanilla
        | ServerFlavor::Paper
        | ServerFlavor::Spigot
        | ServerFlavor::Bukkit
        | ServerFlavor::Purpur
        | ServerFlavor::Pufferfish
        | ServerFlavor::Leaf
        | ServerFlavor::Folia
        | ServerFlavor::Velocity
        | ServerFlavor::BungeeCord
        | ServerFlavor::SpongeVanilla
        | ServerFlavor::Pumpkin => bail!("{} has no loader catalog.", flavor.label()),
    }
}

#[derive(Deserialize)]
struct GameEntry {
    version: String,
    #[serde(default)]
    stable: bool,
}

/// Game versions the loader actually publishes metadata/artifacts for. The
/// New Server dialog intersects this with Mojang releases, so a loader picker
/// cannot offer a version whose installer metadata will be empty.
pub fn supported_games(flavor: ServerFlavor, sources: &Sources) -> Result<Vec<String>> {
    match flavor {
        ServerFlavor::Fabric => {
            let entries: Vec<GameEntry> = get_json(&format!(
                "{}/versions/game",
                sources.fabric.trim_end_matches('/')
            ))?;
            Ok(entries
                .into_iter()
                .filter(|entry| entry.stable && !entry.version.trim().is_empty())
                .map(|entry| entry.version)
                .collect())
        }
        ServerFlavor::Quilt => {
            let entries: Vec<GameEntry> = get_json(&format!(
                "{}/versions/game",
                sources.quilt.trim_end_matches('/')
            ))?;
            Ok(entries
                .into_iter()
                .filter(|entry| entry.stable && !entry.version.trim().is_empty())
                .map(|entry| entry.version)
                .collect())
        }
        ServerFlavor::Forge => {
            let xml = get_text(&format!(
                "{}/net/minecraftforge/forge/maven-metadata.xml",
                sources.forge.trim_end_matches('/')
            ))?;
            Ok(unique_games(
                maven_versions(&xml)
                    .into_iter()
                    .filter_map(|id| id.split_once('-').map(|(game, _)| game.to_string()))
                    .filter(|game| forge_has_installer(game)),
            ))
        }
        ServerFlavor::NeoForge => {
            let xml = get_text(&format!(
                "{}/net/neoforged/neoforge/maven-metadata.xml",
                sources.neoforge.trim_end_matches('/')
            ))?;
            Ok(unique_games(
                maven_versions(&xml)
                    .into_iter()
                    .filter_map(|id| neoforge_game(&id)),
            ))
        }
        _ => bail!("{} has no loader game catalog.", flavor.label()),
    }
}

fn unique_games(versions: impl Iterator<Item = String>) -> Vec<String> {
    let mut out = Vec::new();
    for version in versions {
        if !out.contains(&version) {
            out.push(version);
        }
    }
    out.sort_by_key(|version| std::cmp::Reverse(numeric_key(version)));
    out
}

/// Forge's Maven metadata also lists the very old 1.1-1.5.1 releases, but
/// those predate installer JARs. Selecting one would resolve to a 404; keep
/// them out of the game catalog.
fn forge_has_installer(game: &str) -> bool {
    numeric_key(game).as_slice() >= &[1, 5, 2][..]
}

fn stable_first<T>(entries: &mut [T], stable: impl Fn(&T) -> bool) {
    entries.sort_by_key(|entry| !stable(entry));
}

fn fetch_fabric(game: &str, sources: &Sources) -> Result<LoaderCatalog> {
    let base = sources.fabric.trim_end_matches('/');
    let Some(loaders): Option<Vec<FabricLoaderEntry>> =
        get_json_optional(&format!("{base}/versions/loader/{}", percent_encode(game)))?
    else {
        return Ok(LoaderCatalog::default());
    };
    let installers: Vec<InstallerEntry> = get_json(&format!("{base}/versions/installer"))?;
    let Some(installer) = installers
        .iter()
        .find(|installer| installer.stable)
        .or_else(|| installers.first())
        .cloned()
    else {
        bail!("Fabric did not publish an installer version.");
    };
    let mut entries: Vec<FabricLoaderEntry> = loaders
        .into_iter()
        .filter(|entry| !entry.loader.version.trim().is_empty())
        .collect();
    stable_first(&mut entries, |entry| entry.loader.stable);
    Ok(LoaderCatalog {
        versions: entries
            .into_iter()
            .take(100)
            .map(|entry| LoaderVersion {
                id: entry.loader.version.clone(),
                label: entry.loader.version,
                game: game.to_string(),
            })
            .collect(),
        installer: installer.version,
        installer_url: installer.url,
    })
}

fn fetch_quilt(game: &str, sources: &Sources) -> Result<LoaderCatalog> {
    let base = sources.quilt.trim_end_matches('/');
    let Some(loaders): Option<Vec<QuiltLoaderEntry>> =
        get_json_optional(&format!("{base}/versions/loader/{}", percent_encode(game)))?
    else {
        return Ok(LoaderCatalog::default());
    };
    if loaders.is_empty() {
        return Ok(LoaderCatalog::default());
    }
    let installers: Vec<InstallerEntry> = get_json(&format!("{base}/versions/installer"))?;
    let Some(installer) = installers
        .iter()
        .find(|installer| installer.stable)
        .or_else(|| installers.first())
        .cloned()
    else {
        bail!("Quilt did not publish an installer version.");
    };
    let mut versions: Vec<QuiltLoaderEntry> = loaders
        .into_iter()
        .filter(|entry| !entry.loader.version.trim().is_empty())
        .collect();
    sort_quilt_versions(&mut versions);
    Ok(LoaderCatalog {
        versions: versions
            .into_iter()
            .take(100)
            .map(|entry| LoaderVersion {
                id: entry.loader.version.clone(),
                label: entry.loader.version,
                game: game.to_string(),
            })
            .collect(),
        installer: installer.version,
        installer_url: installer.url,
    })
}

/// Quilt's metadata does not mark stable builds, and it can list a beta before
/// the newest release. Prefer stable-looking versions and the newest build
/// within each group so the automatic pick is a usable release.
fn sort_quilt_versions(versions: &mut [QuiltLoaderEntry]) {
    versions.sort_by(|a, b| {
        is_prerelease(&a.loader.version)
            .cmp(&is_prerelease(&b.loader.version))
            .then_with(|| numeric_key(&b.loader.version).cmp(&numeric_key(&a.loader.version)))
    });
}

/// A plain explanation with an alternative when a loader has no build for the
/// chosen Minecraft version.
pub fn missing_build_detail(flavor: ServerFlavor, game: &str) -> String {
    match flavor.alternative_loader() {
        Some(alternative) => format!(
            "{} has no build for Minecraft {game}. Use {} for this version, or choose another Minecraft version that {} supports.",
            flavor.label(),
            alternative.label(),
            flavor.label()
        ),
        None => format!(
            "{} has no build for Minecraft {game}. Choose another Minecraft version.",
            flavor.label()
        ),
    }
}

fn maven_versions(xml: &str) -> Vec<String> {
    // Maven metadata contains one <version> element per artifact. Parsing the
    // small, fixed XML with string slicing avoids a new XML dependency; entity
    // references do not occur inside published version identifiers.
    xml.split("<version>")
        .skip(1)
        .filter_map(|rest| rest.split("</version>").next())
        .map(str::trim)
        .filter(|version| !version.is_empty())
        .map(str::to_string)
        .collect()
}

fn numeric_key(value: &str) -> Vec<u64> {
    value
        .split(|ch: char| !ch.is_ascii_digit())
        .filter_map(|part| (!part.is_empty()).then(|| part.parse().ok()).flatten())
        .collect()
}

fn is_prerelease(version: &str) -> bool {
    let lower = version.to_ascii_lowercase();
    ["alpha", "beta", "snapshot", " pre", "-rc", ".rc"]
        .iter()
        .any(|needle| lower.contains(needle))
}

fn loader_version(id: String, label: String, game: &str) -> LoaderVersion {
    LoaderVersion {
        id,
        label,
        game: game.to_string(),
    }
}

/// Java release needed by the selected Minecraft version (and therefore by
/// its loader installer). Installers may run on an older JVM, but the server
/// they install will not; refusing early keeps the dialog honest instead of
/// downloading an installer that can only fail later.
///
/// Sources for the bands:
/// - 1.20.5 release notes: "The game now requires Java 21"
///   <https://www.minecraft.net/en-us/article/minecraft-java-edition-1-20-5>.
/// - Paper's requirements table: Java 17 for 1.17-1.19, Java 21 for
///   1.20-1.21.11, Java 25 for 26.1+
///   <https://docs.papermc.io/paper/getting-started>.
/// - Legacy Forge's 1.12.x docs require JDK 8
///   <https://docs.minecraftforge.net/en/1.12.x/gettingstarted>; Spigot
///   BuildTools lists Java 8 below 1.17
///   <https://www.spigotmc.org/wiki/buildtools>.
/// - Mojang's per-version `javaVersion` metadata (the version manifest links
///   each version JSON) supplies the 26.x Java 25 requirement.
///
/// 1.17's Vanilla minimum is Java 16, but Crafthost intentionally uses the
/// maintained Java 17 LTS instead of an obsolete 16. The jar's own class-file
/// metadata can still raise the requirement above this game-based minimum.
pub fn required_java_for_game(game: &str) -> u32 {
    let parts = numeric_key(game);
    match parts.as_slice() {
        // Minecraft's 26.x version scheme runs on Java 25 (class-file 69).
        [major, ..] if *major >= 26 => 25,
        // 1.20.5 was the first release compiled for Java 21.
        [1, minor, patch, ..] if (*minor, *patch) >= (20, 5) => 21,
        [1, minor, ..] if *minor >= 21 => 21,
        // Legacy Forge and old Minecraft versions require Java 8. Newer
        // release lines are handled above.
        [1, minor, ..] if *minor <= 16 => 8,
        // Forge's supported 1.17+ installers and all current loaders need 17.
        _ => 17,
    }
}

/// Forge 1.17 and newer publish the run-script/args-file layout Crafthost
/// launches. Older Forge installers produce only a legacy universal jar,
/// which is intentionally not offered rather than failing after the install.
pub fn supports_forge_args(game: &str) -> bool {
    forge_args_layout(game)
}

fn forge_args_layout(game: &str) -> bool {
    let parts = numeric_key(game);
    match parts.as_slice() {
        [1, minor, ..] => *minor >= 17,
        [major, ..] => *major >= 26,
        _ => false,
    }
}

pub fn forge_uses_legacy_installer(flavor: ServerFlavor, game: &str) -> bool {
    flavor == ServerFlavor::Forge && !forge_args_layout(game)
}

/// Some installers are tied to one exact Java release instead of "at least".
/// Legacy Forge and old BuildTools only run on Java 8; a newer runtime is
/// therefore too new, not a silent fallback.
pub fn loader_java_exact(flavor: ServerFlavor, game: &str) -> bool {
    forge_uses_legacy_installer(flavor, game)
        || (flavor.is_buildtools() && required_java_for_game(game) == 8)
}

/// The Java major Crafthost must install for a loader installer. Legacy Forge
/// and old BuildTools get exactly Java 8; all other loaders use the game's
/// required release or newer.
pub fn loader_java_major(flavor: ServerFlavor, game: &str) -> u32 {
    if loader_java_exact(flavor, game) {
        8
    } else {
        required_java_for_game(game)
    }
}

/// Whether a detected Java major can run the loader installer for this game.
pub fn loader_java_matches(flavor: ServerFlavor, game: &str, major: u32) -> bool {
    let required = loader_java_major(flavor, game);
    if loader_java_exact(flavor, game) {
        major == required
    } else {
        major >= required
    }
}

/// Pre-1.17 installers do not understand --installServer; they write the
/// universal jar into their current directory instead of a target argument.
pub fn forge_installer_args(legacy: bool, staging: &Path) -> Vec<String> {
    if legacy {
        vec!["--installServer".to_string()]
    } else {
        vec![
            "--installServer".to_string(),
            staging.to_string_lossy().to_string(),
        ]
    }
}

fn fetch_forge(game: &str, sources: &Sources) -> Result<LoaderCatalog> {
    let base = sources.forge.trim_end_matches('/');
    let xml = get_text(&format!(
        "{base}/net/minecraftforge/forge/maven-metadata.xml"
    ))?;
    let mut versions: Vec<(LoaderVersion, bool)> = maven_versions(&xml)
        .into_iter()
        .filter_map(|id| {
            let (game_part, loader) = id.split_once('-')?;
            if game_part != game || loader.is_empty() {
                return None;
            }
            let stable = !is_prerelease(loader);
            Some((
                loader_version(id.clone(), loader.to_string(), game_part),
                stable,
            ))
        })
        .collect();
    versions.sort_by(|(a, a_stable), (b, b_stable)| {
        b_stable
            .cmp(a_stable)
            .then_with(|| numeric_key(&b.id).cmp(&numeric_key(&a.id)))
    });
    Ok(LoaderCatalog {
        versions: versions
            .into_iter()
            .take(100)
            .map(|(version, _)| version)
            .collect(),
        installer: String::new(),
        installer_url: String::new(),
    })
}

/// NeoForge's artifact version is the Minecraft version with special mapping:
/// 21.1.219 -> 1.21.1, 21.0.x -> 1.21, 26.3.0.119 -> 26.3. Early NeoForge
/// builds use a Forge-style 1.20.1-47.x prefix and are handled directly.
pub fn neoforge_game(version: &str) -> Option<String> {
    let base = version.split(['-', '+']).next()?.trim();
    if base.is_empty() {
        return None;
    }
    if base.starts_with("1.") {
        return Some(base.to_string());
    }
    let parts: Vec<&str> = base.split('.').collect();
    if parts.len() < 2 {
        return None;
    }
    let major: u32 = parts[0].parse().ok()?;
    let minor: &str = parts[1];
    if major >= 26 {
        return Some(format!("{major}.{minor}"));
    }
    if minor == "0" {
        Some(format!("1.{major}"))
    } else {
        Some(format!("1.{major}.{minor}"))
    }
}

fn fetch_neoforge(game: &str, sources: &Sources) -> Result<LoaderCatalog> {
    let base = sources.neoforge.trim_end_matches('/');
    let xml = get_text(&format!("{base}/net/neoforged/neoforge/maven-metadata.xml"))?;
    let mut versions: Vec<(LoaderVersion, bool)> = maven_versions(&xml)
        .into_iter()
        .filter_map(|id| {
            let game_part = neoforge_game(&id)?;
            if game_part != game {
                return None;
            }
            let stable = !is_prerelease(&id);
            Some((loader_version(id.clone(), id, &game_part), stable))
        })
        .collect();
    versions.sort_by(|(a, a_stable), (b, b_stable)| {
        b_stable
            .cmp(a_stable)
            .then_with(|| numeric_key(&b.id).cmp(&numeric_key(&a.id)))
    });
    // If a game version only has prerelease builds, offer those rather than a
    // dead end.
    let has_stable = versions.iter().any(|(_, stable)| *stable);
    if !has_stable {
        for (_, stable) in &mut versions {
            *stable = true;
        }
        versions.sort_by_key(|(version, _)| std::cmp::Reverse(numeric_key(&version.id)));
    }
    Ok(LoaderCatalog {
        versions: versions
            .into_iter()
            .take(100)
            .map(|(version, _)| version)
            .collect(),
        installer: String::new(),
        installer_url: String::new(),
    })
}

pub fn installer_url(
    flavor: ServerFlavor,
    sources: &Sources,
    game: &str,
    loader: &str,
    catalog: &LoaderCatalog,
) -> Result<String> {
    let fabric = sources.fabric.trim_end_matches('/');
    let forge = sources.forge.trim_end_matches('/');
    let neoforge = sources.neoforge.trim_end_matches('/');
    match flavor {
        ServerFlavor::Fabric => {
            if catalog.installer.trim().is_empty() {
                bail!("Fabric's installer version is missing.");
            }
            Ok(format!(
                "{fabric}/versions/loader/{}/{}/{}/server/jar",
                percent_encode(game),
                percent_encode(loader),
                percent_encode(&catalog.installer)
            ))
        }
        ServerFlavor::Quilt => {
            if catalog.installer_url.trim().is_empty() {
                bail!("Quilt's installer download URL is missing.");
            }
            Ok(catalog.installer_url.clone())
        }
        ServerFlavor::Forge => Ok(format!(
            "{forge}/net/minecraftforge/forge/{}/forge-{}-installer.jar",
            percent_encode(loader),
            percent_encode(loader)
        )),
        ServerFlavor::NeoForge => Ok(format!(
            "{neoforge}/net/neoforged/neoforge/{}/neoforge-{}-installer.jar",
            percent_encode(loader),
            percent_encode(loader)
        )),
        ServerFlavor::Vanilla
        | ServerFlavor::Paper
        | ServerFlavor::Spigot
        | ServerFlavor::Bukkit
        | ServerFlavor::Purpur
        | ServerFlavor::Pufferfish
        | ServerFlavor::Leaf
        | ServerFlavor::Folia
        | ServerFlavor::Velocity
        | ServerFlavor::BungeeCord
        | ServerFlavor::SpongeVanilla
        | ServerFlavor::Pumpkin => bail!("{} has no loader installer.", flavor.label()),
    }
}

pub struct CreatePlan {
    pub flavor: ServerFlavor,
    pub game: String,
    pub loader: String,
    pub installer_url: String,
    pub target: PathBuf,
    pub config: ServerConfig,
    pub java: Option<String>,
    /// Set by the New Server dialog's Cancel action. Every stage checks it;
    /// `Prepared` removes the staging folder when cancellation returns early.
    pub cancel: Arc<AtomicBool>,
}

#[allow(clippy::too_many_arguments)]
pub fn create_plan(
    flavor: ServerFlavor,
    game: &str,
    loader: &str,
    catalog: &LoaderCatalog,
    sources: &Sources,
    target: PathBuf,
    mut config: ServerConfig,
    java: Option<String>,
    cancel: Arc<AtomicBool>,
) -> Result<CreatePlan> {
    if !flavor.needs_loader() {
        bail!("Vanilla is created by the normal server download path.");
    }
    if game.trim().is_empty() {
        bail!("Choose a Minecraft version first.");
    }
    if !catalog.versions.iter().any(|version| version.id == loader) {
        bail!(
            "The chosen {} build is not in the live version list.",
            flavor.label()
        );
    }
    let installer_url = installer_url(flavor, sources, game, loader, catalog)?;
    config.dir = target.clone();
    config.version = game.to_string();
    config.software = flavor.software().to_string();
    config.jar.clear();
    config.launch_args.clear();
    Ok(CreatePlan {
        flavor,
        game: game.to_string(),
        loader: loader.to_string(),
        installer_url,
        target,
        config,
        java,
        cancel,
    })
}

/// A staging folder that is removed on any error unless `commit` succeeds.
pub struct Prepared {
    staging: PathBuf,
    config: ServerConfig,
    committed: bool,
}

impl Prepared {
    pub fn path(&self) -> &Path {
        &self.staging
    }

    /// The jar and launch arguments the installer produced. A switch copies
    /// these into the existing server folder instead of committing the staging
    /// folder as a new server.
    pub fn prepared_config(&self) -> &ServerConfig {
        &self.config
    }

    /// Renames the completely prepared folder into place. The destination must
    /// be absent or an existing empty directory; nothing is registered in the
    /// server list before this returns.
    pub fn commit(mut self) -> Result<ServerConfig> {
        let target = self.config.dir.clone();
        if target.exists() {
            if !target.is_dir() {
                bail!("The server folder is not a directory.");
            }
            if fs::read_dir(&target)
                .with_context(|| format!("could not read {}", target.display()))?
                .next()
                .is_some()
            {
                bail!("The server folder is no longer empty.");
            }
            fs::remove_dir(&target)
                .with_context(|| format!("could not replace {}", target.display()))?;
        }
        fs::rename(&self.staging, &target).with_context(|| {
            format!(
                "could not move the prepared server into {}",
                target.display()
            )
        })?;
        self.committed = true;
        Ok(self.config.clone())
    }
}

impl Drop for Prepared {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::remove_dir_all(&self.staging);
        }
    }
}

#[derive(Clone, Debug)]
pub struct InstallerCall {
    pub java: String,
    pub installer: PathBuf,
    pub args: Vec<String>,
    pub dir: PathBuf,
    pub flavor: ServerFlavor,
    pub cancel: Arc<AtomicBool>,
}

pub type InstallerRunner = Arc<dyn Fn(&InstallerCall) -> Result<(), String> + Send + Sync>;

/// A downloaded helper file (installer or log) kept beside the staging folder.
/// It must not live inside the install target: the official Forge installer
/// expects an empty target directory, and the Quilt installer moves everything
/// from its own install output back into the server folder.
struct TempFile {
    path: PathBuf,
}

impl TempFile {
    fn new(path: PathBuf) -> Self {
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn temp_installer_path(prepared: &Prepared, id: &str) -> PathBuf {
    prepared
        .staging
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .join(format!(".crafthost-installer-{id}.jar"))
}

/// Runs the official installer with the selected Java. Output is written to a
/// temporary log, and a stalled installer is killed at a hard deadline instead
/// of holding the creation job forever.
/// The Quilt installer writes its nested `server/` output relative to the
/// working directory, so it must run in the staging target. Forge and NeoForge
/// receive the target as an argument and write their own `<installer>.log`
/// beside the working directory; run them from the installer's external folder
/// so that log never lands in the server.
fn installer_working_dir(call: &InstallerCall) -> &Path {
    match call.flavor {
        // Legacy Forge installers write their universal JAR and libraries into
        // the current directory; modern installers take the target as an
        // argument, so their log must be kept outside the server folder.
        ServerFlavor::Forge if call.args.as_slice() == ["--installServer"] => &call.dir,
        ServerFlavor::Forge | ServerFlavor::NeoForge => call
            .installer
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(&call.dir),
        _ => &call.dir,
    }
}

pub fn run_installer(call: &InstallerCall) -> Result<(), String> {
    let log_path = call.installer.with_file_name(format!(
        "{}.crafthost.log",
        call.installer
            .file_name()
            .map(|name| name.to_string_lossy())
            .unwrap_or_else(|| std::borrow::Cow::Borrowed("installer.jar"))
    ));
    let log = fs::File::create(&log_path)
        .map_err(|error| format!("could not create the installer log: {error}"))?;
    let _log_guard = TempFile::new(log_path.clone());
    let installer_log = call.installer.with_file_name(format!(
        "{}.log",
        call.installer
            .file_name()
            .map(|name| name.to_string_lossy())
            .unwrap_or_else(|| std::borrow::Cow::Borrowed("installer.jar"))
    ));
    let _installer_log_guard = TempFile::new(installer_log);
    let errors = log
        .try_clone()
        .map_err(|error| format!("could not create the installer log: {error}"))?;
    let working_dir = installer_working_dir(call);
    let mut command = minecraft::command(&call.java);
    // Java's default temp folder is /tmp on Android, which no app can write.
    // Keep installer temp files inside the staging folder so the installer
    // works on every platform and they are removed with the staging folder.
    let installer_tmp = call.dir.join(".crafthost-tmp");
    if let Err(error) = fs::create_dir_all(&installer_tmp) {
        return Err(format!(
            "could not create the installer temp folder: {error}"
        ));
    }
    command
        .arg(format!("-Djava.io.tmpdir={}", installer_tmp.display()))
        .arg("-jar")
        .arg(&call.installer)
        .args(&call.args)
        .current_dir(working_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(errors));
    let mut child = command
        .spawn()
        .map_err(|error| format!("could not start Java for the installer: {error}"))?;
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if call.cancel.load(Ordering::SeqCst) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "the {} installer was cancelled; the staging folder was removed",
                    call.flavor.label()
                ));
            }
            Ok(None) if started.elapsed() > INSTALLER_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                let tail = read_log_tail(&log_path);
                return Err(format!(
                    "the {} installer timed out after 15 minutes{tail}",
                    call.flavor.label()
                ));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(200)),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("could not wait for the installer: {error}"));
            }
        }
    };
    if status.success() {
        Ok(())
    } else {
        let tail = read_log_tail(&log_path);
        Err(format!(
            "the {} installer exited with {status}{tail}. Check your internet connection or firewall, then try again or choose another loader build/version.",
            call.flavor.label()
        ))
    }
}

fn read_log_tail(path: &Path) -> String {
    let Ok(bytes) = fs::read(path) else {
        return String::new();
    };
    let start = bytes.len().saturating_sub(4000);
    let text = String::from_utf8_lossy(&bytes[start..]);
    let text = text.trim();
    if text.is_empty() {
        String::new()
    } else {
        format!(":\n{text}")
    }
}

fn ensure_not_cancelled(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::SeqCst) {
        bail!("Loader creation was cancelled; the staging folder was removed.");
    }
    Ok(())
}

pub fn prepare(
    plan: &CreatePlan,
    runner: &InstallerRunner,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<Prepared> {
    ensure_not_cancelled(&plan.cancel)?;
    if plan.target.exists() {
        if !plan.target.is_dir() {
            bail!("The server folder is not a directory.");
        }
        if fs::read_dir(&plan.target)
            .with_context(|| format!("could not read {}", plan.target.display()))?
            .next()
            .is_some()
        {
            bail!("The server folder is no longer empty.");
        }
    }
    let parent = plan
        .target
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)
        .map_err(|error| anyhow::anyhow!(crate::platform::write_error(parent, &error)))?;
    let staging = parent.join(format!(".crafthost-create-{}", plan.config.id));
    if staging.exists() {
        fs::remove_dir_all(&staging)
            .with_context(|| format!("could not clear stale staging {}", staging.display()))?;
    }
    fs::create_dir(&staging)
        .map_err(|error| anyhow::anyhow!(crate::platform::write_error(&staging, &error)))?;
    let mut prepared = Prepared {
        staging: staging.clone(),
        config: plan.config.clone(),
        committed: false,
    };

    progress(
        0.03,
        &format!("Preparing the {} server folder", plan.flavor.label()),
    );
    match plan.flavor {
        ServerFlavor::Fabric => install_fabric(plan, &mut prepared, progress)?,
        ServerFlavor::Quilt => install_quilt(plan, runner, &mut prepared, progress)?,
        ServerFlavor::Forge | ServerFlavor::NeoForge => {
            install_forge_family(plan, runner, &mut prepared, progress)?
        }
        ServerFlavor::Vanilla
        | ServerFlavor::Paper
        | ServerFlavor::Spigot
        | ServerFlavor::Bukkit
        | ServerFlavor::Purpur
        | ServerFlavor::Pufferfish
        | ServerFlavor::Leaf
        | ServerFlavor::Folia
        | ServerFlavor::Velocity
        | ServerFlavor::BungeeCord
        | ServerFlavor::SpongeVanilla
        | ServerFlavor::Pumpkin => bail!(
            "{} is created by the normal server download path.",
            plan.flavor.label()
        ),
    }
    ensure_not_cancelled(&plan.cancel)?;
    progress(0.94, "Finalizing the server folder");
    Ok(prepared)
}

fn download_artifact(
    url: &str,
    path: &Path,
    cancel: &AtomicBool,
    start: f32,
    end: f32,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<()> {
    ensure_not_cancelled(cancel)?;
    minecraft::download_to_limited_cancellable(
        url,
        path,
        Some(MAX_ARTIFACT_BYTES),
        cancel,
        &mut |fraction, note| progress(start + (end - start) * fraction, note),
    )
    .context(
        "loader artifact download failed; check your internet connection or firewall and free disk space, then try again",
    )?;
    ensure_not_cancelled(cancel)?;
    progress(end, "Verifying the downloaded archive");
    minecraft::validate_server_jar(path).context(
        "the loader download is not a valid JAR; check your internet connection and free disk space, then try again",
    )?;
    Ok(())
}

fn install_fabric(
    plan: &CreatePlan,
    prepared: &mut Prepared,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<()> {
    if plan.config.id.is_empty() {
        bail!("The server identifier is missing.");
    }
    let jar = prepared.staging.join("fabric-server-launch.jar");
    progress(0.08, "Downloading the official Fabric server launcher");
    download_artifact(
        &plan.installer_url,
        &jar,
        &plan.cancel,
        0.08,
        0.82,
        progress,
    )?;
    verify_fabric_launcher(&jar, &plan.game, &plan.loader)?;
    prepared.config.jar = "fabric-server-launch.jar".to_string();
    prepared.config.launch_args.clear();
    Ok(())
}

fn verify_fabric_launcher(jar: &Path, game: &str, loader: &str) -> Result<()> {
    let file = fs::File::open(jar)?;
    let mut archive = zip::ZipArchive::new(file).context("Fabric launcher is not a ZIP archive")?;
    let mut properties = String::new();
    match archive.by_name("install.properties") {
        Ok(mut entry) => {
            entry.read_to_string(&mut properties)?;
        }
        Err(_) => return Ok(()),
    }
    let mut found_game = false;
    let mut found_loader = false;
    for line in properties.lines() {
        if let Some(value) = line.strip_prefix("game-version=") {
            found_game = true;
            if value.trim() != game {
                bail!("Fabric's launcher is for Minecraft {value}, not {game}.");
            }
        }
        if let Some(value) = line.strip_prefix("fabric-loader-version=") {
            found_loader = true;
            if value.trim() != loader {
                bail!("Fabric's launcher is for loader {value}, not {loader}.");
            }
        }
    }
    if found_game && found_loader {
        Ok(())
    } else {
        bail!("Fabric's launcher does not identify its Minecraft and loader versions.")
    }
}

fn install_quilt(
    plan: &CreatePlan,
    runner: &InstallerRunner,
    prepared: &mut Prepared,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<()> {
    let java = plan
        .java
        .clone()
        .ok_or_else(|| anyhow!("The Quilt installer needs Java."))?;
    let installer = TempFile::new(temp_installer_path(prepared, &plan.config.id));
    progress(0.08, "Downloading the official Quilt installer");
    download_artifact(
        &plan.installer_url,
        installer.path(),
        &plan.cancel,
        0.08,
        0.40,
        progress,
    )?;
    progress(
        0.45,
        "Running the official Quilt installer (downloads Minecraft and libraries)",
    );
    runner(&InstallerCall {
        java,
        installer: installer.path().to_path_buf(),
        args: vec![
            "install".to_string(),
            "server".to_string(),
            plan.game.clone(),
            plan.loader.clone(),
            "--download-server".to_string(),
        ],
        dir: prepared.staging.clone(),
        flavor: plan.flavor,
        cancel: plan.cancel.clone(),
    })
    .map_err(|error| anyhow!("{error}"))?;
    ensure_not_cancelled(&plan.cancel)?;
    promote_quilt_output(&prepared.staging)?;
    let jar = find_named(&prepared.staging, "quilt-server-launch.jar")
        .ok_or_else(|| anyhow!("The Quilt installer did not produce quilt-server-launch.jar."))?;
    minecraft::validate_generated_launcher(&jar).context("Quilt's launcher is not a valid JAR")?;
    let relative = relative_path(&prepared.staging, &jar)?;
    prepared.config.jar = relative;
    prepared.config.launch_args.clear();
    progress(0.88, "Quilt server launcher ready");
    Ok(())
}

fn promote_quilt_output(staging: &Path) -> Result<()> {
    let nested = staging.join("server");
    if !nested.is_dir() {
        return Ok(());
    }
    for entry in
        fs::read_dir(&nested).with_context(|| format!("could not read {}", nested.display()))?
    {
        let entry = entry?;
        let destination = staging.join(entry.file_name());
        if destination.exists() {
            bail!(
                "The Quilt installer produced a conflicting file: {}",
                destination.display()
            );
        }
        fs::rename(entry.path(), &destination).with_context(|| {
            format!(
                "could not move the Quilt output {} into place",
                entry.path().display()
            )
        })?;
    }
    fs::remove_dir(&nested).context("could not remove Quilt's nested server folder")?;
    Ok(())
}

/// Finds a Forge/NeoForge generated launch args file in an existing folder.
/// Used by Pro's "choose existing folder" so a loader server is not reduced to
/// a made-up `-jar` command.
pub fn find_launch_args(root: &Path) -> Option<PathBuf> {
    let platform = if cfg!(windows) {
        "win_args.txt"
    } else {
        "unix_args.txt"
    };
    find_named(&root.join("libraries"), platform)
}

fn find_named(root: &Path, name: &str) -> Option<PathBuf> {
    let mut pending = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = pending.pop() {
        if depth > 12 {
            continue;
        }
        let entries = fs::read_dir(&dir).ok()?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push((path, depth + 1));
            } else if path.file_name().and_then(|value| value.to_str()) == Some(name) {
                return Some(path);
            }
        }
    }
    None
}

fn relative_path(root: &Path, path: &Path) -> Result<String> {
    let relative = path
        .strip_prefix(root)
        .with_context(|| format!("{} is outside the server folder", path.display()))?;
    Ok(relative.to_string_lossy().replace('\\', "/"))
}

fn install_forge_family(
    plan: &CreatePlan,
    runner: &InstallerRunner,
    prepared: &mut Prepared,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<()> {
    let java = plan
        .java
        .clone()
        .ok_or_else(|| anyhow!("The {} installer needs Java.", plan.flavor.label()))?;
    let installer = TempFile::new(temp_installer_path(prepared, &plan.config.id));
    progress(
        0.08,
        &format!("Downloading the official {} installer", plan.flavor.label()),
    );
    download_artifact(
        &plan.installer_url,
        installer.path(),
        &plan.cancel,
        0.08,
        0.42,
        progress,
    )?;
    let legacy = forge_uses_legacy_installer(plan.flavor, &plan.game);
    progress(
        0.46,
        &format!(
            "Running the official {} installer (downloads libraries)",
            plan.flavor.label()
        ),
    );
    runner(&InstallerCall {
        java,
        installer: installer.path().to_path_buf(),
        args: forge_installer_args(legacy, &prepared.staging),
        dir: prepared.staging.clone(),
        flavor: plan.flavor,
        cancel: plan.cancel.clone(),
    })
    .map_err(|error| anyhow!("{error}"))?;
    ensure_not_cancelled(&plan.cancel)?;
    let libraries = prepared.staging.join("libraries");
    if !libraries.is_dir() {
        bail!(
            "The {} installer did not create the libraries folder.",
            plan.flavor.label()
        );
    }
    if legacy {
        let jar = find_legacy_forge_jar(&prepared.staging, &plan.game).ok_or_else(|| {
            anyhow!("The legacy Forge installer finished without a launchable forge-*.jar.")
        })?;
        minecraft::validate_server_jar(&jar).context("Legacy Forge produced an invalid JAR")?;
        prepared.config.jar = relative_path(&prepared.staging, &jar)?;
        prepared.config.launch_args.clear();
        progress(0.88, "Legacy Forge jar and libraries ready");
        return Ok(());
    }
    let args = find_forge_args(&prepared.staging, plan.flavor, &plan.loader).ok_or_else(|| {
        anyhow!(
            "The {} installer finished without a launch args file.",
            plan.flavor.label()
        )
    })?;
    if fs::metadata(&args).map(|meta| meta.len()).unwrap_or(0) == 0 {
        bail!(
            "The {} installer produced an empty launch args file.",
            plan.flavor.label()
        );
    }
    prepared.config.jar.clear();
    prepared.config.launch_args = relative_path(&prepared.staging, &args)?;
    progress(0.88, "Loader libraries and launch arguments ready");
    Ok(())
}

/// Legacy Forge installers leave the runnable jar in the install directory
/// (for 1.12 and older usually a `-universal.jar`). Prefer an exact
/// `forge-<game>-...` match and never pick the downloaded installer.
fn find_legacy_forge_jar(root: &Path, game: &str) -> Option<PathBuf> {
    let prefix = format!("forge-{game}-");
    let mut candidates = Vec::new();
    for entry in fs::read_dir(root).ok()?.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !name.starts_with(&prefix) || !name.ends_with(".jar") || name.contains("installer") {
            continue;
        }
        candidates.push(path);
    }
    candidates.sort_by_key(|path| {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        !name.contains("universal")
    });
    candidates.into_iter().next()
}

fn find_forge_args(root: &Path, flavor: ServerFlavor, loader: &str) -> Option<PathBuf> {
    let platform = if cfg!(windows) {
        "win_args.txt"
    } else {
        "unix_args.txt"
    };
    let known = match flavor {
        ServerFlavor::Forge => root
            .join("libraries/net/minecraftforge/forge")
            .join(loader)
            .join(platform),
        ServerFlavor::NeoForge => root
            .join("libraries/net/neoforged/neoforge")
            .join(loader)
            .join(platform),
        _ => return None,
    };
    if known.is_file() {
        return Some(known);
    }
    if let Some(found) = find_named(&root.join("libraries"), platform) {
        return Some(found);
    }
    for script in ["run.bat", "run.sh"] {
        let Ok(text) = fs::read_to_string(root.join(script)) else {
            continue;
        };
        for token in text.split_whitespace() {
            let token = token.trim_matches('"').trim_matches('\'');
            let Some(rest) = token.strip_prefix('@') else {
                continue;
            };
            if !rest.ends_with("args.txt") {
                continue;
            }
            let path = root.join(rest.replace('/', std::path::MAIN_SEPARATOR_STR));
            if path.is_file() {
                return Some(path);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    #[test]
    fn required_java_tracks_the_game_version() {
        assert_eq!(required_java_for_game("1.16.5"), 8);
        assert_eq!(required_java_for_game("1.12.2"), 8);
        assert_eq!(required_java_for_game("1.20.1"), 17);
        assert_eq!(required_java_for_game("1.20.4"), 17);
        assert_eq!(required_java_for_game("1.20.5"), 21);
        assert_eq!(required_java_for_game("1.21.4"), 21);
        assert_eq!(required_java_for_game("1.21"), 21);
        assert_eq!(required_java_for_game("26.3"), 25);
        assert_eq!(required_java_for_game("26.3.0"), 25);
    }

    #[test]
    fn loader_java_rules_reject_too_old_and_too_new_runtimes() {
        // Legacy Forge and old BuildTools are tied to exactly Java 8.
        assert!(loader_java_exact(ServerFlavor::Forge, "1.12.2"));
        assert_eq!(loader_java_major(ServerFlavor::Forge, "1.12.2"), 8);
        assert!(loader_java_matches(ServerFlavor::Forge, "1.12.2", 8));
        assert!(!loader_java_matches(ServerFlavor::Forge, "1.12.2", 17));
        assert!(!loader_java_matches(ServerFlavor::Forge, "1.12.2", 21));
        assert!(loader_java_exact(ServerFlavor::Spigot, "1.16.5"));
        assert!(!loader_java_matches(ServerFlavor::Spigot, "1.16.5", 17));

        // Modern loaders accept the required release or newer, but not older.
        assert!(!loader_java_exact(ServerFlavor::Quilt, "1.21.4"));
        assert_eq!(loader_java_major(ServerFlavor::Quilt, "1.21.4"), 21);
        assert!(!loader_java_matches(ServerFlavor::Quilt, "1.21.4", 17));
        assert!(loader_java_matches(ServerFlavor::Quilt, "1.21.4", 21));
        assert!(loader_java_matches(ServerFlavor::Forge, "1.21.4", 25));
        assert_eq!(loader_java_major(ServerFlavor::NeoForge, "26.3"), 25);
        assert!(!loader_java_matches(ServerFlavor::NeoForge, "26.3", 21));
        assert!(loader_java_matches(ServerFlavor::NeoForge, "26.3", 25));
    }

    #[test]
    fn loader_network_failures_name_the_next_step() {
        // Accept one connection and close it without a response. Dropping a
        // bound listener instead would free its port, and a parallel test's
        // mock server could then take that port and answer the request.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                drop(stream);
            }
        });
        let sources = Sources {
            fabric: format!("http://127.0.0.1:{port}/fabric/v2"),
            ..Sources::default()
        };
        let error = fetch_catalog(ServerFlavor::Fabric, "1.21.4", &sources)
            .expect_err("a dropped local connection must fail");
        let text = format!("{error:#}");
        assert!(
            text.contains("check your internet connection or firewall"),
            "the network error should name the next step: {text}"
        );
        server.join().unwrap();
    }

    #[test]
    fn parses_the_live_fabric_shape_and_keeps_its_installer() {
        let loaders = r#"[
          {"loader":{"version":"0.20.1","stable":true},"intermediary":{"version":"26.3"}},
          {"loader":{"version":"0.20.0-beta.1","stable":false}}
        ]"#;
        let installers = r#"[{"version":"1.1.2","url":"https://example.invalid/fabric-installer.jar","stable":true}]"#;
        let parsed: Vec<FabricLoaderEntry> = serde_json::from_str(loaders).unwrap();
        let parsed_installers: Vec<InstallerEntry> = serde_json::from_str(installers).unwrap();
        assert_eq!(parsed[0].loader.version, "0.20.1");
        assert!(parsed[0].loader.stable);
        assert_eq!(parsed_installers[0].version, "1.1.2");
        assert_eq!(
            parsed_installers[0].url,
            "https://example.invalid/fabric-installer.jar"
        );
    }

    #[test]
    fn parses_the_live_quilt_shape() {
        let loaders = r#"[
          {"loader":{"version":"0.20.0-beta.9"},"hashed":{"version":"26.3"}}
        ]"#;
        let parsed: Vec<QuiltLoaderEntry> = serde_json::from_str(loaders).unwrap();
        assert_eq!(parsed[0].loader.version, "0.20.0-beta.9");
    }

    #[test]
    fn quilt_automatic_pick_prefers_newest_stable_release() {
        let mut parsed: Vec<QuiltLoaderEntry> = serde_json::from_str(
            r#"[
              {"loader":{"version":"0.20.0-beta.9"}},
              {"loader":{"version":"0.24.0"}},
              {"loader":{"version":"0.26.4"}},
              {"loader":{"version":"0.27.0-beta.1"}}
            ]"#,
        )
        .unwrap();
        sort_quilt_versions(&mut parsed);
        let order: Vec<&str> = parsed
            .iter()
            .map(|entry| entry.loader.version.as_str())
            .collect();
        assert_eq!(
            order,
            vec!["0.26.4", "0.24.0", "0.27.0-beta.1", "0.20.0-beta.9"]
        );
    }

    #[test]
    fn a_missing_loader_build_names_an_alternative() {
        let quilt = missing_build_detail(ServerFlavor::Quilt, "1.21.4");
        assert!(quilt.contains("Quilt has no build for Minecraft 1.21.4"));
        assert!(quilt.contains("Use Fabric"));
        let neo = missing_build_detail(ServerFlavor::NeoForge, "1.12.2");
        assert!(neo.contains("NeoForge has no build for Minecraft 1.12.2"));
        assert!(neo.contains("Use Forge"));
        assert_eq!(
            ServerFlavor::Quilt.alternative_loader(),
            Some(ServerFlavor::Fabric)
        );
        assert_eq!(
            ServerFlavor::NeoForge.alternative_loader(),
            Some(ServerFlavor::Forge)
        );
    }

    #[test]
    fn maven_versions_are_extracted_without_treating_latest_as_a_version() {
        let xml = r#"<metadata><versioning><latest>26.3-66.1.9</latest>
          <versions><version>26.3-66.1.9</version><version>1.21.1-52.0.20</version></versions>
          </versioning></metadata>"#;
        assert_eq!(maven_versions(xml), vec!["26.3-66.1.9", "1.21.1-52.0.20"]);
    }

    #[test]
    fn forge_game_catalog_keeps_one_entry_per_minecraft_version() {
        let games = unique_games(
            [
                "1.21-51.0.33",
                "1.21-51.0.32",
                "1.21.1-52.0.1",
                "26.3-66.1.9",
            ]
            .into_iter()
            .filter_map(|id| id.split_once('-').map(|(game, _)| game.to_string())),
        );
        assert_eq!(games, vec!["26.3", "1.21.1", "1.21"]);
    }

    #[test]
    fn forge_games_without_installer_jars_are_not_offered() {
        assert!(!forge_has_installer("1.1"));
        assert!(!forge_has_installer("1.4.7"));
        assert!(!forge_has_installer("1.5.1"));
        assert!(forge_has_installer("1.5.2"));
        assert!(forge_has_installer("1.21.4"));
        assert!(forge_has_installer("26.3"));
    }

    #[test]
    fn neoforge_maps_old_and_new_artifact_versions_to_minecraft() {
        assert_eq!(neoforge_game("21.1.219").as_deref(), Some("1.21.1"));
        assert_eq!(neoforge_game("20.2.86").as_deref(), Some("1.20.2"));
        assert_eq!(neoforge_game("21.0.167").as_deref(), Some("1.21"));
        assert_eq!(neoforge_game("26.3.0.119").as_deref(), Some("26.3"));
        assert_eq!(neoforge_game("1.20.1-47.1.106").as_deref(), Some("1.20.1"));
        assert_eq!(
            neoforge_game("26.1.0.0-alpha.1+snapshot-1").as_deref(),
            Some("26.1")
        );
    }

    #[test]
    fn only_forge_layouts_with_launch_args_are_offered() {
        assert!(forge_args_layout("1.17"));
        assert!(forge_args_layout("1.17.1"));
        assert!(forge_args_layout("1.20.4"));
        assert!(forge_args_layout("1.21.1"));
        assert!(forge_args_layout("26.3"));
        assert!(!forge_args_layout("1.16.5"));
        assert!(!forge_args_layout("1.12.2"));
        assert!(!forge_args_layout("1.7.10"));
    }

    #[test]
    fn legacy_forge_installer_uses_the_legacy_cli_form() {
        assert!(forge_uses_legacy_installer(ServerFlavor::Forge, "1.16.5"));
        assert!(!forge_uses_legacy_installer(ServerFlavor::Forge, "1.17"));
        assert!(!forge_uses_legacy_installer(
            ServerFlavor::NeoForge,
            "1.16.5"
        ));
        assert_eq!(
            forge_installer_args(true, Path::new("staging")),
            vec!["--installServer"],
            "legacy Forge takes the flag without the modern target argument"
        );
        assert_eq!(
            forge_installer_args(false, Path::new("staging")),
            vec!["--installServer", "staging"]
        );
    }

    #[test]
    fn legacy_forge_collects_the_universal_jar_not_the_installer() {
        let root = scratch("legacy-forge-jar");
        fs::write(root.join("forge-1.12.2-14.23.5.2860-universal.jar"), b"x").unwrap();
        fs::write(root.join("forge-1.12.2-14.23.5.2860-installer.jar"), b"x").unwrap();
        assert_eq!(
            find_legacy_forge_jar(&root, "1.12.2"),
            Some(root.join("forge-1.12.2-14.23.5.2860-universal.jar"))
        );
    }

    #[test]
    fn forge_versions_are_filtered_to_one_game_and_newest_first() {
        let xml = r#"<metadata><versioning><versions>
          <version>1.21.1-52.0.20</version>
          <version>1.21.1-52.0.19</version>
          <version>1.20.1-47.2.0</version>
        </versions></versioning></metadata>"#;
        let mut versions: Vec<LoaderVersion> = maven_versions(xml)
            .into_iter()
            .filter_map(|id| {
                let (game, loader) = id.split_once('-')?;
                (game == "1.21.1").then(|| loader_version(id.clone(), loader.to_string(), game))
            })
            .collect();
        versions.sort_by_key(|version| std::cmp::Reverse(numeric_key(&version.id)));
        assert_eq!(versions.len(), 2);
        assert_eq!(versions[0].label, "52.0.20");
    }

    #[test]
    fn neonoforge_prereleases_are_after_stable_builds() {
        assert!(is_prerelease("26.1.0.0-alpha.1+snapshot-1"));
        assert!(!is_prerelease("26.3.0.119"));
        assert!(!is_prerelease("21.1.219"));
    }

    #[test]
    fn the_installer_urls_follow_the_official_maven_layouts() {
        let sources = Sources::default();
        let catalog = LoaderCatalog {
            installer: "1.1.2".to_string(),
            installer_url: String::new(),
            versions: Vec::new(),
        };
        assert_eq!(
            installer_url(
                ServerFlavor::Fabric,
                &sources,
                "1.21.1",
                "0.16.10",
                &catalog
            )
            .unwrap(),
            "https://meta.fabricmc.net/v2/versions/loader/1.21.1/0.16.10/1.1.2/server/jar"
        );
        assert_eq!(
            installer_url(ServerFlavor::Forge, &sources, "1.21.1", "1.21.1-52.0.20", &catalog)
                .unwrap(),
            "https://maven.minecraftforge.net/net/minecraftforge/forge/1.21.1-52.0.20/forge-1.21.1-52.0.20-installer.jar"
        );
        assert_eq!(
            installer_url(ServerFlavor::NeoForge, &sources, "1.21.1", "21.1.219", &catalog)
                .unwrap(),
            "https://maven.neoforged.net/releases/net/neoforged/neoforge/21.1.219/neoforge-21.1.219-installer.jar"
        );
    }

    #[test]
    fn a_failed_prepare_removes_its_staging_folder() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 1024];
            let _ = stream.read(&mut request);
            stream
                .write_all(
                    b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 4\r\nConnection: close\r\n\r\nfail",
                )
                .unwrap();
        });
        let root = scratch("loader-failure");
        let target = root.join("server");
        let plan = CreatePlan {
            flavor: ServerFlavor::Fabric,
            game: "1.21.1".to_string(),
            loader: "0.16.10".to_string(),
            installer_url: format!("http://127.0.0.1:{port}/server/jar"),
            target: target.clone(),
            config: ServerConfig {
                id: "loader-failure".to_string(),
                name: "Loader failure".to_string(),
                dir: target.clone(),
                ..Default::default()
            },
            java: None,
            cancel: Arc::new(AtomicBool::new(false)),
        };
        let runner: InstallerRunner = Arc::new(|_| Ok(()));
        let error = prepare(&plan, &runner, &mut |_, _| {})
            .err()
            .expect("the failing download must error");
        let text = format!("{error:#}");
        assert!(text.contains("artifact download failed"));
        assert!(
            text.contains("check your internet connection or firewall"),
            "the failed download should name the next step: {text}"
        );
        assert!(
            !target.exists(),
            "a failed loader download must not create the server"
        );
        assert!(
            !root.read_dir().unwrap().flatten().any(|entry| entry
                .file_name()
                .to_string_lossy()
                .starts_with(".crafthost-create-")),
            "the staging folder must be removed on failure"
        );
        server.join().unwrap();
    }

    #[test]
    fn legacy_forge_runs_with_the_legacy_flag_and_commits_libraries() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let jar_bytes = fake_fabric_launcher("1.16.5", "0.0");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 1024];
            let _ = stream.read(&mut request);
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/java-archive\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                jar_bytes.len()
            )
            .unwrap();
            stream.write_all(&jar_bytes).unwrap();
        });
        let root = scratch("legacy-forge-prepare");
        let target = root.join("server");
        let plan = CreatePlan {
            flavor: ServerFlavor::Forge,
            game: "1.16.5".to_string(),
            loader: "1.16.5-36.2.34".to_string(),
            installer_url: format!("http://127.0.0.1:{port}/forge-installer.jar"),
            target: target.clone(),
            config: ServerConfig {
                id: "legacy-forge-prepare".to_string(),
                name: "Legacy Forge".to_string(),
                dir: target.clone(),
                ..Default::default()
            },
            java: Some("C:/fake/java8.exe".to_string()),
            cancel: Arc::new(AtomicBool::new(false)),
        };
        let universal = fake_fabric_launcher("1.16.5", "0.0");
        let runner: InstallerRunner = Arc::new(move |call| {
            assert_eq!(call.args, vec!["--installServer"]);
            assert_eq!(call.flavor, ServerFlavor::Forge);
            fs::create_dir_all(call.dir.join("libraries/net/minecraftforge"))
                .map_err(|error| error.to_string())?;
            fs::write(
                call.dir.join("libraries/net/minecraftforge/forge.jar"),
                b"library",
            )
            .map_err(|error| error.to_string())?;
            fs::write(
                call.dir.join("forge-1.16.5-36.2.34-universal.jar"),
                &universal,
            )
            .map_err(|error| error.to_string())?;
            Ok(())
        });
        let prepared = prepare(&plan, &runner, &mut |_, _| {}).expect("legacy Forge prepare");
        assert_eq!(prepared.config.jar, "forge-1.16.5-36.2.34-universal.jar");
        assert!(prepared
            .path()
            .join("libraries/net/minecraftforge/forge.jar")
            .is_file());
        prepared.commit().expect("commit legacy Forge");
        assert!(target
            .join("libraries/net/minecraftforge/forge.jar")
            .is_file());
        server.join().unwrap();
    }

    #[test]
    fn a_cancelled_creation_checks_its_token_before_touching_the_folder() {
        let root = scratch("cancelled-create");
        let target = root.join("server");
        let cancel = Arc::new(AtomicBool::new(true));
        let plan = CreatePlan {
            flavor: ServerFlavor::Fabric,
            game: "1.21.4".to_string(),
            loader: "0.16.10".to_string(),
            installer_url: "http://127.0.0.1:1/server/jar".to_string(),
            target: target.clone(),
            config: ServerConfig {
                id: "cancelled-create".to_string(),
                name: "Cancelled create".to_string(),
                dir: target.clone(),
                ..Default::default()
            },
            java: None,
            cancel,
        };
        let runner: InstallerRunner = Arc::new(|_| Ok(()));
        let error = prepare(&plan, &runner, &mut |_, _| {})
            .err()
            .expect("a cancelled creation must error");
        assert!(format!("{error:#}").contains("cancelled"));
        assert!(!target.exists());
        assert!(
            !root.read_dir().unwrap().flatten().any(|entry| entry
                .file_name()
                .to_string_lossy()
                .starts_with(".crafthost-create-")),
            "a cancelled creation must not leave staging behind"
        );
    }

    #[test]
    fn a_committed_fabric_launcher_moves_into_the_empty_target() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let jar_bytes = fake_fabric_launcher("1.21.1", "0.16.10");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 1024];
            let _ = stream.read(&mut request);
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/java-archive\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                jar_bytes.len()
            )
            .unwrap();
            stream.write_all(&jar_bytes).unwrap();
        });
        let root = scratch("loader-commit");
        let target = root.join("server");
        let plan = CreatePlan {
            flavor: ServerFlavor::Fabric,
            game: "1.21.1".to_string(),
            loader: "0.16.10".to_string(),
            installer_url: format!("http://127.0.0.1:{port}/server/jar"),
            target: target.clone(),
            config: ServerConfig {
                id: "loader-commit".to_string(),
                name: "Loader commit".to_string(),
                dir: target.clone(),
                ..Default::default()
            },
            java: None,
            cancel: Arc::new(AtomicBool::new(false)),
        };
        let runner: InstallerRunner = Arc::new(|_| Ok(()));
        let prepared = prepare(&plan, &runner, &mut |_, _| {}).unwrap();
        assert!(prepared.path().join("fabric-server-launch.jar").is_file());
        let config = prepared.commit().unwrap();
        assert_eq!(config.jar, "fabric-server-launch.jar");
        assert_eq!(config.launch_args, "");
        assert!(target.join("fabric-server-launch.jar").is_file());
        assert!(!root.read_dir().unwrap().flatten().any(|entry| entry
            .file_name()
            .to_string_lossy()
            .starts_with(".crafthost-create-")));
        server.join().unwrap();
    }

    fn fake_fabric_launcher(game: &str, loader: &str) -> Vec<u8> {
        let mut bytes = Vec::new();
        {
            let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut bytes));
            zip.start_file(
                "install.properties",
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
            zip.write_all(
                format!("fabric-loader-version={loader}\ngame-version={game}\n").as_bytes(),
            )
            .unwrap();
            zip.start_file(
                "META-INF/MANIFEST.MF",
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
            zip.write_all(
                b"Manifest-Version: 1.0\nMain-Class: net.fabricmc.installer.ServerLauncher\n\n",
            )
            .unwrap();
            zip.start_file(
                "net/fabricmc/installer/ServerLauncher.class",
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
            zip.write_all(&[0xCA, 0xFE, 0xBA, 0xBE, 0, 0, 0, 61])
                .unwrap();
            zip.start_file(
                "padding.bin",
                zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Stored),
            )
            .unwrap();
            zip.write_all(&vec![b'x'; 2048]).unwrap();
            zip.finish().unwrap();
        }
        bytes
    }

    #[test]
    #[ignore = "contacts the official Fabric, Quilt, Forge and NeoForge metadata"]
    fn live_loader_metadata_shapes_resolve_to_installable_artifacts() {
        let sources = Sources::default();
        for flavor in [
            ServerFlavor::Fabric,
            ServerFlavor::Quilt,
            ServerFlavor::Forge,
            ServerFlavor::NeoForge,
        ] {
            let catalog = fetch_catalog(flavor, "1.21.1", &sources)
                .unwrap_or_else(|error| panic!("{}: {error:#}", flavor.label()));
            assert!(
                !catalog.versions.is_empty(),
                "{} should publish 1.21.1 builds",
                flavor.label()
            );
            let loader = &catalog.versions[0];
            let url = installer_url(flavor, &sources, "1.21.1", &loader.id, &catalog)
                .unwrap_or_else(|error| panic!("{}: {error:#}", flavor.label()));
            assert!(
                url.starts_with("https://"),
                "{} should resolve its official artifact: {url}",
                flavor.label()
            );
        }
    }

    #[test]
    fn forge_installers_work_outside_the_target_but_quilt_stays_in_it() {
        let mut call = InstallerCall {
            java: "java".to_string(),
            installer: PathBuf::from("root/.crafthost-installer-id.jar"),
            args: vec![
                "--installServer".to_string(),
                "root/.crafthost-create-id".to_string(),
            ],
            dir: PathBuf::from("root/.crafthost-create-id"),
            flavor: ServerFlavor::Forge,
            cancel: Arc::new(AtomicBool::new(false)),
        };
        assert_eq!(installer_working_dir(&call), Path::new("root"));
        call.flavor = ServerFlavor::NeoForge;
        assert_eq!(installer_working_dir(&call), Path::new("root"));
        call.flavor = ServerFlavor::Forge;
        call.args = vec!["--installServer".to_string()];
        assert_eq!(
            installer_working_dir(&call),
            Path::new("root/.crafthost-create-id"),
            "legacy Forge installers write into the current directory"
        );
        call.flavor = ServerFlavor::Quilt;
        assert_eq!(
            installer_working_dir(&call),
            Path::new("root/.crafthost-create-id")
        );
    }

    #[test]
    fn installer_temp_folder_is_created_inside_the_staging_folder() {
        let root = scratch("installer-tmp");
        let call = InstallerCall {
            java: root.join("no-such-java").to_string_lossy().to_string(),
            installer: root.join(".crafthost-installer-id.jar"),
            args: Vec::new(),
            dir: root.join(".crafthost-create-id"),
            flavor: ServerFlavor::NeoForge,
            cancel: Arc::new(AtomicBool::new(false)),
        };
        let created = run_installer(&call).err();
        let tmp = call.dir.join(".crafthost-tmp");
        assert!(
            tmp.is_dir(),
            "the installer Java process needs a writable java.io.tmpdir: {created:?}"
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn temporary_installer_and_log_files_are_removed_on_drop() {
        let root = scratch("temp-installer");
        let path = root.join(".crafthost-installer-id.jar.log");
        fs::write(&path, b"installer log").unwrap();
        {
            let _guard = TempFile::new(path.clone());
            assert!(path.is_file());
        }
        assert!(!path.exists());
    }

    #[test]
    fn an_installer_failure_removes_staging_and_the_downloaded_installer() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let jar_bytes = fake_fabric_launcher("1.21.4", "1.21.4-54.0.0");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 1024];
            let _ = stream.read(&mut request);
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                jar_bytes.len()
            )
            .unwrap();
            stream.write_all(&jar_bytes).unwrap();
        });
        let root = scratch("installer-failure");
        let target = root.join("server");
        let plan = CreatePlan {
            flavor: ServerFlavor::Forge,
            game: "1.21.4".to_string(),
            loader: "1.21.4-54.0.0".to_string(),
            installer_url: format!("http://127.0.0.1:{port}/forge-installer.jar"),
            target: target.clone(),
            config: ServerConfig {
                id: "installer-failure".to_string(),
                name: "Installer failure".to_string(),
                dir: target.clone(),
                ..Default::default()
            },
            java: Some("java".to_string()),
            cancel: Arc::new(AtomicBool::new(false)),
        };
        let runner: InstallerRunner = Arc::new(|call| {
            assert!(call.installer.is_file());
            assert!(
                !call.installer.starts_with(&call.dir),
                "the installer must be outside the target"
            );
            assert!(
                fs::read_dir(&call.dir).unwrap().next().is_none(),
                "the installer should receive an empty target"
            );
            Err("installer exploded".to_string())
        });
        let error = prepare(&plan, &runner, &mut |_, _| {})
            .err()
            .expect("the failing installer must error");
        server.join().unwrap();
        assert!(format!("{error:#}").contains("installer exploded"));
        assert!(
            !target.exists(),
            "a failed installer must not leave the server"
        );
        assert!(
            !root.join(".crafthost-create-installer-failure").exists(),
            "the staging folder must be removed"
        );
        assert!(
            !root
                .join(".crafthost-installer-installer-failure.jar")
                .exists(),
            "the downloaded installer must be removed"
        );
    }

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("crafthost-loader-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }
}
