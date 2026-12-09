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

use crate::version::MODRINTH_USER_AGENT as USER_AGENT;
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
            "paper" | "spigot" | "bukkit" | "purpur" | "pufferfish" | "leaf" => Some(Self::Plugins),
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

    /// The loader name for the owner-facing UI. `loader_label` stays exact for
    /// API facets and technical messages.
    pub fn loader_title(self) -> &'static str {
        match self {
            Self::Plugins => "Paper / Spigot / Bukkit",
            Self::Mods(ModLoader::Fabric) => "Fabric",
            Self::Mods(ModLoader::Forge) => "Forge",
            Self::Mods(ModLoader::Quilt) => "Quilt",
            Self::Mods(ModLoader::NeoForge) => "NeoForge",
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Project {
    /// Modrinth's stable project id. Dependencies point at this value. The
    /// single-project endpoint names this field `id` instead of `project_id`.
    #[serde(default, alias = "id")]
    pub project_id: String,
    pub slug: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub downloads: u64,
    /// Display author from the search hit.
    #[serde(default)]
    pub author: String,
    /// Small project icon URL, empty when the project has none.
    #[serde(default)]
    pub icon_url: String,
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
    #[serde(default)]
    pub dependencies: Vec<Dependency>,
}

/// One dependency entry on a Modrinth version. `dependency_type` is `required`,
/// `optional`, `incompatible` or `embedded`; only required entries are offered
/// for install.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct Dependency {
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub version_id: Option<String>,
    #[serde(default)]
    pub dependency_type: String,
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

/// One search row's resolved file. The UI shows `result` under the project so
/// the row can name the exact version that will be installed, not only the
/// server's Minecraft version and loader.
#[derive(Clone, Debug)]
pub struct RowCandidate {
    pub mode: CatalogMode,
    pub game_version: String,
    pub slug: String,
    pub result: Result<Candidate, String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub project: String,
    pub project_id: String,
    pub slug: String,
    pub version: String,
    pub file_name: String,
    pub download_url: String,
    pub size: u64,
    pub dependencies: Vec<Dependency>,
}

impl Candidate {
    pub fn request(&self, destination: InstallDestination, overwrite: bool) -> InstallRequest {
        InstallRequest {
            project: self.project.clone(),
            items: vec![InstallItem {
                file_name: self.file_name.clone(),
                url: self.download_url.clone(),
                size: self.size,
            }],
            destination,
            overwrite,
        }
    }
}

/// One file in an install. A mod and its required dependencies share one
/// request, so the folder sees one guarded job instead of parallel writers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallItem {
    pub file_name: String,
    pub url: String,
    pub size: u64,
}

/// Everything the install job needs. File names are already sanitised by a
/// `Candidate`; `start_catalog_install` sanitises them once more defensively.
#[derive(Clone, Debug)]
pub struct InstallRequest {
    pub project: String,
    pub items: Vec<InstallItem>,
    pub destination: InstallDestination,
    pub overwrite: bool,
}

impl InstallRequest {
    /// Adds the required dependencies whose own compatible file was found.
    pub fn with_required(mut self, required: &[ResolvedDependency]) -> Self {
        for dependency in required {
            let Some(candidate) = &dependency.candidate else {
                continue;
            };
            let item = InstallItem {
                file_name: candidate.file_name.clone(),
                url: candidate.download_url.clone(),
                size: candidate.size,
            };
            if !self
                .items
                .iter()
                .any(|existing| existing.file_name == item.file_name)
            {
                self.items.push(item);
            }
        }
        self
    }
}

/// A required dependency after its own compatible file was looked up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedDependency {
    pub title: String,
    pub candidate: Option<Candidate>,
    pub error: Option<String>,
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
        .map_err(|error| modrinth_request_error("could not reach Modrinth", error))?;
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
        .map_err(|error| {
            modrinth_request_error(
                &format!("could not read versions for {}", project.title),
                error,
            )
        })?;
    let versions: Vec<Version> = response
        .body_mut()
        .read_json()
        .context("unexpected Modrinth version response")?;
    pick_candidate(project, &versions, mode, game_version)
}

/// Turns a Modrinth HTTP failure into words the owner can act on. A rate
/// limit is not a network problem and must not read like one.
fn modrinth_request_error(context: &str, error: ureq::Error) -> anyhow::Error {
    if matches!(error, ureq::Error::StatusCode(429)) {
        anyhow!("Modrinth is rate limiting Crafthost. Wait a minute and try again.")
    } else {
        anyhow!("{context}: {error}")
    }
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
                project_id: project.project_id.clone(),
                slug: project.slug.clone(),
                version: if version.version_number.trim().is_empty() {
                    version.name.clone()
                } else {
                    version.version_number.clone()
                },
                file_name,
                download_url: file.url.clone(),
                size: file.size,
                dependencies: version.dependencies.clone(),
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
    if !version_supports_server(&version.environment, mode) {
        return false;
    }
    // A missing version or loader list is not proof of compatibility. The
    // server must be named by the file itself, and the exact loader must be
    // present. This is deliberately stricter than "unknown means maybe".
    if game_version.trim().is_empty()
        || !version
            .game_versions
            .iter()
            .any(|value| value == game_version.trim())
    {
        return false;
    }
    if !version.loaders.iter().any(|loader| {
        mode.loaders()
            .iter()
            .any(|wanted| loader.eq_ignore_ascii_case(wanted))
    }) {
        return false;
    }
    true
}

/// Modrinth's server-capable environments. `client_only_server_optional` is
/// still client-only in practice, so it is refused.
///
/// Most Bukkit plugins report `unknown`; they still name an exact plugin
/// loader and the server's game version, which is what makes them safe for a
/// plugin folder. A mod with `unknown` is refused, because a Fabric/Forge file
/// can be client-only and must not land in `mods/`.
fn version_supports_server(environment: &str, mode: CatalogMode) -> bool {
    match environment.to_ascii_lowercase().as_str() {
        "client_and_server"
        | "server_only"
        | "server_only_client_optional"
        | "dedicated_server_only"
        | "client_or_server"
        | "client_or_server_prefers_both" => true,
        "" | "unknown" => mode == CatalogMode::Plugins,
        _ => false,
    }
}

fn usable_jar(filename: &str) -> bool {
    let lower = filename.to_ascii_lowercase();
    lower.ends_with(".jar")
        && !lower.contains("-sources")
        && !lower.contains("-javadoc")
        && !lower.contains("-dev")
}

/// Fetches a project by its stable Modrinth id. Dependency entries carry only
/// this id, not the title, so the UI resolves it before asking to install.
fn project_by_id(base: &str, project_id: &str) -> Result<Project> {
    let base = api_base(base)?;
    if project_id.is_empty()
        || !project_id
            .chars()
            .all(|character| character.is_ascii_alphanumeric())
    {
        bail!("Modrinth returned an invalid dependency identifier.");
    }
    let url = format!("{base}/project/{project_id}");
    let mut response = ureq::get(&url)
        .config()
        .timeout_global(Some(REQUEST_TIMEOUT))
        .build()
        .header("User-Agent", USER_AGENT)
        .call()
        .map_err(|error| {
            modrinth_request_error(&format!("could not read dependency {project_id}"), error)
        })?;
    response
        .body_mut()
        .read_json()
        .context("unexpected Modrinth project response")
}

/// Looks up one compatible file for every required dependency of `candidate`.
/// Optional dependencies are deliberately not returned. This is one level deep:
/// a dependency's own dependencies are not fetched during the same click.
/// Failures stay per dependency so one unavailable library does not hide the
/// rest of the list.
pub fn resolve_required(
    base: &str,
    candidate: &Candidate,
    mode: CatalogMode,
    game_version: &str,
) -> Vec<ResolvedDependency> {
    let mut seen: Vec<&str> = Vec::new();
    let mut resolved = Vec::new();
    for dependency in &candidate.dependencies {
        if !dependency.dependency_type.eq_ignore_ascii_case("required") {
            continue;
        }
        let Some(project_id) = dependency.project_id.as_deref() else {
            continue;
        };
        if seen.contains(&project_id) {
            continue;
        }
        seen.push(project_id);
        if seen.len() > 8 {
            resolved.push(ResolvedDependency {
                title: "Additional required dependencies".to_string(),
                candidate: None,
                error: Some(
                    "More than eight required dependencies. Install this project from its Modrinth page instead."
                        .to_string(),
                ),
            });
            break;
        }
        resolved.push(match project_by_id(base, project_id) {
            Ok(project) => match latest_candidate(base, &project, mode, game_version) {
                Ok(dependency_candidate) => ResolvedDependency {
                    title: project.title,
                    candidate: Some(dependency_candidate),
                    error: None,
                },
                Err(error) => ResolvedDependency {
                    title: project.title,
                    candidate: None,
                    error: Some(format!("{error:#}")),
                },
            },
            Err(error) => ResolvedDependency {
                title: format!("Modrinth project {project_id}"),
                candidate: None,
                error: Some(format!("{error:#}")),
            },
        });
    }
    resolved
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
            project_id: "testpluginid".to_string(),
            slug: "test-plugin".to_string(),
            title: "Test Plugin".to_string(),
            description: "A plugin".to_string(),
            downloads: 12_345,
            author: "Tester".to_string(),
            icon_url: String::new(),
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
            dependencies: Vec::new(),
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
            CatalogMode::for_software("Purpur"),
            Some(CatalogMode::Plugins)
        );
        assert_eq!(CatalogMode::for_software("Folia"), None);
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
    fn a_plugin_with_an_unknown_environment_is_offered() {
        // LuckPerms, WorldEdit and EssentialsX report `unknown` on Modrinth
        // while naming paper/spigot and the exact game version.
        let mut unknown = version("release", "1.0.0", vec![file("Plugin.jar", true, 10)]);
        unknown.environment = "unknown".to_string();
        let candidate: Candidate =
            pick_candidate(&project(), &[unknown], CatalogMode::Plugins, "1.21.4")
                .expect("a Bukkit plugin with an unknown environment is safe");
        assert_eq!(candidate.file_name, "Plugin.jar");
    }

    #[test]
    fn a_mod_with_an_unknown_environment_is_not_offered() {
        let mut unknown = version("release", "1.0.0", vec![file("Mod.jar", true, 10)]);
        unknown.environment = "unknown".to_string();
        unknown.loaders = vec!["fabric".to_string()];
        let fabric = CatalogMode::for_software("Fabric").expect("fabric");
        let error = pick_candidate(&project(), &[unknown], fabric, "1.21.4").unwrap_err();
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
    fn a_rate_limited_search_says_rate_limited() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let _server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 1024];
            let _ = stream.read(&mut request);
            stream
                .write_all(
                    b"HTTP/1.1 429 Too Many Requests\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .unwrap();
        });
        let error = search_with_timeout(
            &format!("http://{address}"),
            "test",
            CatalogMode::Plugins,
            "1.21.4",
            Duration::from_secs(2),
        )
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("rate limiting"),
            "a 429 must read as a rate limit, not a network failure: {error:#}"
        );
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
    fn a_file_without_a_named_game_version_or_loader_is_not_a_candidate() {
        let mut unknown_version = version("release", "1.0.0", vec![file("Plugin.jar", true, 10)]);
        unknown_version.game_versions.clear();
        assert!(
            pick_candidate(
                &project(),
                &[unknown_version],
                CatalogMode::Plugins,
                "1.21.4"
            )
            .is_err(),
            "a file that does not name this Minecraft version must not be offered"
        );

        let mut unknown_loader = version("release", "1.0.0", vec![file("Plugin.jar", true, 10)]);
        unknown_loader.loaders.clear();
        assert!(
            pick_candidate(
                &project(),
                &[unknown_loader],
                CatalogMode::Plugins,
                "1.21.4"
            )
            .is_err(),
            "a file that does not name this loader must not be offered"
        );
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
    fn only_a_jar_file_is_a_catalog_candidate() {
        let versions = [version(
            "release",
            "1.0.0",
            vec![file("Plugin.zip", true, 10), file("Plugin.jar", false, 10)],
        )];
        let candidate = pick_candidate(&project(), &versions, CatalogMode::Plugins, "1.21.4")
            .expect("the jar file");
        assert_eq!(candidate.file_name, "Plugin.jar");
    }

    #[test]
    fn required_dependencies_travel_with_the_chosen_version() {
        let mut chosen = version("release", "1.0.0", vec![file("Plugin.jar", true, 10)]);
        chosen.dependencies = vec![
            Dependency {
                project_id: Some("fabric-api".to_string()),
                version_id: None,
                dependency_type: "required".to_string(),
            },
            Dependency {
                project_id: Some("optional-lib".to_string()),
                version_id: None,
                dependency_type: "optional".to_string(),
            },
        ];
        let candidate = pick_candidate(&project(), &[chosen], CatalogMode::Plugins, "1.21.4")
            .expect("a candidate");
        assert_eq!(candidate.dependencies.len(), 2);
        assert_eq!(candidate.project_id, "testpluginid");
        assert_eq!(candidate.dependencies[0].dependency_type, "required");
    }

    #[test]
    fn search_result_json_keeps_the_fields_the_ui_needs() {
        let parsed: SearchResponse = serde_json::from_str(
            r#"{"hits":[{"project_id":"luckid","slug":"luckperms","title":"LuckPerms","description":"Permissions","downloads":123,"author":"Luck","icon_url":"https://cdn.example/icon.png","project_type":"plugin","server_side":"required"}]}"#,
        )
        .unwrap();
        assert_eq!(parsed.hits.len(), 1);
        assert_eq!(parsed.hits[0].title, "LuckPerms");
        assert_eq!(parsed.hits[0].downloads_label(), "123");
        assert_eq!(parsed.hits[0].author, "Luck");
        assert_eq!(parsed.hits[0].icon_url, "https://cdn.example/icon.png");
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
