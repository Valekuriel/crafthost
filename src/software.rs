use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use serde::Deserialize;

use crate::loader::ServerFlavor;
use crate::minecraft;
use crate::model::ServerConfig;

use crate::version::BROWSER_USER_AGENT as UA;
const HTTP_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_SERVER_BYTES: u64 = 512 * 1024 * 1024;
// BuildTools clones several repositories, decompiles Minecraft and compiles
// with Maven. On a slow network this can pass 30 minutes, so allow an hour.
const BUILD_TIMEOUT: Duration = Duration::from_secs(60 * 60);

/// Official source roots. Tests replace these with loopback or fake values;
/// production uses the public endpoints only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sources {
    pub fill: String,
    pub purpur: String,
    pub pufferfish: String,
    pub leaf: String,
    pub spigot_versions: String,
    pub bungee: String,
    pub buildtools: String,
    pub modrinth: String,
    pub sponge: String,
    pub github_releases: String,
}

impl Default for Sources {
    fn default() -> Self {
        Self {
            fill: "https://fill.papermc.io/v3".to_string(),
            purpur: "https://api.purpurmc.org".to_string(),
            pufferfish: "https://ci.pufferfish.host".to_string(),
            leaf: "https://dl.leafmc.one/v3".to_string(),
            spigot_versions: "https://hub.spigotmc.org/versions".to_string(),
            bungee: "https://ci.md-5.net".to_string(),
            buildtools: "https://hub.spigotmc.org/jenkins/job/BuildTools/lastSuccessfulBuild/artifact/target/BuildTools.jar".to_string(),
            modrinth: "https://api.modrinth.com/v2".to_string(),
            sponge: "https://dl-api.spongepowered.org/v2/groups/org.spongepowered/artifacts".to_string(),
            github_releases: "https://api.github.com/repos/Pumpkin-MC/Pumpkin/releases/latest".to_string(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Artifact {
    pub url: String,
    pub sha256: Option<String>,
    pub md5: Option<String>,
}

#[derive(Deserialize)]
struct FillProject {
    #[serde(default)]
    versions: HashMap<String, Vec<String>>,
}

#[derive(Deserialize)]
struct PurpurVersions {
    #[serde(default)]
    versions: Vec<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum FillBuilds {
    /// Fill v3 returns a bare array today; older mirrors wrapped it in an
    /// object. Accept both so a proxy or future response shape cannot make the
    /// picker dead.
    List(Vec<FillBuild>),
    Wrapped {
        builds: Vec<FillBuild>,
    },
}

impl FillBuilds {
    fn entries(&self) -> &[FillBuild] {
        match self {
            Self::List(builds) => builds,
            Self::Wrapped { builds } => builds,
        }
    }
}

#[derive(Deserialize)]
struct FillBuild {
    #[serde(default)]
    id: u64,
    #[serde(default)]
    channel: String,
    #[serde(default)]
    downloads: HashMap<String, FillDownload>,
}

#[derive(Deserialize)]
struct FillDownload {
    url: String,
    #[serde(default)]
    checksums: FillChecksums,
}

#[derive(Default, Deserialize)]
struct FillChecksums {
    #[serde(default)]
    sha256: String,
}

#[derive(Deserialize)]
struct PurpurLatest {
    build: serde_json::Value,
    #[serde(default)]
    result: String,
    #[serde(default)]
    md5: String,
}

#[derive(Deserialize)]
struct JenkinsBuild {
    #[serde(default)]
    url: String,
    #[serde(default)]
    artifacts: Vec<JenkinsArtifact>,
}

#[derive(Deserialize)]
struct JenkinsArtifact {
    #[serde(rename = "fileName", default)]
    file_name: String,
    #[serde(rename = "relativePath", default)]
    relative_path: String,
}

#[derive(Deserialize)]
struct JenkinsHistory {
    #[serde(default)]
    builds: Vec<JenkinsSummary>,
}

#[derive(Deserialize)]
struct JenkinsSummary {
    number: u64,
    #[serde(default)]
    result: String,
    #[serde(default)]
    artifacts: Vec<JenkinsArtifact>,
}

fn get_json<T: for<'de> Deserialize<'de>>(url: &str) -> Result<T> {
    let mut response = ureq::get(url)
        .config()
        .timeout_global(Some(HTTP_TIMEOUT))
        .timeout_connect(Some(HTTP_TIMEOUT))
        .build()
        .header("User-Agent", UA)
        .call()
        .with_context(|| format!("could not reach {url}"))?;
    response
        .body_mut()
        .read_json()
        .with_context(|| format!("unexpected metadata format from {url}"))
}

fn get_text(url: &str) -> Result<String> {
    let mut response = ureq::get(url)
        .config()
        .timeout_global(Some(HTTP_TIMEOUT))
        .timeout_connect(Some(HTTP_TIMEOUT))
        .build()
        .header("User-Agent", UA)
        .call()
        .with_context(|| format!("could not reach {url}"))?;
    response
        .body_mut()
        .read_to_string()
        .with_context(|| format!("unexpected metadata format from {url}"))
}

fn fill_builds_url_at(base: &str, project: &str, version: &str) -> String {
    format!(
        "{}/projects/{}/versions/{}/builds",
        base.trim_end_matches('/'),
        project,
        version
    )
}

fn fill_project_url_at(base: &str, project: &str) -> String {
    format!("{}/projects/{}", base.trim_end_matches('/'), project)
}

pub fn purpur_latest_url(sources: &Sources, version: &str) -> String {
    format!(
        "{}/v2/purpur/{}/latest",
        sources.purpur.trim_end_matches('/'),
        version
    )
}

pub fn purpur_download_url(sources: &Sources, version: &str, build: &str) -> String {
    format!(
        "{}/v2/purpur/{}/{}/download",
        sources.purpur.trim_end_matches('/'),
        version,
        build
    )
}

pub fn purpur_versions_url(sources: &Sources) -> String {
    format!("{}/v2/purpur", sources.purpur.trim_end_matches('/'))
}

pub fn spigot_versions_url(sources: &Sources) -> String {
    format!("{}/", sources.spigot_versions.trim_end_matches('/'))
}

/// The versions a source can install, split by whether a stable build exists.
/// `experimental` additionally contains versions whose only builds are
/// pre-release channels; it is only consulted for Paper's snapshot toggle.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SourceCatalog {
    pub stable: Vec<String>,
    pub experimental: Vec<String>,
}

impl SourceCatalog {
    fn stable_only(versions: Vec<String>) -> Self {
        Self {
            stable: versions.clone(),
            experimental: versions,
        }
    }
}

#[derive(Deserialize)]
struct SpongeVersionsResponse {
    #[serde(default)]
    artifacts: HashMap<String, SpongeArtifactInfo>,
}

#[derive(Deserialize)]
struct SpongeArtifactInfo {
    #[serde(default)]
    recommended: bool,
    #[serde(default, rename = "tagValues")]
    tag_values: HashMap<String, String>,
}

#[derive(Deserialize)]
struct SpongeBuildResponse {
    #[serde(default)]
    assets: Vec<SpongeAsset>,
}

#[derive(Deserialize)]
struct SpongeAsset {
    #[serde(default)]
    classifier: String,
    #[serde(default, rename = "downloadUrl")]
    download_url: String,
    #[serde(default)]
    extension: String,
    #[serde(default)]
    md5: String,
}

#[derive(Deserialize)]
struct PumpkinRelease {
    #[serde(default)]
    tag_name: String,
    #[serde(default)]
    assets: Vec<PumpkinAsset>,
}

#[derive(Deserialize)]
struct PumpkinAsset {
    #[serde(default)]
    name: String,
    #[serde(default, rename = "browser_download_url")]
    download_url: String,
    #[serde(default)]
    digest: String,
}

fn sponge_base(sources: &Sources) -> String {
    sources.sponge.trim_end_matches('/').to_string()
}

fn sponge_versions(sources: &Sources) -> Result<Vec<String>> {
    let url = format!("{}/spongevanilla/versions?limit=1000", sponge_base(sources));
    let response: SpongeVersionsResponse = get_json(&url)?;
    let mut out = Vec::new();
    for (version, info) in response.artifacts {
        let game = info
            .tag_values
            .get("minecraft")
            .cloned()
            .or_else(|| version.split_once('-').map(|(game, _)| game.to_string()))
            .unwrap_or_default();
        if !game.trim().is_empty() && !out.contains(&game) {
            out.push(game);
        }
    }
    Ok(out)
}

fn sponge_artifact(game: &str, sources: &Sources) -> Result<Artifact> {
    let base = sponge_base(sources);
    let versions_url = format!(
        "{}/spongevanilla/versions?tags=minecraft:{}&limit=1000",
        base,
        crate::catalog::percent_encode(game)
    );
    let versions: SpongeVersionsResponse = get_json(&versions_url)?;
    let version = versions
        .artifacts
        .iter()
        .find(|(_, info)| info.recommended)
        .or_else(|| versions.artifacts.iter().next())
        .map(|(version, _)| version.clone())
        .ok_or_else(|| anyhow!("SpongeVanilla has no build for Minecraft {game}."))?;
    let build: SpongeBuildResponse = get_json(&format!(
        "{}/spongevanilla/versions/{}",
        base,
        crate::catalog::percent_encode(&version)
    ))?;
    let is_server_jar =
        |asset: &&SpongeAsset| asset.extension == "jar" && !asset.download_url.is_empty();
    let asset = build
        .assets
        .iter()
        .find(|asset| asset.classifier == "universal" && is_server_jar(asset))
        .or_else(|| {
            build
                .assets
                .iter()
                .find(|asset| asset.classifier.is_empty() && is_server_jar(asset))
        })
        .ok_or_else(|| anyhow!("The SpongeVanilla build has no runnable server JAR."))?;
    Ok(Artifact {
        url: asset.download_url.clone(),
        sha256: None,
        md5: (!asset.md5.is_empty()).then(|| asset.md5.clone()),
    })
}

fn pumpkin_release(sources: &Sources) -> Result<PumpkinRelease> {
    let release: PumpkinRelease = get_json(&sources.github_releases)?;
    if release.tag_name.trim().is_empty() || release.assets.is_empty() {
        bail!("Pumpkin did not publish a release binary.");
    }
    Ok(release)
}

fn pumpkin_asset_name() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        if cfg!(target_arch = "aarch64") {
            "pumpkin-ARM64-Windows.exe"
        } else {
            "pumpkin-X64-Windows.exe"
        }
    }
    #[cfg(target_os = "macos")]
    {
        "pumpkin-ARM64-macOS"
    }
    #[cfg(target_os = "android")]
    {
        "pumpkin-aarch64-android"
    }
    #[cfg(all(
        not(target_os = "windows"),
        not(target_os = "macos"),
        not(target_os = "android")
    ))]
    {
        if cfg!(target_arch = "aarch64") {
            "pumpkin-ARM64-Linux"
        } else {
            "pumpkin-X64-Linux"
        }
    }
}

fn pumpkin_game_from_tag(tag: &str) -> Option<String> {
    let after = tag.split_once('+').map(|(_, rest)| rest).unwrap_or(tag);
    let game = after.split_once('-').map(|(game, _)| game).unwrap_or(after);
    let game = game.trim();
    (!game.is_empty()).then(|| game.to_string())
}

pub fn pumpkin_binary_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "pumpkin.exe"
    } else {
        "pumpkin"
    }
}

/// Latest Pumpkin release as a raw executable, without JAR validation.
pub fn fetch_pumpkin_artifact(sources: &Sources) -> Result<Artifact> {
    let release = pumpkin_release(sources)?;
    let wanted = pumpkin_asset_name();
    let asset = release
        .assets
        .iter()
        .find(|asset| asset.name.eq_ignore_ascii_case(wanted))
        .or_else(|| {
            release
                .assets
                .iter()
                .find(|asset| cfg!(target_os = "windows") && asset.name.contains("Windows"))
        })
        .ok_or_else(|| anyhow!("Pumpkin has no binary for this platform ({wanted})."))?;
    let sha256 = asset
        .digest
        .strip_prefix("sha256:")
        .map(|value| value.to_string())
        .filter(|value| !value.is_empty());
    Ok(Artifact {
        url: asset.download_url.clone(),
        sha256,
        md5: None,
    })
}

/// Downloads a standalone server binary, checks its SHA-256 and marks it
/// executable on Unix. Unlike `download_artifact` it does not expect a JAR.
pub fn download_pumpkin_binary(
    artifact: &Artifact,
    target: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<()> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let name = target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "pumpkin".to_string());
    let temp = target.with_file_name(format!(".{name}.crafthost-download"));
    let _ = fs::remove_file(&temp);
    progress(0.02, "Downloading the Pumpkin server binary");
    minecraft::download_to_limited_cancellable(
        &artifact.url,
        &temp,
        Some(MAX_SERVER_BYTES),
        cancel,
        &mut |fraction, note| progress(0.02 + fraction * 0.88, note),
    )
    .inspect_err(|_| {
        let _ = fs::remove_file(&temp);
    })?;
    progress(0.93, "Checking the download");
    if let Some(expected) = &artifact.sha256 {
        let actual = sha256_file(&temp)?;
        if !actual.eq_ignore_ascii_case(expected) {
            let _ = fs::remove_file(&temp);
            bail!(
                "checksum mismatch for {}: expected SHA-256 {expected}, got {actual}",
                artifact.url
            );
        }
    }
    let _ = fs::remove_file(target);
    fs::rename(&temp, target).with_context(|| {
        format!(
            "could not move the verified download to {}",
            target.display()
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = fs::metadata(target)?.permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(target, permissions)?;
    }
    progress(0.98, "Server binary verified");
    Ok(())
}

pub fn supported_versions(flavor: ServerFlavor, sources: &Sources) -> Result<SourceCatalog> {
    let result = match flavor {
        ServerFlavor::Paper => fill_catalog(&sources.fill, "paper", true),
        ServerFlavor::Folia => fill_catalog(&sources.fill, "folia", false),
        ServerFlavor::Leaf => fill_catalog(&sources.leaf, "leaf", false),
        ServerFlavor::Purpur => {
            let response: PurpurVersions = get_json(&purpur_versions_url(sources))?;
            Ok(SourceCatalog::stable_only(response.versions))
        }
        ServerFlavor::Spigot | ServerFlavor::Bukkit => {
            spigot_versions(sources).map(SourceCatalog::stable_only)
        }
        ServerFlavor::Pufferfish => Ok(SourceCatalog::stable_only(
            PUFFERFISH_VERSIONS.iter().map(|v| v.to_string()).collect(),
        )),
        ServerFlavor::SpongeVanilla => sponge_versions(sources).map(SourceCatalog::stable_only),
        ServerFlavor::Pumpkin => {
            let release = pumpkin_release(sources)?;
            let game = pumpkin_game_from_tag(&release.tag_name)
                .ok_or_else(|| anyhow!("Pumpkin did not publish its Minecraft version."))?;
            Ok(SourceCatalog::stable_only(vec![game]))
        }
        _ => bail!("{} has no direct source version catalog.", flavor.label()),
    }?;
    if result.stable.is_empty() && result.experimental.is_empty() {
        bail!(
            "{} publishes no installable Minecraft versions right now.",
            flavor.label()
        );
    }
    Ok(result)
}

/// Fill lists a version before/after some builds are pruned, and old versions
/// can contain only ALPHA builds. A stable picker must not offer those, so ask
/// the build endpoint for each version and keep only versions with a stable
/// download. Paper also needs the pre-release-only versions for its snapshot
/// toggle; other flavors never expose those.
/// Release Minecraft versions a direct-download flavor publishes today. Unlike
/// `supported_versions`, this does not request the build list of every version,
/// so a background server update check stays cheap. Snapshot, alpha and
/// pre-release names are left out.
pub fn release_versions(flavor: ServerFlavor, sources: &Sources) -> Result<Vec<String>> {
    let mut versions = match flavor {
        ServerFlavor::Paper => fill_project_versions(&sources.fill, "paper")?,
        ServerFlavor::Folia => fill_project_versions(&sources.fill, "folia")?,
        ServerFlavor::Leaf => fill_project_versions(&sources.leaf, "leaf")?,
        ServerFlavor::Purpur => {
            let response: PurpurVersions = get_json(&purpur_versions_url(sources))?;
            response.versions
        }
        ServerFlavor::Pufferfish => PUFFERFISH_VERSIONS.iter().map(|v| v.to_string()).collect(),
        ServerFlavor::Velocity => fill_project_versions(&sources.fill, "velocity")?,
        ServerFlavor::SpongeVanilla => sponge_versions(sources)?,
        ServerFlavor::Pumpkin => {
            let release = pumpkin_release(sources)?;
            pumpkin_game_from_tag(&release.tag_name)
                .into_iter()
                .collect()
        }
        _ => Vec::new(),
    };
    versions.retain(|version| {
        !version.is_empty()
            && !version.contains('-')
            && !version.to_ascii_uppercase().contains("SNAPSHOT")
    });
    Ok(versions)
}

/// Latest stable build number for a Fill-backed or Purpur server flavor at one
/// Minecraft version. `Ok(None)` means this flavor publishes no build numbers
/// (Vanilla, Spigot, Bukkit, Pufferfish, BungeeCord, or a loader).
pub fn latest_build_id(flavor: ServerFlavor, game: &str, sources: &Sources) -> Result<Option<u64>> {
    match flavor {
        ServerFlavor::Paper => fill_latest_build_id(&sources.fill, "paper", game),
        ServerFlavor::Folia => fill_latest_build_id(&sources.fill, "folia", game),
        ServerFlavor::Leaf => fill_latest_build_id(&sources.leaf, "leaf", game),
        ServerFlavor::Velocity => fill_latest_build_id(&sources.fill, "velocity", game),
        ServerFlavor::Purpur => {
            let latest: PurpurLatest = get_json(&purpur_latest_url(sources, game))?;
            Ok(latest
                .build
                .as_u64()
                .or_else(|| latest.build.as_str().and_then(|value| value.parse().ok()))
                .filter(|id| *id > 0))
        }
        _ => Ok(None),
    }
}

fn fill_latest_build_id(base: &str, project: &str, game: &str) -> Result<Option<u64>> {
    let builds: FillBuilds = get_json(&fill_builds_url_at(base, project, game))?;
    let stable = builds.entries().iter().find(|build| {
        build.id > 0
            && matches!(
                build.channel.to_ascii_uppercase().as_str(),
                "STABLE" | "RECOMMENDED" | ""
            )
    });
    Ok(stable.map(|build| build.id))
}

fn fill_catalog(base: &str, project: &str, experimental: bool) -> Result<SourceCatalog> {
    let versions = fill_project_versions(base, project)?;
    if versions.is_empty() {
        bail!("{project} did not publish a version catalog.");
    }
    let checks = concurrent_map(versions, |version| {
        let stable = fill_version_stable(base, project, &version).unwrap_or(false);
        let any = stable
            || (experimental
                && fill_version_has_download(base, project, &version).unwrap_or(false));
        (version, stable, any)
    })
    .into_iter()
    .flatten()
    .collect();
    Ok(catalog_from_checks(checks))
}

fn catalog_from_checks(checks: Vec<(String, bool, bool)>) -> SourceCatalog {
    SourceCatalog {
        stable: checks
            .iter()
            .filter(|(_, stable, _)| *stable)
            .map(|(version, _, _)| version.clone())
            .collect(),
        experimental: checks
            .into_iter()
            .filter(|(_, _, any)| *any)
            .map(|(version, _, _)| version)
            .collect(),
    }
}

fn fill_version_stable(base: &str, project: &str, version: &str) -> Result<bool> {
    let url = format!(
        "{}?channel=STABLE",
        fill_builds_url_at(base, project, version)
    );
    let builds: FillBuilds = get_json(&url)?;
    Ok(stable_fill_download(&builds, false).is_ok())
}

fn fill_version_has_download(base: &str, project: &str, version: &str) -> Result<bool> {
    let builds: FillBuilds = get_json(&fill_builds_url_at(base, project, version))?;
    Ok(stable_fill_download(&builds, true).is_ok())
}

/// Fetch independent metadata with a small fixed worker pool. Fill has no
/// batch channel filter, so a catalog check costs one small request per
/// version; serializing 68 of them would make the software picker feel hung.
fn concurrent_map<T, R>(items: Vec<T>, task: impl Fn(T) -> R + Sync) -> Vec<Option<R>>
where
    T: Send,
    R: Send,
{
    let count = items.len();
    if count == 0 {
        return Vec::new();
    }
    let workers = count.min(6);
    let mut chunks: Vec<Vec<(usize, T)>> = (0..workers).map(|_| Vec::new()).collect();
    for (index, item) in items.into_iter().enumerate() {
        chunks[index % workers].push((index, item));
    }
    let task = &task;
    std::thread::scope(|scope| {
        let handles: Vec<_> = chunks
            .into_iter()
            .map(|chunk| {
                scope.spawn(move || {
                    chunk
                        .into_iter()
                        .map(|(index, item)| (index, task(item)))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        let mut results: Vec<Option<R>> = (0..count).map(|_| None).collect();
        for handle in handles {
            if let Ok(produced) = handle.join() {
                for (index, result) in produced {
                    if let Some(slot) = results.get_mut(index) {
                        *slot = Some(result);
                    }
                }
            }
        }
        results
    })
}

fn spigot_versions(sources: &Sources) -> Result<Vec<String>> {
    let html = get_text(&spigot_versions_url(sources))?;
    let versions = parse_spigot_versions(&html);
    if versions.is_empty() {
        bail!("Spigot's versions index did not list any buildable revisions.");
    }
    Ok(versions)
}

fn parse_spigot_versions(html: &str) -> Vec<String> {
    let mut versions = Vec::new();
    for part in html.split("href=\"").skip(1) {
        let Some(file) = part.split('"').next() else {
            continue;
        };
        let Some(version) = file.strip_suffix(".json") else {
            continue;
        };
        if version == "latest" || version.is_empty() || versions.iter().any(|v| v == version) {
            continue;
        }
        versions.push(version.to_string());
    }
    versions
}

fn fill_project_versions(base: &str, project: &str) -> Result<Vec<String>> {
    let project_json: FillProject = get_json(&fill_project_url_at(base, project))?;
    Ok(project_json.versions.into_values().flatten().collect())
}

pub fn pufferfish_history_url(sources: &Sources, game: &str) -> Result<String> {
    let major = pufferfish_job_suffix(game)
        .ok_or_else(|| anyhow!("Pufferfish has no build line for Minecraft {game}."))?;
    Ok(format!(
        "{}/job/Pufferfish-{}/api/json?tree=builds%5Bnumber%2Cresult%2Cartifacts%5BfileName%2CrelativePath%5D%5D",
        sources.pufferfish.trim_end_matches('/'),
        major
    ))
}

fn pufferfish_job_suffix(game: &str) -> Option<String> {
    let mut parts = game.split('.');
    let first = parts.next()?;
    let second = parts.next()?;
    if first == "1" {
        Some(format!("1.{second}"))
    } else {
        Some(format!("{first}.{second}"))
    }
}

/// Patch releases that the official Pufferfish Jenkins currently publishes.
/// Jenkins has no version catalog, so this keeps the one-click default from
/// selecting a Minecraft release the build line has never produced.
pub const PUFFERFISH_VERSIONS: &[&str] = &["1.21.10", "1.21.8", "1.21.7", "1.21.3"];

pub fn bungee_api_url(sources: &Sources) -> String {
    format!(
        "{}/job/BungeeCord/lastSuccessfulBuild/api/json",
        sources.bungee.trim_end_matches('/')
    )
}

pub fn buildtools_jar_url(sources: &Sources) -> String {
    sources.buildtools.clone()
}

fn stable_fill_download(builds: &FillBuilds, experimental: bool) -> Result<&FillDownload> {
    let build = builds
        .entries()
        .iter()
        .find(|build| {
            experimental
                || matches!(
                    build.channel.to_ascii_uppercase().as_str(),
                    "STABLE" | "RECOMMENDED" | ""
                )
        })
        .ok_or_else(|| {
            anyhow!(
                "No stable build is published; turn on experimental builds to use a pre-release."
            )
        })?;
    build
        .downloads
        .get("server:default")
        .or_else(|| build.downloads.values().next())
        .ok_or_else(|| anyhow!("The build has no server download."))
}

fn fill_artifact(
    project: &str,
    game: &str,
    sources: &Sources,
    experimental: bool,
) -> Result<Artifact> {
    fill_artifact_at(&sources.fill, project, game, experimental)
}

fn fill_artifact_at(base: &str, project: &str, game: &str, experimental: bool) -> Result<Artifact> {
    let mut resolved = game.to_string();
    if game == "latest" {
        let project_json: FillProject = get_json(&fill_project_url_at(base, project))?;
        let mut versions: Vec<String> = project_json.versions.into_values().flatten().collect();
        versions.retain(|version| !version.to_ascii_uppercase().contains("SNAPSHOT"));
        versions.sort_by_key(|version| numeric_key(version));
        resolved = versions
            .pop()
            .ok_or_else(|| anyhow!("{} did not publish a release version.", project))?;
    }
    let builds: FillBuilds = get_json(&fill_builds_url_at(base, project, &resolved))?;
    let download = stable_fill_download(&builds, experimental)?;
    Ok(Artifact {
        url: download.url.clone(),
        sha256: (!download.checksums.sha256.trim().is_empty())
            .then(|| download.checksums.sha256.trim().to_ascii_lowercase()),
        md5: None,
    })
}

fn purpur_artifact(game: &str, sources: &Sources) -> Result<Artifact> {
    let latest: PurpurLatest = get_json(&purpur_latest_url(sources, game))?;
    if !latest.result.trim().is_empty() && latest.result != "SUCCESS" {
        bail!("Purpur's latest {game} build is {}.", latest.result);
    }
    let build = match latest.build {
        serde_json::Value::String(value) => value,
        serde_json::Value::Number(value) => value.to_string(),
        _ => bail!("Purpur returned an invalid build number."),
    };
    Ok(Artifact {
        url: purpur_download_url(sources, game, &build),
        sha256: None,
        md5: (!latest.md5.trim().is_empty()).then(|| latest.md5.trim().to_ascii_lowercase()),
    })
}

fn jenkins_artifact(base: &JenkinsBuild, label: &str) -> Result<Artifact> {
    let artifact = base
        .artifacts
        .iter()
        .find(|artifact| {
            artifact.file_name.to_ascii_lowercase().ends_with(".jar")
                && !artifact.file_name.to_ascii_lowercase().contains("sources")
                && !artifact.file_name.to_ascii_lowercase().contains("javadoc")
        })
        .ok_or_else(|| anyhow!("{label} did not publish a server JAR."))?;
    if base.url.trim().is_empty() || artifact.relative_path.trim().is_empty() {
        bail!("{label} returned an incomplete artifact description.");
    }
    artifact_at(&base.url, artifact, label)
}

fn artifact_at(base_url: &str, artifact: &JenkinsArtifact, label: &str) -> Result<Artifact> {
    if base_url.trim().is_empty() || artifact.relative_path.trim().is_empty() {
        bail!("{label} returned an incomplete artifact description.");
    }
    Ok(Artifact {
        url: format!(
            "{}/artifact/{}",
            base_url.trim_end_matches('/'),
            artifact.relative_path
        ),
        sha256: None,
        md5: None,
    })
}

fn pufferfish_artifact(game: &str, sources: &Sources) -> Result<Artifact> {
    let history: JenkinsHistory = get_json(&pufferfish_history_url(sources, game)?)?;
    select_pufferfish(&history, game, sources)
}

fn select_pufferfish(history: &JenkinsHistory, game: &str, sources: &Sources) -> Result<Artifact> {
    let Some(suffix) = pufferfish_job_suffix(game) else {
        bail!("Pufferfish has no build line for Minecraft {game}.");
    };
    let mut newest = None;
    for build in &history.builds {
        if build.result != "SUCCESS" {
            continue;
        }
        for artifact in &build.artifacts {
            let name = artifact.file_name.to_ascii_lowercase();
            if newest.is_none() {
                newest = Some(artifact.file_name.clone());
            }
            if name.ends_with(".jar") && name.contains(&format!("-{}-", game.to_ascii_lowercase()))
            {
                return artifact_at(
                    &format!(
                        "{}/job/Pufferfish-{}/{}/",
                        sources.pufferfish.trim_end_matches('/'),
                        suffix,
                        build.number
                    ),
                    artifact,
                    "Pufferfish",
                );
            }
        }
    }
    bail!(
        "Pufferfish does not publish an exact {game} build{}. Choose a published patch version.",
        newest
            .map(|name| format!(" (newest jar is {name})"))
            .unwrap_or_default()
    )
}

fn bungee_artifact(sources: &Sources) -> Result<Artifact> {
    let build: JenkinsBuild = get_json(&bungee_api_url(sources))?;
    jenkins_artifact(&build, "BungeeCord")
}

/// Resolves the official artifact for a direct-download flavor. This never
/// writes to a server folder; callers download into staging or a temp file.
pub fn fetch_artifact(
    flavor: ServerFlavor,
    game: &str,
    sources: &Sources,
    experimental: bool,
) -> Result<Artifact> {
    match flavor {
        ServerFlavor::Paper => fill_artifact("paper", game, sources, experimental),
        ServerFlavor::Folia => fill_artifact("folia", game, sources, experimental),
        ServerFlavor::Purpur => purpur_artifact(game, sources),
        ServerFlavor::Pufferfish => pufferfish_artifact(game, sources),
        ServerFlavor::Leaf => fill_artifact_at(&sources.leaf, "leaf", game, experimental),
        ServerFlavor::Velocity => fill_artifact("velocity", game, sources, experimental),
        ServerFlavor::BungeeCord => bungee_artifact(sources),
        ServerFlavor::SpongeVanilla => sponge_artifact(game, sources),
        _ => bail!("{} is not a direct-download source.", flavor.label()),
    }
}

fn sha256_file(path: &Path) -> Result<String> {
    let bytes = fs::read(path)?;
    Ok(minecraft::sha256_hex(&bytes))
}

fn verify_artifact(path: &Path, artifact: &Artifact) -> Result<()> {
    if let Some(expected) = &artifact.sha256 {
        let actual = sha256_file(path)?;
        if !actual.eq_ignore_ascii_case(expected) {
            bail!(
                "checksum mismatch for {}: expected SHA-256 {expected}, got {actual}",
                artifact.url
            );
        }
    } else if let Some(expected) = &artifact.md5 {
        let actual = md5_file(path)?;
        if !actual.eq_ignore_ascii_case(expected) {
            bail!(
                "checksum mismatch for {}: expected MD5 {expected}, got {actual}",
                artifact.url
            );
        }
    }
    minecraft::validate_server_jar(path)
}

pub fn download_artifact(
    artifact: &Artifact,
    target: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<()> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let name = target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "server.jar".to_string());
    let temp = target.with_file_name(format!(".{name}.crafthost-download"));
    let _ = fs::remove_file(&temp);
    progress(0.02, "Downloading the selected server build");
    minecraft::download_to_limited_cancellable(
        &artifact.url,
        &temp,
        Some(MAX_SERVER_BYTES),
        cancel,
        &mut |fraction, note| progress(0.02 + fraction * 0.88, note),
    )
    .inspect_err(|_| {
        let _ = fs::remove_file(&temp);
    })?;
    progress(0.93, "Checking the download");
    if let Err(error) = verify_artifact(&temp, artifact) {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    let _ = fs::remove_file(target);
    fs::rename(&temp, target).with_context(|| {
        format!(
            "could not move the verified download to {}",
            target.display()
        )
    })?;
    progress(0.98, "Server jar verified");
    Ok(())
}

pub fn proxy_config_text(
    flavor: ServerFlavor,
    port: u16,
    motd: &str,
    players: u32,
) -> Result<String> {
    let motd = motd.replace('\\', "\\\\").replace('\n', " ");
    let velocity_motd = motd.replace('"', "\\\"");
    let bungee_motd = motd.replace('\'', "''");
    match flavor {
        ServerFlavor::Velocity => Ok(format!(
            "# Generated by Crafthost. This is a proxy, not a Minecraft world.\n\
config-version = \"2.7\"\n\
bind = \"0.0.0.0:{port}\"\n\
motd = \"{velocity_motd}\"\n\
show-max-players = {players}\n\
online-mode = true\n\
player-info-forwarding-mode = \"modern\"\n\
servers = {{ }}\n\
try = []\n"
        )),
        ServerFlavor::BungeeCord => Ok(format!(
            "# Generated by Crafthost. This is a proxy, not a Minecraft world.\n\
listeners:\n\
- query_port: 25577\n\
  motd: '{bungee_motd}'\n\
  priorities: []\n\
  bind_local_address: true\n\
  host: '0.0.0.0:{port}'\n\
  max_players: {players}\n\
  tab_size: 60\n\
  force_default_server: false\n\
  proxy_protocol: false\n\
  ping_passthrough: false\n\
groups: {{}}\n\
connection_throttle: -1\n"
        )),
        _ => bail!("{} is not a proxy.", flavor.label()),
    }
}

/// Required release for BuildTools. BuildTools itself is a Java program, but
/// the compiler needs the same runtime as the target version.
pub fn buildtools_java(game: &str) -> u32 {
    crate::loader::required_java_for_game(game)
}

pub fn git_available() -> bool {
    std::process::Command::new("git")
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

pub trait BuildToolsRunner: Send + Sync {
    fn run(
        &self,
        java: &str,
        jar: &Path,
        args: &[String],
        cwd: &Path,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(f32, &str),
    ) -> Result<(), String>;
}

pub struct ProcessBuildToolsRunner;

impl BuildToolsRunner for ProcessBuildToolsRunner {
    fn run(
        &self,
        java: &str,
        jar: &Path,
        args: &[String],
        cwd: &Path,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(f32, &str),
    ) -> Result<(), String> {
        let git = std::process::Command::new("git")
            .arg("--version")
            .stdin(Stdio::null())
            .output()
            .map_err(|error| format!("BuildTools needs Git on PATH: {error}"))?;
        if !git.status.success() {
            return Err("BuildTools needs Git on PATH; `git --version` failed.".to_string());
        }
        let log_path = cwd.join("buildtools.crafthost.log");
        let log = fs::File::create(&log_path)
            .map_err(|error| format!("could not create the BuildTools log: {error}"))?;
        let errors = log
            .try_clone()
            .map_err(|error| format!("could not create the BuildTools log: {error}"))?;
        let mut command = minecraft::command(java);
        command
            .arg("-jar")
            .arg(jar)
            .args(args)
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(errors));
        let mut child = command
            .spawn()
            .map_err(|error| format!("could not start BuildTools: {error}"))?;
        let started = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => return Ok(()),
                Ok(Some(status)) => {
                    let tail = read_tail(&log_path);
                    let detail = if tail.is_empty() {
                        String::new()
                    } else {
                        format!("\n{tail}")
                    };
                    return Err(format!("BuildTools exited with {status}.{detail}"));
                }
                Ok(None) if cancel.load(Ordering::SeqCst) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(
                        "BuildTools was cancelled; the staging folder was removed".to_string()
                    );
                }
                Ok(None) if started.elapsed() > BUILD_TIMEOUT => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!(
                        "BuildTools timed out after 60 minutes{}",
                        read_tail(&log_path)
                    ));
                }
                Ok(None) => {
                    let tail = read_tail(&log_path);
                    if !tail.is_empty() {
                        progress(0.55, &format!("BuildTools: {tail}"));
                    }
                    std::thread::sleep(Duration::from_millis(250));
                }
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("could not wait for BuildTools: {error}"));
                }
            }
        }
    }
}

fn read_tail(path: &Path) -> String {
    let Ok(bytes) = fs::read(path) else {
        return String::new();
    };
    let start = bytes.len().saturating_sub(16384);
    let text = String::from_utf8_lossy(&bytes[start..]);
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    // A Java stack trace ends with `at ...` frames, which say nothing about the
    // failure. Pick the last real message (for example the exception line).
    let meaningful = lines
        .iter()
        .rev()
        .find(|line| {
            let lower = line.to_ascii_lowercase();
            !lower.starts_with("at ")
                && !lower.starts_with("suppressed:")
                && !(lower.starts_with("... ") && lower.ends_with(" more"))
        })
        .or_else(|| lines.last())
        .copied()
        .unwrap_or("");
    meaningful
        .chars()
        .take(400)
        .collect::<String>()
        .trim()
        .to_string()
}

/// Builds or reuses one Spigot/CraftBukkit jar outside every server folder.
/// The cache is keyed by software and exact Minecraft version, so later servers
/// never rebuild or copy an unverified output.
#[allow(clippy::too_many_arguments)]
pub fn buildtools_build(
    flavor: ServerFlavor,
    game: &str,
    java: &str,
    cache_root: &Path,
    sources: &Sources,
    cancel: &AtomicBool,
    runner: &dyn BuildToolsRunner,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<PathBuf> {
    if !flavor.is_buildtools() {
        bail!("{} is not built with BuildTools.", flavor.label());
    }
    let cache = cache_root
        .join(flavor.software())
        .join(format!("{game}.jar"));
    if cache.is_file() && minecraft::validate_server_jar(&cache).is_ok() {
        progress(0.90, "Using the cached BuildTools server jar");
        return Ok(cache);
    }
    if cancel.load(Ordering::SeqCst) {
        bail!("BuildTools was cancelled");
    }
    fs::create_dir_all(cache_root)?;
    let tools = cache_root.join("BuildTools.jar");
    if !tools.is_file() {
        progress(0.03, "Downloading the official BuildTools");
        let artifact = Artifact {
            url: buildtools_jar_url(sources),
            sha256: None,
            md5: None,
        };
        download_artifact(&artifact, &tools, cancel, &mut |fraction, note| {
            progress(0.03 + fraction * 0.12, note)
        })?;
    } else {
        minecraft::validate_server_jar(&tools).context("the cached BuildTools.jar is invalid")?;
    }
    let workspace = cache_root.join(format!(
        ".build-{}-{}",
        flavor.software().to_ascii_lowercase(),
        game.replace(['/', '\\'], "_")
    ));
    let _ = fs::remove_dir_all(&workspace);
    fs::create_dir_all(&workspace)?;
    let compile = if flavor == ServerFlavor::Bukkit {
        "craftbukkit"
    } else {
        "spigot"
    };
    let args = vec![
        "--rev".to_string(),
        game.to_string(),
        "--compile".to_string(),
        compile.to_string(),
    ];
    progress(0.18, "Preparing the BuildTools workspace");
    if let Err(error) = runner.run(
        java,
        &tools,
        &args,
        &workspace,
        cancel,
        &mut |fraction, note| progress(fraction, note),
    ) {
        // Keep the full BuildTools log after the workspace is removed so the
        // real failure can still be inspected and reported.
        let saved_log = cache_root.join(format!(
            "{}-{}-buildtools.log",
            flavor.software().to_ascii_lowercase(),
            game.replace(['/', '\\'], "_")
        ));
        let log_path = workspace.join("buildtools.crafthost.log");
        let saved = log_path.is_file() && fs::copy(&log_path, &saved_log).is_ok();
        let _ = fs::remove_dir_all(&workspace);
        if saved {
            return Err(anyhow!(
                "{error}\nThe full BuildTools log was saved to {}.",
                saved_log.display()
            ));
        }
        return Err(anyhow!(error));
    }
    if cancel.load(Ordering::SeqCst) {
        let _ = fs::remove_dir_all(&workspace);
        bail!("BuildTools was cancelled");
    }
    let Some(built) = find_built_jar(&workspace, compile) else {
        let message = format!(
            "BuildTools finished without a {compile} server jar. Check the BuildTools log in {}.",
            workspace.display()
        );
        let _ = fs::remove_dir_all(&workspace);
        bail!(message);
    };
    if let Err(error) = minecraft::validate_server_jar(&built) {
        let _ = fs::remove_dir_all(&workspace);
        return Err(error).context("BuildTools produced an invalid server jar");
    }
    if let Some(parent) = cache.parent() {
        fs::create_dir_all(parent)?;
    }
    let temp = cache.with_extension("jar.part");
    let _ = fs::remove_file(&temp);
    fs::copy(&built, &temp).context("could not cache the BuildTools server jar")?;
    minecraft::validate_server_jar(&temp)?;
    let _ = fs::remove_file(&cache);
    fs::rename(&temp, &cache).context("could not publish the cached BuildTools server jar")?;
    let _ = fs::remove_dir_all(&workspace);
    progress(0.92, "BuildTools server jar cached");
    Ok(cache)
}

fn find_built_jar(root: &Path, kind: &str) -> Option<PathBuf> {
    let mut pending = vec![root.to_path_buf()];
    let mut candidates = Vec::new();
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir).ok()?.flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
                continue;
            }
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if name.eq_ignore_ascii_case("BuildTools.jar")
                || !name.to_ascii_lowercase().ends_with(".jar")
                || !name.to_ascii_lowercase().starts_with(kind)
                || name.to_ascii_lowercase().contains("sources")
                || name.to_ascii_lowercase().contains("javadoc")
            {
                continue;
            }
            candidates.push(path);
        }
    }
    candidates.sort();
    candidates.pop()
}

pub struct Prepared {
    staging: PathBuf,
    config: ServerConfig,
    committed: bool,
}

impl Prepared {
    pub fn path(&self) -> &Path {
        &self.staging
    }

    pub fn commit(mut self) -> Result<ServerConfig> {
        let target = self.config.dir.clone();
        if target.exists() {
            if !target.is_dir() {
                bail!("The server folder is not a directory.");
            }
            if fs::read_dir(&target)?.next().is_some() {
                bail!("The server folder is no longer empty.");
            }
            fs::remove_dir(&target)?;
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

pub fn configured_port(dir: &Path, software: &str) -> u16 {
    if software == minecraft::SOFTWARE_PUMPKIN {
        if let Ok(text) = fs::read_to_string(dir.join("pumpkin.toml")) {
            let mut in_java = false;
            for line in text.lines() {
                let line = line.trim();
                if line.starts_with('[') {
                    in_java = line == "[networking.java]";
                    continue;
                }
                if !in_java {
                    continue;
                }
                if let Some(rest) = line.strip_prefix("address = ") {
                    if let Some((_, port)) = rest.trim_matches('"').rsplit_once(':') {
                        if let Ok(port) = port.parse::<u16>() {
                            if port > 0 {
                                return port;
                            }
                        }
                    }
                }
            }
        }
        25565
    } else {
        minecraft::Properties::load(dir).port()
    }
}

pub fn pumpkin_config_text(port: u16, motd: &str, players: u32, world: &str) -> String {
    let escaped_motd = motd
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', " ");
    format!(
        "# Generated by Crafthost for Pumpkin.\n\
default_level_name = \"{world}\"\n\
\n\
[logging]\nenabled = true\nfile = \"latest.log\"\n\
\n\
[networking.java]\nenabled = true\naddress = \"0.0.0.0:{port}\"\nmax_players = {players}\nmotd = \"{escaped_motd}\"\n\
\n\
[networking.bedrock]\nenabled = false\n"
    )
}

pub fn write_pumpkin_config(
    dir: &Path,
    port: u16,
    motd: &str,
    players: u32,
    world: &str,
) -> Result<()> {
    fs::write(
        dir.join("pumpkin.toml"),
        pumpkin_config_text(port, motd, players, world),
    )?;
    Ok(())
}

/// Stages a direct fork, proxy, or BuildTools creation. No file lands in the
/// target folder until `Prepared::commit` succeeds.
#[allow(clippy::too_many_arguments)]
pub fn prepare(
    flavor: ServerFlavor,
    game: &str,
    target: &Path,
    port: u16,
    motd: &str,
    players: u32,
    mut config: ServerConfig,
    java: Option<String>,
    sources: &Sources,
    cache_root: &Path,
    experimental: bool,
    cancel: &AtomicBool,
    runner: &dyn BuildToolsRunner,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<Prepared> {
    if !flavor.uses_staged_create() {
        bail!("{} is not a staged creation type.", flavor.label());
    }
    let parent = target
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)
        .map_err(|error| anyhow::anyhow!(crate::platform::write_error(parent, &error)))?;
    let staging = parent.join(format!(".crafthost-create-{}", config.id));
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir(&staging)
        .map_err(|error| anyhow::anyhow!(crate::platform::write_error(&staging, &error)))?;
    let mut prepared = Prepared {
        staging: staging.clone(),
        config: config.clone(),
        committed: false,
    };
    config.dir = target.to_path_buf();
    config.version = game.to_string();
    config.software = flavor.software().to_string();
    config.jar.clear();
    config.launch_args.clear();
    if flavor.is_proxy() {
        config.server_args.clear();
    }
    prepared.config = config.clone();
    if flavor.is_proxy() {
        let text = proxy_config_text(flavor, port, motd, players)?;
        let name = if flavor == ServerFlavor::Velocity {
            "velocity.toml"
        } else {
            "config.yml"
        };
        fs::write(staging.join(name), text)?;
        let jar = if flavor == ServerFlavor::Velocity {
            "velocity.jar"
        } else {
            "BungeeCord.jar"
        };
        let artifact = fetch_artifact(flavor, game, sources, experimental)?;
        download_artifact(&artifact, &staging.join(jar), cancel, progress)?;
        config.jar = jar.to_string();
        config.launch_args.clear();
        prepared.config = config;
        progress(1.0, "Proxy jar verified");
        return Ok(prepared);
    }
    if flavor.is_buildtools() {
        let java = java.ok_or_else(|| anyhow!("BuildTools needs the managed Java runtime."))?;
        progress(0.02, "Preparing the BuildTools build");
        let built = buildtools_build(
            flavor, game, &java, cache_root, sources, cancel, runner, progress,
        )?;
        let jar = staging.join("server.jar");
        fs::copy(&built, &jar)?;
        minecraft::validate_server_jar(&jar)?;
        config.jar = "server.jar".to_string();
        config.launch_args.clear();
        prepared.config = config;
        progress(1.0, "BuildTools server jar ready");
        return Ok(prepared);
    }
    if flavor.is_native_binary() {
        let artifact = fetch_pumpkin_artifact(sources)?;
        let binary = pumpkin_binary_name();
        download_pumpkin_binary(&artifact, &staging.join(binary), cancel, progress)?;
        write_pumpkin_config(&staging, port, motd, players, "world")?;
        config.jar = binary.to_string();
        config.launch_args.clear();
        prepared.config = config;
        progress(1.0, "Server binary verified");
        return Ok(prepared);
    }
    let artifact = fetch_artifact(flavor, game, sources, experimental)?;
    let jar = staging.join("server.jar");
    download_artifact(&artifact, &jar, cancel, progress)?;
    config.jar = "server.jar".to_string();
    config.launch_args.clear();
    prepared.config = config;
    progress(1.0, "Server jar verified");
    Ok(prepared)
}

/// Geyser is a plugin on Bukkit/Paper-family servers and the two proxies, and a
/// mod on Fabric/Forge/NeoForge. Vanilla cannot load either, so the UI explains
/// that instead of putting a jar where it will never load.
pub fn geyser_compatible(flavor: ServerFlavor) -> bool {
    matches!(
        flavor,
        ServerFlavor::Paper
            | ServerFlavor::Spigot
            | ServerFlavor::Bukkit
            | ServerFlavor::Purpur
            | ServerFlavor::Pufferfish
            | ServerFlavor::Leaf
            | ServerFlavor::Folia
            | ServerFlavor::Velocity
            | ServerFlavor::BungeeCord
            | ServerFlavor::Fabric
            | ServerFlavor::Forge
            | ServerFlavor::NeoForge
    )
}

fn geyser_platform(flavor: ServerFlavor) -> Result<(&'static str, &'static str, &'static str)> {
    match flavor {
        ServerFlavor::Velocity => Ok(("Geyser-Velocity", "velocity", "plugins")),
        ServerFlavor::BungeeCord => Ok(("Geyser-BungeeCord", "bungeecord", "plugins")),
        ServerFlavor::Paper
        | ServerFlavor::Spigot
        | ServerFlavor::Bukkit
        | ServerFlavor::Purpur
        | ServerFlavor::Pufferfish
        | ServerFlavor::Leaf
        | ServerFlavor::Folia => Ok(("Geyser-Spigot", "paper", "plugins")),
        ServerFlavor::Fabric => Ok(("Geyser-Fabric", "fabric", "mods")),
        ServerFlavor::Forge => Ok(("Geyser-Forge", "forge", "mods")),
        ServerFlavor::NeoForge => Ok(("Geyser-NeoForge", "neoforge", "mods")),
        _ => bail!(
            "Geyser cannot be installed as a plugin on {}.",
            flavor.label()
        ),
    }
}

/// The JAR and its generated platform config live under `plugins/` (or `mods/`
/// for loader servers). Kept separate from the network path so placement can be
/// tested offline.
pub fn geyser_install_path(
    dir: &Path,
    flavor: ServerFlavor,
    filename: &str,
) -> Result<(PathBuf, PathBuf)> {
    let (platform, _, root) = geyser_platform(flavor)?;
    let content = dir.join(root);
    let config_root = if root == "mods" {
        dir.join("config")
    } else {
        content.clone()
    };
    Ok((
        content.join(filename),
        config_root.join(platform).join("config.yml"),
    ))
}

#[derive(Deserialize)]
struct ModrinthVersion {
    #[serde(default)]
    files: Vec<ModrinthFile>,
}

#[derive(Deserialize)]
struct ModrinthFile {
    url: String,
    filename: String,
    #[serde(default)]
    primary: bool,
    #[serde(default)]
    hashes: HashMap<String, String>,
}

pub fn geyser_versions_url(sources: &Sources, game: &str, loader: &str) -> String {
    format!(
        "{}/project/geyser/version?game_versions=%5B%22{}%22%5D&loaders=%5B%22{}%22%5D",
        sources.modrinth.trim_end_matches('/'),
        game,
        loader
    )
}

/// Downloads Geyser into a temporary sibling path, verifies it is a JAR, and
/// only then places it under `plugins/` with a Bedrock port config.
pub fn install_geyser(
    dir: &Path,
    flavor: ServerFlavor,
    game: &str,
    bedrock_port: u16,
    sources: &Sources,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<()> {
    if bedrock_port == 0 {
        bail!("Choose a Bedrock UDP port.");
    }
    let (_, loader, _) = geyser_platform(flavor)?;
    progress(0.02, "Finding the official Geyser plugin");
    let versions: Vec<ModrinthVersion> = get_json(&geyser_versions_url(sources, game, loader))?;
    let file = versions
        .iter()
        .flat_map(|version| version.files.iter())
        .find(|file| file.primary && file.filename.to_ascii_lowercase().ends_with(".jar"))
        .or_else(|| {
            versions
                .iter()
                .flat_map(|version| version.files.iter())
                .find(|file| file.filename.to_ascii_lowercase().ends_with(".jar"))
        })
        .ok_or_else(|| anyhow!("No Geyser build is published for {game} on {loader}."))?;
    let temp = dir.parent().unwrap_or_else(|| Path::new(".")).join(format!(
        ".crafthost-geyser-{}-{}",
        std::process::id(),
        bedrock_port
    ));
    let _ = fs::remove_dir_all(&temp);
    fs::create_dir_all(&temp)?;
    let downloaded = temp.join(&file.filename);
    progress(0.10, "Downloading Geyser from Modrinth");
    minecraft::download_to_limited_cancellable(
        &file.url,
        &downloaded,
        Some(64 * 1024 * 1024),
        cancel,
        &mut |fraction, note| progress(0.10 + fraction * 0.70, note),
    )
    .inspect_err(|_| {
        let _ = fs::remove_dir_all(&temp);
    })?;
    if let Some(expected) = file.hashes.get("sha1") {
        let actual = sha1_file(&downloaded)?;
        if !actual.eq_ignore_ascii_case(expected) {
            let _ = fs::remove_dir_all(&temp);
            bail!("Geyser SHA-1 mismatch: expected {expected}, got {actual}");
        }
    }
    if !crate::catalog::is_jar_archive(&downloaded) {
        let _ = fs::remove_dir_all(&temp);
        bail!("Modrinth did not return a valid Geyser plugin JAR.");
    }
    let (destination, config_path) = geyser_install_path(dir, flavor, &file.filename)?;
    let content = destination
        .parent()
        .ok_or_else(|| anyhow!("Geyser destination has no parent folder."))?;
    fs::create_dir_all(content)?;
    fs::copy(&downloaded, &destination)?;
    let platform_dir = config_path
        .parent()
        .ok_or_else(|| anyhow!("Geyser platform config has no parent folder."))?;
    fs::create_dir_all(platform_dir)?;
    fs::write(&config_path, format!("bedrock:\n  port: {bedrock_port}\n"))?;
    let _ = fs::remove_dir_all(&temp);
    progress(1.0, "Geyser plugin installed");
    Ok(())
}

fn md5_file(path: &Path) -> Result<String> {
    let bytes = fs::read(path)?;
    Ok(md5_hex(&bytes))
}

fn sha1_file(path: &Path) -> Result<String> {
    Ok(sha1_hex(&fs::read(path)?))
}

/// Dependency-free SHA-1 for Modrinth's published artifact hash. Used only for
/// download integrity; new source authentication does not rely on it.
fn sha1_hex(bytes: &[u8]) -> String {
    let mut message = bytes.to_vec();
    let bit_len = (bytes.len() as u64).wrapping_mul(8);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_be_bytes());
    let mut h = [
        0x67452301u32,
        0xefcdab89,
        0x98badcfe,
        0x10325476,
        0xc3d2e1f0,
    ];
    for block in message.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for (i, chunk) in block.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, word) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5a827999),
                20..=39 => (b ^ c ^ d, 0x6ed9eba1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1bbcdc),
                _ => (b ^ c ^ d, 0xca62c1d6),
            };
            let next = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = next;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    h.iter().map(|value| format!("{value:08x}")).collect()
}

/// Dependency-free MD5 for Purpur's published legacy checksum. It is only used
/// for integrity comparison, never as a security primitive.
fn md5_hex(bytes: &[u8]) -> String {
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
    let mut message = bytes.to_vec();
    let bit_len = (bytes.len() as u64).wrapping_mul(8);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_le_bytes());
    let mut a0 = 0x67452301u32;
    let mut b0 = 0xefcdab89u32;
    let mut c0 = 0x98badcfeu32;
    let mut d0 = 0x10325476u32;
    for block in message.as_chunks::<64>().0 {
        let mut m = [0u32; 16];
        for (i, chunk) in block.as_chunks::<4>().0.iter().enumerate() {
            m[i] = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | (!b & d), i),
                16..=31 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let next = a
                .wrapping_add(f)
                .wrapping_add(K[i])
                .wrapping_add(m[g])
                .rotate_left(S[i])
                .wrapping_add(b);
            a = d;
            d = c;
            c = b;
            b = next;
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }
    let mut out = String::with_capacity(32);
    for value in [a0, b0, c0, d0] {
        for byte in value.to_le_bytes() {
            out.push_str(&format!("{byte:02x}"));
        }
    }
    out
}

fn numeric_key(value: &str) -> Vec<u64> {
    value
        .split(['.', '-', '+'])
        .map(|part| part.parse::<u64>().unwrap_or(0))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    struct FakeBuildTools {
        calls: std::sync::Mutex<Vec<Vec<String>>>,
    }

    impl BuildToolsRunner for FakeBuildTools {
        fn run(
            &self,
            _java: &str,
            _jar: &Path,
            args: &[String],
            cwd: &Path,
            cancel: &AtomicBool,
            progress: &mut dyn FnMut(f32, &str),
        ) -> Result<(), String> {
            assert!(!cancel.load(Ordering::SeqCst));
            self.calls.lock().unwrap().push(args.to_vec());
            progress(0.60, "fake BuildTools compiling");
            write_fake_jar(&cwd.join("spigot-1.21.4-R0.1-SNAPSHOT.jar"));
            Ok(())
        }
    }

    struct FailingBuildTools;

    impl BuildToolsRunner for FailingBuildTools {
        fn run(
            &self,
            _java: &str,
            _jar: &Path,
            _args: &[String],
            cwd: &Path,
            _cancel: &AtomicBool,
            _log: &mut dyn FnMut(f32, &str),
        ) -> std::result::Result<(), String> {
            fs::write(cwd.join("buildtools.log"), "failed").unwrap();
            Err("BuildTools exited with status 1".to_string())
        }
    }

    fn write_fake_jar(path: &Path) {
        let file = fs::File::create(path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        zip.start_file(
            "META-INF/MANIFEST.MF",
            zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored),
        )
        .unwrap();
        zip.write_all(&vec![b'x'; 4096]).unwrap();
        zip.finish().unwrap();
    }

    #[test]
    fn md5_matches_known_vectors() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
    }

    #[test]
    fn sha1_matches_known_vectors() {
        assert_eq!(sha1_hex(b""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(sha1_hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
    }

    #[test]
    fn fill_urls_and_stable_selection_are_explicit() {
        let sources = Sources::default();
        assert_eq!(
            fill_builds_url_at(&sources.fill, "paper", "1.21.4"),
            "https://fill.papermc.io/v3/projects/paper/versions/1.21.4/builds"
        );
        let builds = serde_json::from_str::<FillBuilds>(
            r#"{"builds":[{"id":9,"channel":"BETA","downloads":{"server:default":{"url":"beta","checksums":{"sha256":"aa"}}}},{"id":8,"channel":"STABLE","downloads":{"server:default":{"url":"stable","checksums":{"sha256":"bb"}}}}]}"#,
        )
        .unwrap();
        assert_eq!(stable_fill_download(&builds, false).unwrap().url, "stable");
        assert_eq!(stable_fill_download(&builds, true).unwrap().url, "beta");
        let live_shape: FillBuilds = serde_json::from_str(
            r#"[{"id":232,"channel":"STABLE","downloads":{"server:default":{"url":"live","checksums":{"sha256":"cc"}}}}]"#,
        )
        .unwrap();
        assert_eq!(
            stable_fill_download(&live_shape, false).unwrap().url,
            "live",
            "Fill v3 returns a bare build array"
        );
    }

    #[test]
    fn every_new_source_builds_its_official_url() {
        let sources = Sources::default();
        assert_eq!(
            purpur_latest_url(&sources, "1.21.8"),
            "https://api.purpurmc.org/v2/purpur/1.21.8/latest"
        );
        assert!(pufferfish_history_url(&sources, "1.21.8")
            .unwrap()
            .contains("tree=builds"));
        assert_eq!(
            fill_builds_url_at(&sources.leaf, "leaf", "1.21.8"),
            "https://dl.leafmc.one/v3/projects/leaf/versions/1.21.8/builds"
        );
        assert_eq!(
            bungee_api_url(&sources),
            "https://ci.md-5.net/job/BungeeCord/lastSuccessfulBuild/api/json"
        );
        assert_eq!(
            purpur_versions_url(&sources),
            "https://api.purpurmc.org/v2/purpur"
        );
        assert_eq!(
            spigot_versions_url(&sources),
            "https://hub.spigotmc.org/versions/"
        );
        assert!(buildtools_jar_url(&sources).ends_with("BuildTools.jar"));
        assert_eq!(
            parse_spigot_versions(
                r#"<a href="latest.json">latest</a><a href="1.21.8.json">a</a><a href="26.3.json">b</a>"#
            ),
            vec!["1.21.8".to_string(), "26.3".to_string()]
        );
    }

    #[test]
    fn artifacts_parse_their_published_metadata() {
        let sources = Sources::default();
        let purpur: PurpurLatest =
            serde_json::from_str(r#"{"build":2497,"result":"SUCCESS","md5":"ABCDEF"}"#).unwrap();
        assert_eq!(purpur.build.to_string(), "2497");
        assert_eq!(purpur.md5, "ABCDEF");
        let jenkins: JenkinsBuild = serde_json::from_str(
            r#"{"url":"https://ci.example/job/X/1/","artifacts":[{"fileName":"server.jar","relativePath":"build/libs/server.jar"}]}"#,
        )
        .unwrap();
        assert_eq!(
            jenkins_artifact(&jenkins, "X").unwrap().url,
            "https://ci.example/job/X/1/artifact/build/libs/server.jar"
        );
        let leaf: FillBuilds = serde_json::from_str(
            r#"[{"id":175,"channel":"ALPHA","downloads":{"server:default":{"name":"leaf-1.21.8-175.jar","checksums":{"sha256":"aa"},"size":1,"url":"https://dl-data.leafmc.one/leaf/1.21.8/175/leaf-1.21.8-175.jar"}}},{"id":100,"channel":"STABLE","downloads":{"server:default":{"name":"leaf-1.21.8-100.jar","checksums":{"sha256":"bb"},"size":1,"url":"https://dl-data.leafmc.one/leaf/1.21.8/100/leaf-1.21.8-100.jar"}}}]"#,
        )
        .unwrap();
        assert_eq!(
            stable_fill_download(&leaf, false).unwrap().url,
            "https://dl-data.leafmc.one/leaf/1.21.8/100/leaf-1.21.8-100.jar",
            "Leaf v3 exposes the same stable build array as Fill"
        );
        let history: JenkinsHistory = serde_json::from_str(
            r#"{"builds":[{"number":39,"result":"SUCCESS","artifacts":[{"fileName":"pufferfish-paperclip-1.21.10-R0.1-SNAPSHOT.jar","relativePath":"a/1.21.10.jar"}]},{"number":30,"result":"SUCCESS","artifacts":[{"fileName":"pufferfish-paperclip-1.21.8-R0.1-SNAPSHOT.jar","relativePath":"a/1.21.8.jar"}]}]}"#,
        )
        .unwrap();
        let selected = select_pufferfish(&history, "1.21.8", &sources).unwrap();
        assert_eq!(
            selected.url, "https://ci.pufferfish.host/job/Pufferfish-1.21/30/artifact/a/1.21.8.jar",
            "the exact selected patch must win over the newest line build"
        );
        let _ = sources;
    }

    #[test]
    fn source_catalog_separates_stable_from_experimental_only_versions() {
        let catalog = catalog_from_checks(vec![
            ("1.21.8".to_string(), true, true),
            ("26.3-rc-3".to_string(), false, true),
            ("1.21.5".to_string(), false, false),
        ]);
        assert_eq!(catalog.stable, vec!["1.21.8"]);
        assert_eq!(catalog.experimental, vec!["1.21.8", "26.3-rc-3"]);
        assert!(
            !catalog.stable.iter().any(|version| version == "26.3-rc-3"),
            "a pre-release cannot leak into the stable picker"
        );
    }

    #[test]
    fn fill_catalog_queries_each_version_and_keeps_pre_releases_experimental() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            for _ in 0..6 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0u8; 4096];
                let read = stream.read(&mut request).unwrap_or(0);
                let request = String::from_utf8_lossy(&request[..read]);
                let body = if request.starts_with("GET /v3/projects/paper ") {
                    r#"{"versions":{"1.21":["1.21.8","26.3-rc-3","1.21.5"]}}"#
                } else if request.contains("/versions/1.21.8/builds?channel=STABLE") {
                    r#"[{"channel":"STABLE","downloads":{"server:default":{"url":"https://example.invalid/stable.jar"}}}]"#
                } else if request.contains("/versions/26.3-rc-3/builds?channel=STABLE") {
                    "[]"
                } else if request.contains("/versions/26.3-rc-3/builds") {
                    r#"[{"channel":"ALPHA","downloads":{"server:default":{"url":"https://example.invalid/alpha.jar"}}}]"#
                } else if request.contains("/versions/1.21.5/builds") {
                    "[]"
                } else {
                    panic!("unexpected catalog request: {request}");
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                stream.write_all(response.as_bytes()).unwrap();
            }
        });
        let sources = Sources {
            fill: format!("{base}/v3"),
            ..Sources::default()
        };
        let catalog = fill_catalog(&sources.fill, "paper", true).expect("fake Fill catalog");
        server.join().unwrap();
        assert_eq!(catalog.stable, vec!["1.21.8"]);
        assert_eq!(catalog.experimental, vec!["1.21.8", "26.3-rc-3"]);
    }

    #[test]
    fn proxy_configs_use_the_chosen_port_and_no_server_properties() {
        let velocity = proxy_config_text(ServerFlavor::Velocity, 25580, "A proxy", 30).unwrap();
        assert!(velocity.contains("bind = \"0.0.0.0:25580\""));
        assert!(!velocity.contains("server-port"));
        let bungee = proxy_config_text(ServerFlavor::BungeeCord, 25581, "A proxy", 30).unwrap();
        assert!(bungee.contains("host: '0.0.0.0:25581'"));
        assert!(!bungee.contains("server-port"));
        assert!(proxy_config_text(ServerFlavor::Paper, 1, "x", 1).is_err());
    }

    #[test]
    fn geyser_supports_plugins_and_loader_mods() {
        assert!(geyser_compatible(ServerFlavor::Paper));
        assert!(geyser_compatible(ServerFlavor::Velocity));
        assert!(geyser_compatible(ServerFlavor::Fabric));
        assert!(geyser_compatible(ServerFlavor::Forge));
        assert!(geyser_compatible(ServerFlavor::NeoForge));
        assert!(!geyser_compatible(ServerFlavor::Vanilla));
        assert!(!geyser_compatible(ServerFlavor::Quilt));
        assert_eq!(
            geyser_platform(ServerFlavor::BungeeCord).unwrap().0,
            "Geyser-BungeeCord"
        );
        let temp = std::env::temp_dir().join("crafthost-geyser-path-test");
        let (jar, config) =
            geyser_install_path(&temp, ServerFlavor::Paper, "Geyser-Spigot.jar").unwrap();
        assert_eq!(jar, temp.join("plugins/Geyser-Spigot.jar"));
        assert_eq!(config, temp.join("plugins/Geyser-Spigot/config.yml"));
        let (jar, config) =
            geyser_install_path(&temp, ServerFlavor::Fabric, "Geyser-Fabric.jar").unwrap();
        assert_eq!(jar, temp.join("mods/Geyser-Fabric.jar"));
        assert_eq!(config, temp.join("config/Geyser-Fabric/config.yml"));
    }

    #[test]
    fn geyser_download_is_hashed_and_placed_with_the_bedrock_port() {
        let root = std::env::temp_dir().join(format!(
            "crafthost-geyser-install-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let server_dir = root.join("server");
        fs::create_dir_all(&server_dir).unwrap();
        let source = root.join("geyser.jar");
        write_fake_jar(&source);
        let bytes = fs::read(&source).unwrap();
        let sha1 = sha1_hex(&bytes);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0u8; 4096];
                let read = stream.read(&mut request).unwrap_or(0);
                let request = String::from_utf8_lossy(&request[..read]);
                let body = if request.contains("/project/geyser/version") {
                    format!(
                        "[{{\"files\":[{{\"url\":\"http://127.0.0.1:{port}/geyser.jar\",\"filename\":\"Geyser-Spigot.jar\",\"primary\":true,\"hashes\":{{\"sha1\":\"{sha1}\"}}}}]}}]"
                    )
                    .into_bytes()
                } else {
                    bytes.clone()
                };
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                stream.write_all(header.as_bytes()).unwrap();
                stream.write_all(&body).unwrap();
            }
        });
        let sources = Sources {
            modrinth: format!("http://127.0.0.1:{port}"),
            ..Default::default()
        };
        let cancel = AtomicBool::new(false);
        install_geyser(
            &server_dir,
            ServerFlavor::Paper,
            "1.21.4",
            19132,
            &sources,
            &cancel,
            &mut |_, _| {},
        )
        .expect("Geyser install");
        assert!(server_dir.join("plugins/Geyser-Spigot.jar").is_file());
        let config =
            fs::read_to_string(server_dir.join("plugins/Geyser-Spigot/config.yml")).unwrap();
        assert!(config.contains("port: 19132"));
        server.join().unwrap();
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn buildtools_java_follows_legacy_and_modern_versions() {
        assert_eq!(buildtools_java("1.12.2"), 8);
        assert_eq!(buildtools_java("1.16.5"), 8);
        assert_eq!(buildtools_java("1.21.4"), 21);
    }

    #[test]
    fn buildtools_phase_machine_uses_one_cache_and_no_shell() {
        let root =
            std::env::temp_dir().join(format!("crafthost-buildtools-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        write_fake_jar(&root.join("BuildTools.jar"));
        let cancel = AtomicBool::new(false);
        let fake = FakeBuildTools {
            calls: std::sync::Mutex::new(Vec::new()),
        };
        let first = buildtools_build(
            ServerFlavor::Spigot,
            "1.21.4",
            "java",
            &root,
            &Sources::default(),
            &cancel,
            &fake,
            &mut |_, _| {},
        )
        .expect("fake BuildTools build");
        assert!(first.is_file());
        assert_eq!(fake.calls.lock().unwrap().len(), 1);
        assert_eq!(
            fake.calls.lock().unwrap()[0],
            vec!["--rev", "1.21.4", "--compile", "spigot"]
        );
        let second = buildtools_build(
            ServerFlavor::Spigot,
            "1.21.4",
            "java",
            &root,
            &Sources::default(),
            &cancel,
            &fake,
            &mut |_, _| {},
        )
        .expect("cached BuildTools build");
        assert_eq!(first, second);
        assert_eq!(
            fake.calls.lock().unwrap().len(),
            1,
            "a valid cache must be reused without running Java again"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_failed_buildtools_run_removes_its_cache_workspace() {
        let root = std::env::temp_dir().join(format!(
            "crafthost-buildtools-failure-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        write_fake_jar(&root.join("BuildTools.jar"));
        let cancel = AtomicBool::new(false);
        let error = buildtools_build(
            ServerFlavor::Spigot,
            "1.21.4",
            "java",
            &root,
            &Sources::default(),
            &cancel,
            &FailingBuildTools,
            &mut |_, _| {},
        )
        .expect_err("the runner must fail the build");
        assert!(error.to_string().contains("BuildTools exited"));
        assert!(
            !root.join(".build-spigot-1.21.4").exists(),
            "failed BuildTools workspace must not be left behind"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_direct_download_is_hashed_staged_and_only_then_committed() {
        let root = std::env::temp_dir().join(format!(
            "crafthost-direct-stage-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let source = root.join("source.jar");
        write_fake_jar(&source);
        let bytes = fs::read(&source).unwrap();
        let checksum = md5_hex(&bytes);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0u8; 4096];
                let read = stream.read(&mut request).unwrap_or(0);
                let request = String::from_utf8_lossy(&request[..read]);
                let body = if request.contains("/latest") {
                    format!("{{\"build\":2497,\"result\":\"SUCCESS\",\"md5\":\"{checksum}\"}}")
                        .into_bytes()
                } else {
                    bytes.clone()
                };
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                stream.write_all(header.as_bytes()).unwrap();
                stream.write_all(&body).unwrap();
            }
        });
        let sources = Sources {
            purpur: format!("http://127.0.0.1:{port}"),
            ..Default::default()
        };
        let target = root.join("server");
        let cfg = ServerConfig::new("Direct", target.clone());
        let cancel = AtomicBool::new(false);
        let runner = FakeBuildTools {
            calls: std::sync::Mutex::new(Vec::new()),
        };
        let prepared = prepare(
            ServerFlavor::Purpur,
            "1.21.4",
            &target,
            25565,
            "Direct server",
            20,
            cfg,
            None,
            &sources,
            &root.join("cache"),
            false,
            &cancel,
            &runner,
            &mut |_, _| {},
        )
        .expect("staged Purpur download");
        assert!(
            !target.exists(),
            "the server folder must not exist before commit"
        );
        assert!(prepared.path().join("server.jar").is_file());
        prepared.commit().expect("commit server folder");
        assert!(target.join("server.jar").is_file());
        server.join().unwrap();
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_proxy_stages_its_own_config_and_uses_the_form_motd_and_players() {
        let root =
            std::env::temp_dir().join(format!("crafthost-proxy-stage-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let source = root.join("velocity.jar");
        write_fake_jar(&source);
        let bytes = fs::read(&source).unwrap();
        let checksum = minecraft::sha256_hex(&bytes);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0u8; 4096];
                let read = stream.read(&mut request).unwrap_or(0);
                let request = String::from_utf8_lossy(&request[..read]);
                let body = if request.contains("/builds") {
                    format!(
                        "[{{\"id\":1,\"channel\":\"STABLE\",\"downloads\":{{\"server:default\":{{\"name\":\"velocity.jar\",\"checksums\":{{\"sha256\":\"{checksum}\"}},\"size\":{},\"url\":\"http://127.0.0.1:{port}/velocity.jar\"}}}}}}]",
                        bytes.len()
                    )
                    .into_bytes()
                } else {
                    bytes.clone()
                };
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                stream.write_all(header.as_bytes()).unwrap();
                stream.write_all(&body).unwrap();
            }
        });
        let sources = Sources {
            fill: format!("http://127.0.0.1:{port}"),
            ..Default::default()
        };
        let target = root.join("proxy");
        let cfg = ServerConfig::new("Proxy", target.clone());
        let cancel = AtomicBool::new(false);
        let runner = FakeBuildTools {
            calls: std::sync::Mutex::new(Vec::new()),
        };
        let prepared = prepare(
            ServerFlavor::Velocity,
            "3.5.1",
            &target,
            25580,
            "A & B proxy's MOTD",
            30,
            cfg,
            None,
            &sources,
            &root.join("cache"),
            false,
            &cancel,
            &runner,
            &mut |_, _| {},
        )
        .expect("staged proxy");
        assert!(!target.exists());
        let config = fs::read_to_string(prepared.path().join("velocity.toml")).unwrap();
        assert!(config.contains("bind = \"0.0.0.0:25580\""));
        assert!(config.contains("A & B proxy's MOTD"));
        assert!(config.contains("show-max-players = 30"));
        assert!(!prepared.path().join("server.properties").exists());
        prepared.commit().expect("commit proxy folder");
        assert!(target.join("velocity.toml").is_file());
        server.join().unwrap();
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn pumpkin_tag_supplies_the_minecraft_version() {
        assert_eq!(
            pumpkin_game_from_tag("0.3.1+26.4.1-26.70"),
            Some("26.4.1".to_string())
        );
        assert_eq!(pumpkin_game_from_tag("1.21.4"), Some("1.21.4".to_string()));
        assert_eq!(pumpkin_game_from_tag(""), None);
        assert_eq!(pumpkin_game_from_tag("+"), None);
    }

    #[test]
    fn pumpkin_config_uses_the_shared_log_path_and_port() {
        let text = pumpkin_config_text(25599, "A \"quoted\" MOTD", 12, "myworld");
        assert!(text.contains("default_level_name = \"myworld\""));
        assert!(text.contains("address = \"0.0.0.0:25599\""));
        assert!(text.contains("max_players = 12"));
        assert!(text.contains("motd = \"A \\\"quoted\\\" MOTD\""));
        assert!(text.contains("file = \"latest.log\""));
        assert!(!text.contains("[server]"));
    }

    #[test]
    fn configured_port_reads_pumpkin_toml_and_falls_back_to_server_properties() {
        let root = std::env::temp_dir().join(format!(
            "crafthost-port-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        fs::write(
            root.join("pumpkin.toml"),
            format!(
                "[networking.query]
address = \"0.0.0.0:25565\"

{}",
                pumpkin_config_text(25588, "Test", 20, "world")
            ),
        )
        .unwrap();
        assert_eq!(configured_port(&root, minecraft::SOFTWARE_PUMPKIN), 25588);
        fs::write(
            root.join("server.properties"),
            "server-port=25577
",
        )
        .unwrap();
        assert_eq!(configured_port(&root, minecraft::SOFTWARE_PAPER), 25577);
        let _ = fs::remove_dir_all(&root);
    }
}
