//! Modrinth discovery for plugins and mods.
//!
//! The catalog talks to Modrinth's public v2 API. It deliberately stops at a
//! single compatible file: choosing a version, checking the install limit and
//! sanitising the file name. Downloading and the safe copy into `plugins/` or
//! `mods/` stay in the existing background install path.

use std::fs;
use std::path::Path;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use serde::Deserialize;

use crate::files::{self, InstallDestination};
use crate::minecraft::human_bytes;

use crate::version::USER_AGENT;
const SEARCH_LIMIT: usize = 8;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(12);

/// The exact mod loader on this server. A mod built for Forge must never be
/// offered for a Fabric server merely because both use `mods/`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModLoader {
    Fabric,
    Forge,
    Quilt,
    NeoForge,
}

impl ModLoader {
    pub fn label(self) -> &'static str {
        match self {
            Self::Fabric => "Fabric",
            Self::Forge => "Forge",
            Self::Quilt => "Quilt",
            Self::NeoForge => "NeoForge",
        }
    }
}

/// Which kind of Modrinth project this server can load.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CatalogMode {
    Plugins,
    Mods(ModLoader),
}

impl CatalogMode {
    /// A catalog is only meaningful when this exact server software can load
    /// the selected kind. Vanilla and unknown jars get no catalog button.
    pub fn for_software(software: &str) -> Option<Self> {
        match software.trim().to_ascii_lowercase().as_str() {
            "paper" | "spigot" | "bukkit" => Some(Self::Plugins),
            "fabric" => Some(Self::Mods(ModLoader::Fabric)),
            "forge" => Some(Self::Mods(ModLoader::Forge)),
            "quilt" => Some(Self::Mods(ModLoader::Quilt)),
            "neoforge" => Some(Self::Mods(ModLoader::NeoForge)),
            _ => None,
        }
    }

    pub fn destination(self) -> InstallDestination {
        match self {
            Self::Plugins => InstallDestination::Plugins,
            Self::Mods(_) => InstallDestination::Mods,
        }
    }

    pub fn project_type(self) -> &'static str {
        match self {
            Self::Plugins => "plugin",
            Self::Mods(_) => "mod",
        }
    }

    /// Modrinth tags plugins with their server platform and mods with their
    /// exact loader. A project can list more than one plugin platform.
    pub fn loaders(self) -> &'static [&'static str] {
        match self {
            Self::Plugins => &["paper", "spigot", "bukkit"],
            Self::Mods(ModLoader::Fabric) => &["fabric"],
            Self::Mods(ModLoader::Forge) => &["forge"],
            // Quilt loads many Fabric mods; searching both avoids a false
            // negative while the version's exact loader list remains checked.
            Self::Mods(ModLoader::Quilt) => &["quilt", "fabric"],
            Self::Mods(ModLoader::NeoForge) => &["neoforge"],
        }
    }

    pub fn browse_label(self) -> &'static str {
        match self {
            Self::Plugins => "Browse plugins",
            Self::Mods(_) => "Browse mods",
        }
    }

    pub fn heading(self) -> String {
        match self {
            Self::Plugins => "Modrinth plugins".to_string(),
            Self::Mods(loader) => format!("Modrinth {} mods", loader.label()),
        }
    }

    pub fn noun(self) -> &'static str {
        match self {
            Self::Plugins => "plugin",
            Self::Mods(_) => "mod",
        }
    }

    pub fn loader_label(self) -> String {
        self.loaders().join("/")
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Project {
    pub slug: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub downloads: u64,
    /// Modrinth uses `unsupported` for client-only projects. Installing one on
    /// a server would put a file in `mods/` that can never load server-side.
    #[serde(default)]
    pub server_side: Option<String>,
}

impl Project {
    pub fn downloads_label(&self) -> String {
        compact_number(self.downloads)
    }
}

#[derive(Deserialize)]
struct SearchResponse {
    #[serde(default)]
    hits: Vec<Project>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Version {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub version_number: String,
    #[serde(default)]
    pub version_type: String,
    #[serde(default)]
    pub game_versions: Vec<String>,
    #[serde(default)]
    pub loaders: Vec<String>,
    /// `environment` is a single Modrinth value per version. It is stronger
    /// than the project's deprecated `server_side` hint and is required before
    /// a file can be offered for a server.
    #[serde(default)]
    pub environment: String,
    #[serde(default)]
    pub files: Vec<VersionFile>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct VersionFile {
    pub url: String,
    pub filename: String,
    #[serde(default)]
    pub primary: bool,
    #[serde(default)]
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub project: String,
    pub slug: String,
    pub version: String,
    pub file_name: String,
    pub download_url: String,
    pub size: u64,
}

impl Candidate {
    pub fn request(&self, destination: InstallDestination, overwrite: bool) -> InstallRequest {
        InstallRequest {
            project: self.project.clone(),
            url: self.download_url.clone(),
            file_name: self.file_name.clone(),
            destination,
            overwrite,
            size: self.size,
        }
    }
}

/// Everything the install job needs. The file name is already sanitised by
/// `Candidate`; `start_catalog_install` sanitises it once more defensively.
#[derive(Clone, Debug)]
pub struct InstallRequest {
    pub project: String,
    pub url: String,
    pub file_name: String,
    pub destination: InstallDestination,
    pub overwrite: bool,
    pub size: u64,
}

/// Searches Modrinth for projects of the requested kind that list this game
/// version. Loader compatibility is checked again on the versions endpoint,
/// because a search hit's facets are only a broad filter.
pub fn search(
    base: &str,
    query: &str,
    mode: CatalogMode,
    game_version: &str,
) -> Result<Vec<Project>> {
    search_with_timeout(base, query, mode, game_version, REQUEST_TIMEOUT)
}

fn search_with_timeout(
    base: &str,
    query: &str,
    mode: CatalogMode,
    game_version: &str,
    timeout: Duration,
) -> Result<Vec<Project>> {
    let base = api_base(base)?;
    let mut facets: Vec<Vec<String>> = vec![vec![format!("project_type:{}", mode.project_type())]];
    if !game_version.trim().is_empty() {
        facets.push(vec![format!("versions:{}", game_version.trim())]);
    }
    // The category facet is an OR within this group: a plugin tagged for any
    // Bukkit platform matches, while a Forge-only mod cannot match a Fabric
    // server. The versions endpoint still performs the final exact check.
    facets.push(
        mode.loaders()
            .iter()
            .map(|loader| format!("categories:{loader}"))
            .collect(),
    );
    let params = [
        ("limit", SEARCH_LIMIT.to_string()),
        ("index", "downloads".to_string()),
        ("query", query.trim().to_string()),
        ("facets", serde_json::to_string(&facets)?),
    ];
    let url = query_url(&format!("{base}/search"), &params);
    let mut response = ureq::get(&url)
        .config()
        .timeout_global(Some(timeout))
        .build()
        .header("User-Agent", USER_AGENT)
        .call()
        .context("could not reach Modrinth")?;
    let search: SearchResponse = response
        .body_mut()
        .read_json()
        .context("unexpected Modrinth search response")?;
    Ok(search
        .hits
        .into_iter()
        .filter(|project| !client_only(project))
        .collect())
}

fn client_only(project: &Project) -> bool {
    project
        .server_side
        .as_deref()
        .is_some_and(|side| side.eq_ignore_ascii_case("unsupported"))
}

/// Fetches the newest compatible file for `project`. Release versions are
/// preferred; if a project has none, the newest beta/alpha is used instead.
pub fn latest_candidate(
    base: &str,
    project: &Project,
    mode: CatalogMode,
    game_version: &str,
) -> Result<Candidate> {
    latest_candidate_with_timeout(base, project, mode, game_version, REQUEST_TIMEOUT)
}

fn latest_candidate_with_timeout(
    base: &str,
    project: &Project,
    mode: CatalogMode,
    game_version: &str,
    timeout: Duration,
) -> Result<Candidate> {
    let base = api_base(base)?;
    let slug = safe_slug(&project.slug)?;
    let mut params = vec![("loaders", serde_json::to_string(mode.loaders())?)];
    if !game_version.trim().is_empty() {
        params.push((
            "game_versions",
            serde_json::to_string(&[game_version.trim()])?,
        ));
    }
    let url = query_url(&format!("{base}/project/{slug}/version"), &params);
    let mut response = ureq::get(&url)
        .config()
        .timeout_global(Some(timeout))
        .build()
        .header("User-Agent", USER_AGENT)
        .call()
        .with_context(|| format!("could not read versions for {}", project.title))?;
    let versions: Vec<Version> = response
        .body_mut()
        .read_json()
        .context("unexpected Modrinth version response")?;
    pick_candidate(project, &versions, mode, game_version)
}

fn api_base(base: &str) -> Result<&str> {
    let base = base.trim().trim_end_matches('/');
    if !(base.starts_with("https://") || base.starts_with("http://")) {
        bail!("The Modrinth address must start with http:// or https://");
    }
    Ok(base)
}

fn safe_slug(slug: &str) -> Result<&str> {
    if slug.is_empty()
        || !slug.chars().all(|character| {
            character.is_ascii_alphanumeric() || character == '-' || character == '_'
        })
    {
        bail!("Modrinth returned an invalid project identifier.");
    }
    Ok(slug)
}

fn query_url(base: &str, params: &[(&str, String)]) -> String {
    let mut url = String::from(base);
    url.push('?');
    for (index, (key, value)) in params.iter().enumerate() {
        if index > 0 {
            url.push('&');
        }
        url.push_str(key);
        url.push('=');
        url.push_str(&percent_encode(value));
    }
    url
}

pub(crate) fn percent_encode(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

fn compact_number(value: u64) -> String {
    if value >= 1_000_000 {
        format!("{:.1}M", value as f64 / 1_000_000.0)
    } else if value >= 1_000 {
        format!("{:.1}k", value as f64 / 1_000.0)
    } else {
        value.to_string()
    }
}

/// Picks one downloadable JAR, preferring the primary file of a release. A
/// file whose advertised size is over the install limit is skipped so a
/// smaller secondary file can still be used; if only over-limit files exist the
/// error names the limit.
pub fn pick_candidate(
    project: &Project,
    versions: &[Version],
    mode: CatalogMode,
    game_version: &str,
) -> Result<Candidate> {
    if versions.is_empty() {
        bail!(
            "{} has no files for Minecraft {} ({}).",
            project.title,
            if game_version.trim().is_empty() {
                "the selected version"
            } else {
                game_version.trim()
            },
            mode.loader_label()
        );
    }

    // A release is tried first, but an incompatible release must not hide a
    // compatible beta/alpha file. Stable sorting keeps Modrinth's newest-first
    // order within each group.
    let mut ordered: Vec<&Version> = versions.iter().collect();
    ordered.sort_by_key(|version| version.version_type != "release");

    let mut too_large = None;
    for version in ordered {
        if !version_supports(version, mode, game_version) {
            continue;
        }
        let mut files: Vec<&VersionFile> = version
            .files
            .iter()
            .filter(|file| usable_jar(&file.filename))
            .collect();
        // Stable sort keeps Modrinth's order inside each group.
        files.sort_by_key(|file| !file.primary);
        for file in files {
            if file.size > files::MAX_INSTALL_BYTES {
                too_large = Some(file.size);
                continue;
            }
            let file_name =
                files::sanitize_install_name(&file.filename).map_err(|error| anyhow!("{error}"))?;
            if !file_name.to_ascii_lowercase().ends_with(".jar") {
                continue;
            }
            return Ok(Candidate {
                project: project.title.clone(),
                slug: project.slug.clone(),
                version: if version.version_number.trim().is_empty() {
                    version.name.clone()
                } else {
                    version.version_number.clone()
                },
                file_name,
                download_url: file.url.clone(),
                size: file.size,
            });
        }
    }

    if let Some(size) = too_large {
        bail!(
            "The compatible {} file is {}; the install limit is {} MiB.",
            mode.noun(),
            human_bytes(size),
            files::MAX_INSTALL_BYTES / (1024 * 1024)
        );
    }
    bail!(
        "No compatible .jar for {} on Minecraft {} ({}).",
        project.title,
        if game_version.trim().is_empty() {
            "the selected version"
        } else {
            game_version.trim()
        },
        mode.loader_label()
    )
}

fn version_supports(version: &Version, mode: CatalogMode, game_version: &str) -> bool {
    if !version_supports_server(&version.environment) {
        return false;
    }
    if !game_version.trim().is_empty()
        && !version.game_versions.is_empty()
        && !version
            .game_versions
            .iter()
            .any(|value| value == game_version.trim())
    {
        return false;
    }
    if !version.loaders.is_empty()
        && !version.loaders.iter().any(|loader| {
            mode.loaders()
                .iter()
                .any(|wanted| loader.eq_ignore_ascii_case(wanted))
        })
    {
        return false;
    }
    true
}

/// Modrinth's server-capable environments. `client_only_server_optional` is
/// still client-only in practice, and `unknown`/missing is not proof of
/// compatibility, so all four are refused for a server install.
fn version_supports_server(environment: &str) -> bool {
    matches!(
        environment.to_ascii_lowercase().as_str(),
        "client_and_server"
            | "server_only"
            | "server_only_client_optional"
            | "dedicated_server_only"
            | "client_or_server"
            | "client_or_server_prefers_both"
    )
}

fn usable_jar(filename: &str) -> bool {
    let lower = filename.to_ascii_lowercase();
    lower.ends_with(".jar")
        && !lower.contains("-sources")
        && !lower.contains("-javadoc")
        && !lower.contains("-dev")
}

/// Verifies a downloaded catalog file before the copy job accepts it as a
/// plugin or mod JAR.
pub fn is_jar_archive(path: &Path) -> bool {
    fs::File::open(path)
        .ok()
        .and_then(|file| zip::ZipArchive::new(file).ok())
        .is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project() -> Project {
        Project {
            slug: "test-plugin".to_string(),
            title: "Test Plugin".to_string(),
            description: "A plugin".to_string(),
            downloads: 12_345,
            server_side: Some("required".to_string()),
        }
    }

    fn version(kind: &str, number: &str, files: Vec<VersionFile>) -> Version {
        Version {
            name: format!("Build {number}"),
            version_number: number.to_string(),
            version_type: kind.to_string(),
            game_versions: vec!["1.21.4".to_string()],
            loaders: vec!["paper".to_string()],
            environment: "server_only".to_string(),
            files,
        }
    }

    fn file(name: &str, primary: bool, size: u64) -> VersionFile {
        VersionFile {
            url: format!("https://example.invalid/{name}"),
            filename: name.to_string(),
            primary,
            size,
        }
    }

    #[test]
    fn catalog_mode_requires_the_matching_server_software() {
        assert_eq!(
            CatalogMode::for_software("Paper"),
            Some(CatalogMode::Plugins)
        );
        assert_eq!(
            CatalogMode::for_software("fabric"),
            Some(CatalogMode::Mods(ModLoader::Fabric))
        );
        assert_eq!(
            CatalogMode::for_software("NeoForge"),
            Some(CatalogMode::Mods(ModLoader::NeoForge))
        );
        assert_eq!(
            CatalogMode::for_software("Forge"),
            Some(CatalogMode::Mods(ModLoader::Forge))
        );
        assert_eq!(
            CatalogMode::for_software("Quilt"),
            Some(CatalogMode::Mods(ModLoader::Quilt))
        );
        assert_eq!(CatalogMode::for_software("Vanilla"), None);
        assert_eq!(CatalogMode::for_software("Unknown"), None);
        assert_eq!(
            CatalogMode::for_software("Paper").unwrap().destination(),
            InstallDestination::Plugins
        );
        assert_eq!(
            CatalogMode::for_software("Fabric").unwrap().destination(),
            InstallDestination::Mods
        );
    }

    #[test]
    fn fabric_mode_does_not_accept_a_forge_mod() {
        let mut forge_mod = version("release", "1.0.0", vec![file("Mod.jar", true, 10)]);
        forge_mod.loaders = vec!["forge".to_string()];
        let fabric = CatalogMode::Mods(ModLoader::Fabric);
        let error = pick_candidate(&project(), &[forge_mod], fabric, "1.21.4").unwrap_err();
        assert!(error.to_string().contains("No compatible"));
    }

    #[test]
    fn client_only_version_is_skipped_for_an_older_server_version() {
        let mut client = version("release", "2.0.0", vec![file("Client.jar", true, 10)]);
        client.environment = "client_only".to_string();
        let versions = [
            client,
            version("release", "1.0.0", vec![file("Server.jar", true, 10)]),
        ];
        let candidate = pick_candidate(&project(), &versions, CatalogMode::Plugins, "1.21.4")
            .expect("the older server release");
        assert_eq!(candidate.version, "1.0.0");
        assert_eq!(candidate.file_name, "Server.jar");
    }

    #[test]
    fn unknown_version_environment_is_not_offered() {
        let mut unknown = version("release", "1.0.0", vec![file("Plugin.jar", true, 10)]);
        unknown.environment = "unknown".to_string();
        let error =
            pick_candidate(&project(), &[unknown], CatalogMode::Plugins, "1.21.4").unwrap_err();
        assert!(error.to_string().contains("No compatible"));
    }

    #[test]
    fn quilt_mode_accepts_a_fabric_version() {
        let mut fabric = version("release", "1.0.0", vec![file("Mod.jar", true, 10)]);
        fabric.loaders = vec!["fabric".to_string()];
        let quilt = CatalogMode::for_software("Quilt").expect("quilt");
        let candidate = pick_candidate(&project(), &[fabric], quilt, "1.21.4")
            .expect("Quilt loads Fabric mods");
        assert_eq!(candidate.file_name, "Mod.jar");
    }

    #[test]
    fn a_silent_modrinth_request_times_out() {
        use std::io::Read;
        use std::net::TcpListener;
        use std::time::Instant;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let _silent = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 1024];
            let _ = stream.read(&mut request);
            std::thread::sleep(Duration::from_secs(2));
        });
        let started = Instant::now();
        let error = search_with_timeout(
            &format!("http://{address}"),
            "test",
            CatalogMode::Plugins,
            "1.21.4",
            Duration::from_millis(100),
        )
        .unwrap_err();
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "the request must be bounded"
        );
        assert!(format!("{error:#}").contains("could not reach Modrinth"));
    }

    #[test]
    fn compatible_beta_is_used_when_the_only_release_is_incompatible() {
        let mut old_release = version("release", "2.0.0", vec![file("Old.jar", true, 10)]);
        old_release.game_versions = vec!["1.20.1".to_string()];
        let versions = [
            old_release,
            version("beta", "2.1.0-beta", vec![file("Beta.jar", true, 10)]),
        ];
        let candidate = pick_candidate(&project(), &versions, CatalogMode::Plugins, "1.21.4")
            .expect("the compatible beta");
        assert_eq!(candidate.version, "2.1.0-beta");
        assert_eq!(candidate.file_name, "Beta.jar");
    }

    #[test]
    fn release_primary_jar_wins_over_a_newer_beta() {
        let releases = [
            version("beta", "2.0.0-beta", vec![file("Beta.jar", true, 10)]),
            version("release", "1.5.0", vec![file("Plugin.jar", true, 10)]),
        ];
        let candidate = pick_candidate(&project(), &releases, CatalogMode::Plugins, "1.21.4")
            .expect("a release file");
        assert_eq!(candidate.version, "1.5.0");
        assert_eq!(candidate.file_name, "Plugin.jar");
    }

    #[test]
    fn primary_file_is_preferred_and_sources_are_ignored() {
        let versions = [version(
            "release",
            "1.0.0",
            vec![
                file("Plugin-sources.jar", true, 10),
                file("Plugin.jar", false, 10),
                file("Plugin-dev.jar", true, 10),
            ],
        )];
        let candidate = pick_candidate(&project(), &versions, CatalogMode::Plugins, "1.21.4")
            .expect("a usable jar");
        assert_eq!(candidate.file_name, "Plugin.jar");
    }

    #[test]
    fn oversized_file_is_replaced_by_a_smaller_secondary_file() {
        let versions = [version(
            "release",
            "1.0.0",
            vec![
                file("Huge.jar", true, files::MAX_INSTALL_BYTES + 1),
                file("Small.jar", false, 10),
            ],
        )];
        let candidate = pick_candidate(&project(), &versions, CatalogMode::Plugins, "1.21.4")
            .expect("the smaller file");
        assert_eq!(candidate.file_name, "Small.jar");
    }

    #[test]
    fn only_an_oversized_file_is_a_specific_error() {
        let versions = [version(
            "release",
            "1.0.0",
            vec![file("Huge.jar", true, files::MAX_INSTALL_BYTES + 1)],
        )];
        let error =
            pick_candidate(&project(), &versions, CatalogMode::Plugins, "1.21.4").unwrap_err();
        assert!(error.to_string().contains("install limit"));
    }

    #[test]
    fn incompatible_game_or_loader_versions_are_not_installed() {
        let mut wrong_game = version("release", "1.0.0", vec![file("Plugin.jar", true, 10)]);
        wrong_game.game_versions = vec!["1.20.1".to_string()];
        assert!(pick_candidate(&project(), &[wrong_game], CatalogMode::Plugins, "1.21.4").is_err());

        let mut wrong_loader = version("release", "1.0.0", vec![file("Mod.jar", true, 10)]);
        wrong_loader.loaders = vec!["fabric".to_string()];
        assert!(
            pick_candidate(&project(), &[wrong_loader], CatalogMode::Plugins, "1.21.4").is_err()
        );
    }

    #[test]
    fn search_result_json_keeps_the_fields_the_ui_needs() {
        let parsed: SearchResponse = serde_json::from_str(
            r#"{"hits":[{"slug":"luckperms","title":"LuckPerms","description":"Permissions","downloads":123,"project_type":"plugin","server_side":"required"}]}"#,
        )
        .unwrap();
        assert_eq!(parsed.hits.len(), 1);
        assert_eq!(parsed.hits[0].title, "LuckPerms");
        assert_eq!(parsed.hits[0].downloads_label(), "123");
        assert!(!client_only(&parsed.hits[0]));
    }

    #[test]
    fn client_only_search_hits_are_not_server_candidates() {
        let mut client = project();
        client.title = "Sodium".to_string();
        client.server_side = Some("unsupported".to_string());
        assert!(client_only(&client));
        assert!(
            serde_json::from_str::<Project>(
                r#"{"slug":"sodium","title":"Sodium","server_side":"unsupported"}"#
            )
            .map(|project| client_only(&project))
            .unwrap_or(false),
            "the real search field must be parsed"
        );
    }

    #[test]
    fn unsafe_file_names_are_sanitised_into_one_component() {
        let versions = [version(
            "release",
            "1.0.0",
            vec![file("../../Evil?.jar", true, 10)],
        )];
        let candidate = pick_candidate(&project(), &versions, CatalogMode::Plugins, "1.21.4")
            .expect("a sanitised jar");
        assert_eq!(candidate.file_name, ".._.._Evil_.jar");
        assert!(!candidate.file_name.contains('/'));
        assert!(!candidate.file_name.contains('?'));
    }
}
