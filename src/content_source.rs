//! Modrinth content discovery for the browse tab.
//!
//! This module owns the network shape and the version choice, not the server
//! folder. A future source can provide the same request and response types
//! without changing the UI. Every response is parsed into plain data so the
//! tests never need a network connection.

use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use serde::de::DeserializeOwned;
use serde::Deserialize;

use crate::version::MODRINTH_USER_AGENT as USER_AGENT;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(12);
const MAX_SEARCH_LIMIT: usize = 100;
const MAX_FILE_BYTES: u64 = 250 * 1024 * 1024;

/// The content kinds the browse tab can show.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ContentKind {
    Mods,
    Plugins,
    DataPacks,
    ResourcePacks,
    Modpacks,
    Shaders,
}

impl ContentKind {
    pub const ALL: [Self; 6] = [
        Self::Mods,
        Self::Plugins,
        Self::DataPacks,
        Self::ResourcePacks,
        Self::Modpacks,
        Self::Shaders,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Self::Mods => "mods",
            Self::Plugins => "plugins",
            Self::DataPacks => "datapacks",
            Self::ResourcePacks => "resourcepacks",
            Self::Modpacks => "modpacks",
            Self::Shaders => "shaders",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Mods => "Mods",
            Self::Plugins => "Plugins",
            Self::DataPacks => "Data Packs",
            Self::ResourcePacks => "Resource Packs",
            Self::Modpacks => "Modpacks",
            Self::Shaders => "Shaders",
        }
    }

    pub fn project_type(self) -> &'static str {
        match self {
            Self::Mods => "mod",
            Self::Plugins => "plugin",
            Self::DataPacks => "datapack",
            Self::ResourcePacks => "resourcepack",
            Self::Modpacks => "modpack",
            Self::Shaders => "shader",
        }
    }

    /// The categories this server can use. The list is deliberately derived
    /// from the server software, not from a hard-coded compatibility matrix.
    pub fn available_for(software: &str) -> Vec<Self> {
        match software.trim().to_ascii_lowercase().as_str() {
            "paper" | "spigot" | "bukkit" | "purpur" | "pufferfish" | "leaf" => {
                vec![Self::Plugins, Self::DataPacks, Self::ResourcePacks]
            }
            "fabric" | "forge" | "neoforge" | "quilt" => {
                vec![
                    Self::Mods,
                    Self::Modpacks,
                    Self::ResourcePacks,
                    Self::Shaders,
                ]
            }
            "vanilla" => vec![Self::DataPacks, Self::ResourcePacks],
            _ => Vec::new(),
        }
    }

    /// The one category browsing starts on for this server. Plugin servers
    /// open Plugins, mod loaders open Mods and Vanilla opens Data Packs. This
    /// is a default, never a question.
    pub fn default_for(software: &str) -> Self {
        match software.trim().to_ascii_lowercase().as_str() {
            "paper" | "spigot" | "bukkit" | "purpur" | "pufferfish" | "leaf" => Self::Plugins,
            "fabric" | "forge" | "neoforge" | "quilt" => Self::Mods,
            _ => Self::DataPacks,
        }
    }

    /// Mods, plugins, data packs and resource packs can go into a server
    /// folder. Modpacks and shaders are client-side, so the browse tab can
    /// describe them but the install layer refuses them.
    pub fn server_installable(self) -> bool {
        matches!(
            self,
            Self::Mods | Self::Plugins | Self::DataPacks | Self::ResourcePacks
        )
    }

    /// The source's exact loader for this server, used as the first filter.
    /// Resource packs and shader packs are not tied to a server loader, so
    /// they start with no loader filter.
    pub fn default_loader(self, software: &str) -> Option<String> {
        match self {
            Self::Mods | Self::Plugins | Self::Modpacks => {
                server_loader(software).map(str::to_string)
            }
            Self::DataPacks | Self::ResourcePacks | Self::Shaders => None,
        }
    }
}

/// The loader the server itself uses. It is the first filter for content that
/// the server loads, not a compatibility assumption; the project versions are
/// still checked one by one.
pub fn server_loader(software: &str) -> Option<&'static str> {
    match software.trim().to_ascii_lowercase().as_str() {
        "paper" => Some("paper"),
        "spigot" => Some("spigot"),
        "bukkit" => Some("bukkit"),
        "purpur" => Some("purpur"),
        "pufferfish" => Some("pufferfish"),
        "leaf" => Some("leaf"),
        "fabric" => Some("fabric"),
        "forge" => Some("forge"),
        "quilt" => Some("quilt"),
        "neoforge" => Some("neoforge"),
        _ => None,
    }
}

/// The order Modrinth applies to a search.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sort {
    #[default]
    Relevance,
    Downloads,
    Newest,
    Updated,
}

impl Sort {
    pub const ALL: [Self; 4] = [
        Self::Relevance,
        Self::Downloads,
        Self::Newest,
        Self::Updated,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Relevance => "Relevance",
            Self::Downloads => "Downloads",
            Self::Newest => "Newest",
            Self::Updated => "Updated",
        }
    }

    pub fn index(self) -> &'static str {
        match self {
            Self::Relevance => "relevance",
            Self::Downloads => "downloads",
            Self::Newest => "newest",
            Self::Updated => "updated",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchRequest {
    pub kind: ContentKind,
    pub query: String,
    pub game_version: Option<String>,
    pub loader: Option<String>,
    pub category: Option<String>,
    pub sort: Sort,
    pub offset: usize,
    pub limit: usize,
}

impl SearchRequest {
    pub fn new(kind: ContentKind) -> Self {
        Self {
            kind,
            query: String::new(),
            game_version: None,
            loader: None,
            category: None,
            sort: Sort::Relevance,
            offset: 0,
            limit: 20,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
pub struct ProjectHit {
    #[serde(default, alias = "id")]
    pub project_id: String,
    #[serde(default)]
    pub slug: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub downloads: u64,
    #[serde(default)]
    pub icon_url: String,
    #[serde(default)]
    pub latest_version: String,
    /// ISO timestamp of the last Modrinth update, shown as recency.
    /// Modrinth's search API calls this field `date_modified`; test fixtures
    /// and older responses use `date_updated`.
    #[serde(default, alias = "date_modified")]
    pub date_updated: String,
    #[serde(default)]
    pub versions: Vec<String>,
    #[serde(default)]
    pub categories: Vec<String>,
    #[serde(default)]
    pub project_type: String,
    /// Modrinth uses `unsupported` for client-only projects.
    #[serde(default)]
    pub server_side: Option<String>,
}

impl ProjectHit {
    pub fn downloads_label(&self) -> String {
        compact_number(self.downloads)
    }

    pub fn is_client_only(&self) -> bool {
        self.server_side
            .as_deref()
            .is_some_and(|side| side.eq_ignore_ascii_case("unsupported"))
    }

    pub fn has_game_version(&self, version: &str) -> bool {
        self.versions
            .iter()
            .any(|candidate| candidate.eq_ignore_ascii_case(version))
    }
}

/// Whether a selected project has content the server can load, or only a
/// client-side part.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerPart {
    ClientOnly,
    HasServerPart,
}

/// Classifies a selected project once its versions are loaded. Shaders are
/// always client-side. A modpack needs an explicit server-side project flag
/// and at least one server-capable version; otherwise it is client-side.
pub fn server_part(
    kind: ContentKind,
    project: &ProjectHit,
    versions: &[ProjectVersion],
) -> ServerPart {
    match kind {
        ContentKind::Shaders => ServerPart::ClientOnly,
        ContentKind::Modpacks => {
            if project.is_client_only() {
                return ServerPart::ClientOnly;
            }
            let declared = project
                .server_side
                .as_deref()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let declared_server = matches!(declared.as_str(), "required" | "optional");
            if declared_server
                && (versions.is_empty() || versions.iter().any(version_server_capable))
            {
                ServerPart::HasServerPart
            } else {
                ServerPart::ClientOnly
            }
        }
        _ => ServerPart::HasServerPart,
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
pub struct SearchPage {
    #[serde(default)]
    pub hits: Vec<ProjectHit>,
    #[serde(default)]
    pub total_hits: u64,
    #[serde(default)]
    pub offset: usize,
    #[serde(default)]
    pub limit: usize,
    /// True when Modrinth could not be reached and this page is the built-in
    /// curated list instead of live API results.
    #[serde(default)]
    pub fallback: bool,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
pub struct TagData {
    #[serde(default)]
    pub game_versions: Vec<String>,
    #[serde(default)]
    pub loaders: Vec<LoaderTag>,
    #[serde(default)]
    pub categories: Vec<CategoryTag>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
pub struct LoaderTag {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub supported_project_types: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
pub struct CategoryTag {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub project_type: String,
    #[serde(default)]
    pub header: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
pub struct ProjectVersion {
    #[serde(default)]
    pub id: String,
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
    #[serde(default)]
    pub date_published: String,
    /// Modrinth's environment value for this exact version.
    #[serde(default)]
    pub environment: String,
    #[serde(default)]
    pub files: Vec<VersionFile>,
    #[serde(default)]
    pub dependencies: Vec<Dependency>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
pub struct VersionFile {
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub filename: String,
    #[serde(default)]
    pub primary: bool,
    #[serde(default)]
    pub size: u64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
pub struct Dependency {
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub version_id: Option<String>,
    #[serde(default)]
    pub dependency_type: String,
}

/// One version's relation to the server's own Minecraft version.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VersionRelation {
    Exact,
    Older,
    Newer,
}

impl VersionRelation {
    pub fn label(self) -> &'static str {
        match self {
            Self::Exact => "same version",
            Self::Older => "older than this server",
            Self::Newer => "newer than this server",
        }
    }
}

/// A project version and the exact game version in it that is nearest to the
/// server. The UI can show the build number and the relation without guessing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionChoice {
    pub version: ProjectVersion,
    pub game_version: String,
    pub exact: bool,
    pub relation: VersionRelation,
    /// The usable file picked from this version. Empty when the version has no
    /// downloadable file.
    pub file: VersionFile,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NearestVersions {
    pub chosen: Option<VersionChoice>,
    pub older: Option<VersionChoice>,
    pub newer: Option<VersionChoice>,
}

/// Reads one page of search results. Client-only projects are removed for
/// server-loaded kinds; packs stay visible because the server can serve a
/// resource pack and the tab can describe client-side modpacks and shaders.
pub fn search(base: &str, request: &SearchRequest) -> Result<SearchPage> {
    let base = api_base(base)?;
    let mut facets: Vec<Vec<String>> = vec![vec![format!(
        "project_type:{}",
        request.kind.project_type()
    )]];
    if let Some(version) = request
        .game_version
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        facets.push(vec![format!("versions:{version}")]);
    }
    if let Some(loader) = request
        .loader
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        facets.push(vec![format!("categories:{loader}")]);
    }
    if let Some(category) = request
        .category
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        facets.push(vec![format!("categories:{category}")]);
    }
    let limit = request.limit.clamp(1, MAX_SEARCH_LIMIT);
    let mut params = vec![
        ("limit", limit.to_string()),
        ("offset", request.offset.to_string()),
        ("index", request.sort.index().to_string()),
        ("facets", serde_json::to_string(&facets)?),
    ];
    let query = request.query.trim();
    if !query.is_empty() {
        params.push(("query", query.to_string()));
    }
    let url = query_url(&format!("{base}/search"), &params);
    let mut page: SearchPage = get_json(&url, "searching Modrinth")?;
    if matches!(
        request.kind,
        ContentKind::Mods | ContentKind::Plugins | ContentKind::DataPacks
    ) {
        page.hits.retain(|project| !project.is_client_only());
    }
    Ok(page)
}

/// One entry of the built-in curated list. It is only used when the Modrinth
/// API is unreachable, so the browser still offers useful server content and
/// a clear notice instead of an empty error page. Slugs, ids and loaders are
/// real Modrinth values; downloads and updates still need the live API.
struct CuratedProject {
    kind: ContentKind,
    project_id: &'static str,
    slug: &'static str,
    title: &'static str,
    description: &'static str,
    author: &'static str,
    downloads: u64,
    loaders: &'static [&'static str],
}

const CURATED: &[CuratedProject] = &[
    CuratedProject {
        kind: ContentKind::Mods,
        project_id: "P7dR8mSH",
        slug: "fabric-api",
        title: "Fabric API",
        description: "Lightweight and modular API providing common hooks and intercompatibility measures utilized by mods using the Fabric toolchain.",
        author: "modmuss50",
        downloads: 309_829_459,
        loaders: &["fabric"],
    },
    CuratedProject {
        kind: ContentKind::Mods,
        project_id: "gvQqBUqZ",
        slug: "lithium",
        title: "Lithium",
        description: "No-compromises game logic optimization mod, useful for both single-player games and multi-player servers.",
        author: "jellysquid3",
        downloads: 156_057_881,
        loaders: &["fabric", "neoforge", "quilt"],
    },
    CuratedProject {
        kind: ContentKind::Mods,
        project_id: "uXXizFIs",
        slug: "ferrite-core",
        title: "FerriteCore",
        description: "Memory usage optimizations for Forge, NeoForge, Fabric and Quilt servers.",
        author: "malte0811",
        downloads: 179_391_639,
        loaders: &["fabric", "forge", "neoforge", "quilt"],
    },
    CuratedProject {
        kind: ContentKind::Mods,
        project_id: "fALzjamp",
        slug: "chunky",
        title: "Chunky",
        description: "Pre-generates chunks, quickly and efficiently.",
        author: "pop4959",
        downloads: 21_992_389,
        loaders: &["fabric", "forge", "neoforge", "quilt"],
    },
    CuratedProject {
        kind: ContentKind::Mods,
        project_id: "l6YH9Als",
        slug: "spark",
        title: "spark",
        description: "spark is a performance profiler for Minecraft clients, servers and proxies.",
        author: "lucko",
        downloads: 26_061_691,
        loaders: &["fabric", "forge", "neoforge", "quilt"],
    },
    CuratedProject {
        kind: ContentKind::Mods,
        project_id: "LNytGWDc",
        slug: "create",
        title: "Create",
        description: "Aesthetic Technology that empowers the Player.",
        author: "simibubi",
        downloads: 29_474_111,
        loaders: &["forge", "neoforge"],
    },
    CuratedProject {
        kind: ContentKind::Mods,
        project_id: "u6dRKJwZ",
        slug: "jei",
        title: "Just Enough Items (JEI)",
        description: "View Items and Recipes.",
        author: "mezz",
        downloads: 90_966_230,
        loaders: &["fabric", "forge", "neoforge"],
    },
    CuratedProject {
        kind: ContentKind::Mods,
        project_id: "Vebnzrzj",
        slug: "luckperms",
        title: "LuckPerms",
        description: "A permissions plugin and mod for Minecraft servers.",
        author: "Luck",
        downloads: 3_388_869,
        loaders: &["fabric", "forge", "neoforge", "quilt"],
    },
    CuratedProject {
        kind: ContentKind::Mods,
        project_id: "1u6JkXh5",
        slug: "worldedit",
        title: "WorldEdit",
        description: "A Minecraft map editor that runs in-game, with selections, schematics, brushes and scripting.",
        author: "EngineHub",
        downloads: 12_769_999,
        loaders: &["fabric", "forge", "neoforge", "quilt"],
    },
    CuratedProject {
        kind: ContentKind::Mods,
        project_id: "PFb7ZqK6",
        slug: "squaremap",
        title: "squaremap",
        description: "A lightweight world map viewer for Minecraft servers.",
        author: "jpenilla",
        downloads: 212_376,
        loaders: &["fabric", "forge", "neoforge"],
    },
    CuratedProject {
        kind: ContentKind::Plugins,
        project_id: "Vebnzrzj",
        slug: "luckperms",
        title: "LuckPerms",
        description: "A permissions plugin and mod for Minecraft servers.",
        author: "Luck",
        downloads: 3_388_869,
        loaders: &["bukkit", "paper", "spigot", "folia"],
    },
    CuratedProject {
        kind: ContentKind::Plugins,
        project_id: "hXiIvTyT",
        slug: "essentialsx",
        title: "EssentialsX",
        description: "The essential plugin suite for Paper and Spigot servers.",
        author: "md678685",
        downloads: 1_045_036,
        loaders: &["bukkit", "paper", "spigot"],
    },
    CuratedProject {
        kind: ContentKind::Plugins,
        project_id: "1u6JkXh5",
        slug: "worldedit",
        title: "WorldEdit",
        description: "A Minecraft map editor that runs in-game, with selections, schematics, brushes and scripting.",
        author: "EngineHub",
        downloads: 12_769_999,
        loaders: &["bukkit", "paper", "spigot", "folia"],
    },
    CuratedProject {
        kind: ContentKind::Plugins,
        project_id: "fALzjamp",
        slug: "chunky",
        title: "Chunky",
        description: "Pre-generates chunks, quickly and efficiently.",
        author: "pop4959",
        downloads: 21_992_389,
        loaders: &["bukkit", "paper", "spigot", "folia"],
    },
    CuratedProject {
        kind: ContentKind::Plugins,
        project_id: "PFb7ZqK6",
        slug: "squaremap",
        title: "squaremap",
        description: "A lightweight world map viewer for Minecraft servers.",
        author: "jpenilla",
        downloads: 212_376,
        loaders: &["paper", "folia"],
    },
];

/// Builds a page from the built-in curated list when Modrinth is unreachable.
/// It applies the same kind, loader and text filters as the live search.
pub fn curated_search(request: &SearchRequest) -> SearchPage {
    let query = request.query.trim().to_lowercase();
    let loader = request
        .loader
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let mut hits: Vec<&CuratedProject> = CURATED
        .iter()
        .filter(|entry| entry.kind == request.kind)
        .filter(|entry| {
            loader.is_none_or(|requested| {
                entry
                    .loaders
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(requested))
            })
        })
        .filter(|entry| {
            query.is_empty()
                || entry.title.to_lowercase().contains(&query)
                || entry.slug.to_lowercase().contains(&query)
                || entry.description.to_lowercase().contains(&query)
                || entry.author.to_lowercase().contains(&query)
        })
        .collect();
    if request.sort == Sort::Downloads {
        hits.sort_by_key(|a| std::cmp::Reverse(a.downloads));
    }
    let total_hits = hits.len() as u64;
    let offset = request.offset.min(hits.len());
    let limit = request.limit.clamp(1, MAX_SEARCH_LIMIT);
    let hits = hits
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(|entry| ProjectHit {
            project_id: entry.project_id.to_string(),
            slug: entry.slug.to_string(),
            title: entry.title.to_string(),
            description: entry.description.to_string(),
            author: entry.author.to_string(),
            downloads: entry.downloads,
            icon_url: String::new(),
            latest_version: String::new(),
            date_updated: String::new(),
            versions: Vec::new(),
            categories: entry.loaders.iter().map(|name| name.to_string()).collect(),
            project_type: request.kind.project_type().to_string(),
            server_side: None,
        })
        .collect();
    SearchPage {
        hits,
        total_hits,
        offset: request.offset,
        limit,
        fallback: true,
    }
}

/// Live Modrinth search with the curated list as a clear fallback when the API
/// cannot be reached. The web panel keeps the strict `search` function so its
/// API errors stay explicit for API clients.
pub fn search_with_fallback(base: &str, request: &SearchRequest) -> Result<SearchPage> {
    match search(base, request) {
        Ok(page) => Ok(page),
        Err(_) if matches!(request.kind, ContentKind::Mods | ContentKind::Plugins) => {
            Ok(curated_search(request))
        }
        Err(error) => Err(error),
    }
}

/// Loads all three tag lists from one source. The UI uses these lists for the
/// version, loader and category selectors; none of them is a hard-coded list.
pub fn load_tags(base: &str) -> Result<TagData> {
    let base = api_base(base)?;
    let game_versions = get_text(&format!("{base}/tag/game_version"), "reading game versions")?;
    let loaders = get_text(&format!("{base}/tag/loader"), "reading loaders")?;
    let categories = get_text(&format!("{base}/tag/category"), "reading categories")?;
    parse_tags(&game_versions, &loaders, &categories)
}

/// Reads the project metadata, including Modrinth's `server_side` value. The
/// version list does not carry that flag, so the panel asks for it once when it
/// classifies a modpack or shader for the browser.
pub fn project_info(base: &str, slug: &str) -> Result<ProjectHit> {
    let base = api_base(base)?;
    let slug = safe_slug(slug)?;
    let url = format!("{base}/project/{slug}");
    get_json(&url, &format!("reading project {slug}"))
}

/// Reads every version of a project. The caller chooses exact or nearest after
/// loading, so this endpoint must not be filtered by game version or loader.
pub fn project_versions(base: &str, slug: &str) -> Result<Vec<ProjectVersion>> {
    let base = api_base(base)?;
    let slug = safe_slug(slug)?;
    let url = format!("{base}/project/{slug}/version");
    let text = get_text(&url, &format!("reading versions for {slug}"))?;
    parse_versions(&text)
}

pub fn parse_search(text: &str) -> Result<SearchPage> {
    parse_search_for(ContentKind::Mods, text)
}

/// Packs are allowed even when Modrinth marks them client-side: a resource
/// pack is served from `server.properties`, and shaders and modpacks are
/// browse-only in this tab. Server-loaded content keeps the client-only
/// filter.
pub fn parse_search_for(kind: ContentKind, text: &str) -> Result<SearchPage> {
    let mut page: SearchPage =
        serde_json::from_str(text).context("unexpected Modrinth search response")?;
    if matches!(
        kind,
        ContentKind::Mods | ContentKind::Plugins | ContentKind::DataPacks
    ) {
        page.hits.retain(|project| !project.is_client_only());
    }
    Ok(page)
}

pub fn parse_tags(game_versions: &str, loaders: &str, categories: &str) -> Result<TagData> {
    #[derive(Deserialize)]
    struct GameVersionTag {
        #[serde(default)]
        version: String,
    }

    let mut versions: Vec<GameVersionTag> =
        serde_json::from_str(game_versions).context("unexpected Modrinth game version list")?;
    let loaders: Vec<LoaderTag> =
        serde_json::from_str(loaders).context("unexpected Modrinth loader list")?;
    let categories: Vec<CategoryTag> =
        serde_json::from_str(categories).context("unexpected Modrinth category list")?;
    versions.retain(|tag| !tag.version.trim().is_empty());
    Ok(TagData {
        game_versions: versions.into_iter().map(|tag| tag.version).collect(),
        loaders,
        categories,
    })
}

pub fn parse_versions(text: &str) -> Result<Vec<ProjectVersion>> {
    serde_json::from_str(text).context("unexpected Modrinth version response")
}

/// True when the version's loaders fit the given server software and content
/// category. Plugins accept any Bukkit platform; mods must match the loader.
pub fn loaders_match_software(kind: ContentKind, software: &str, loaders: &[String]) -> bool {
    match kind.default_loader(software) {
        Some(requested) => loader_matches(&requested, loaders),
        None => true,
    }
}

/// Explains why a version cannot be installed on this server, or returns None
/// when loader, Minecraft version, server environment and file type all fit.
/// The result is shown verbatim before an install, and no file is placed while
/// it is Some.
pub fn compatibility_error(
    kind: ContentKind,
    software: &str,
    server_version: &str,
    version: &ProjectVersion,
) -> Option<String> {
    let server_version = server_version.trim();
    if server_version.is_empty() {
        return Some("This server has no Minecraft version set.".to_string());
    }
    if !version_server_capable(version) {
        return Some("This build is client-side and cannot run on a server.".to_string());
    }
    if !version
        .game_versions
        .iter()
        .any(|candidate| candidate.eq_ignore_ascii_case(server_version))
    {
        let available = if version.game_versions.is_empty() {
            "no Minecraft version".to_string()
        } else {
            version.game_versions.join(", ")
        };
        return Some(format!(
            "Not compatible with Minecraft {server_version}: this build is for Minecraft {available}."
        ));
    }
    if let Some(requested) = kind.default_loader(software) {
        if !loader_matches(&requested, &version.loaders) {
            let available = if version.loaders.is_empty() {
                "no loader".to_string()
            } else {
                version.loaders.join(", ")
            };
            return Some(format!(
                "Not compatible with {software} ({requested}): this build is for {available}."
            ));
        }
    }
    if usable_file(kind, &version.files).is_none() {
        return Some(format!(
            "Not compatible: this version has no usable {} file.",
            kind.label().to_ascii_lowercase()
        ));
    }
    None
}

/// One required dependency resolved for the current server. `choice` is set
/// only when an exact compatible build exists; otherwise `error` explains why
/// the dependency cannot be installed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedDependency {
    pub project_id: String,
    pub version_id: Option<String>,
    pub slug: String,
    pub title: String,
    pub choice: Option<VersionChoice>,
    pub error: Option<String>,
}

/// Resolves the required dependencies declared by one project version. Those
/// with an exact server-compatible build carry it in `choice`; the rest carry
/// a clear reason in `error`. Optional, incompatible and embedded entries are
/// ignored, matching Modrinth's dependency types.
pub fn resolve_required(
    base: &str,
    kind: ContentKind,
    version: &ProjectVersion,
    software: &str,
    server_version: &str,
) -> Vec<ResolvedDependency> {
    let loader = kind.default_loader(software).unwrap_or_default();
    let mut seen = std::collections::HashSet::new();
    let mut resolved = Vec::new();
    for dependency in &version.dependencies {
        if dependency.dependency_type.trim() != "required" {
            continue;
        }
        let Some(project_id) = dependency
            .project_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        else {
            continue;
        };
        if !seen.insert(project_id.to_string()) {
            continue;
        }
        let mut item = ResolvedDependency {
            project_id: project_id.to_string(),
            version_id: dependency.version_id.clone(),
            slug: project_id.to_string(),
            title: project_id.to_string(),
            choice: None,
            error: None,
        };
        match project_info(base, project_id) {
            Ok(project) => {
                if !project.slug.trim().is_empty() {
                    item.slug = project.slug.clone();
                }
                if !project.title.trim().is_empty() {
                    item.title = project.title.clone();
                }
                if project.is_client_only() {
                    item.error = Some(format!(
                        "{} is client-side and has no server build.",
                        item.title
                    ));
                } else {
                    match project_versions(base, &item.slug) {
                        Ok(versions) => {
                            let nearest = nearest_versions_for(
                                kind,
                                &versions,
                                &loader,
                                server_version.trim(),
                            );
                            let choice = nearest.chosen.filter(|choice| choice.exact);
                            match choice {
                                Some(choice) => {
                                    if let Some(reason) = compatibility_error(
                                        kind,
                                        software,
                                        server_version,
                                        &choice.version,
                                    ) {
                                        item.error = Some(format!("{}: {reason}", item.title));
                                    } else {
                                        item.choice = Some(choice);
                                    }
                                }
                                None => {
                                    item.error = Some(format!(
                                        "No compatible build of {} for Minecraft {} ({}).",
                                        item.title,
                                        server_version.trim(),
                                        kind.default_loader(software).unwrap_or_default()
                                    ));
                                }
                            }
                        }
                        Err(error) => {
                            item.error = Some(format!(
                                "Could not read versions for {}: {error:#}",
                                item.title
                            ));
                        }
                    }
                }
            }
            Err(error) => {
                item.error = Some(format!(
                    "Could not read required dependency {project_id}: {error:#}"
                ));
            }
        }
        resolved.push(item);
    }
    resolved
}

/// Chooses an exact build when one exists. Otherwise it returns the nearest
/// game version below and above the server, with the older one preferred on a
/// tie. A choice is made only from the loaded versions, never from a hard-coded
/// compatibility list.
pub fn nearest_versions(
    versions: &[ProjectVersion],
    loader: &str,
    server_version: &str,
) -> NearestVersions {
    nearest_versions_for(ContentKind::Mods, versions, loader, server_version)
}

/// The kind-specific form. A data pack and a resource pack are ZIPs, while a
/// mod is a JAR, so the chosen file must follow the category instead of the
/// first archive the project happens to publish.
pub fn nearest_versions_for(
    kind: ContentKind,
    versions: &[ProjectVersion],
    loader: &str,
    server_version: &str,
) -> NearestVersions {
    let server_version = server_version.trim();
    if server_version.is_empty() {
        return NearestVersions::default();
    }
    let server_key = version_key(server_version);
    let mut exact: Option<VersionChoice> = None;
    let mut older: Option<VersionChoice> = None;
    let mut newer: Option<VersionChoice> = None;

    for version in versions {
        if !version_server_capable(version) {
            continue;
        }
        if !loader_matches(loader, &version.loaders) {
            continue;
        }
        let Some(file) = usable_file(kind, &version.files) else {
            continue;
        };
        for game_version in &version.game_versions {
            let game_version = game_version.trim();
            if game_version.is_empty() {
                continue;
            }
            let key = version_key(game_version);
            let relation = match key.cmp(&server_key) {
                std::cmp::Ordering::Equal => VersionRelation::Exact,
                std::cmp::Ordering::Less => VersionRelation::Older,
                std::cmp::Ordering::Greater => VersionRelation::Newer,
            };
            let choice = VersionChoice {
                version: version.clone(),
                game_version: game_version.to_string(),
                exact: relation == VersionRelation::Exact,
                relation,
                file: file.clone(),
            };
            match relation {
                VersionRelation::Exact => {
                    if exact
                        .as_ref()
                        .is_none_or(|current| newer_build(&choice.version, &current.version))
                    {
                        exact = Some(choice);
                    }
                }
                VersionRelation::Older => {
                    if better_choice(&choice, older.as_ref(), true) {
                        older = Some(choice);
                    }
                }
                VersionRelation::Newer => {
                    if better_choice(&choice, newer.as_ref(), false) {
                        newer = Some(choice);
                    }
                }
            }
        }
    }

    let chosen = exact.clone().or_else(|| match (&older, &newer) {
        (Some(below), Some(above)) => {
            let below_distance = key_distance(&server_key, &version_key(&below.game_version));
            let above_distance = key_distance(&server_key, &version_key(&above.game_version));
            if above_distance < below_distance {
                Some(above.clone())
            } else {
                Some(below.clone())
            }
        }
        (Some(below), None) => Some(below.clone()),
        (None, Some(above)) => Some(above.clone()),
        (None, None) => None,
    });

    NearestVersions {
        chosen,
        older,
        newer,
    }
}

fn version_server_capable(version: &ProjectVersion) -> bool {
    !matches!(
        version.environment.to_ascii_lowercase().as_str(),
        "client_only" | "client_only_server_optional"
    )
}

fn loader_matches(requested: &str, available: &[String]) -> bool {
    let requested = requested.trim();
    if requested.is_empty() {
        return true;
    }
    let requested = requested.to_ascii_lowercase();
    let plugin_platforms = [
        "paper",
        "spigot",
        "bukkit",
        "purpur",
        "pufferfish",
        "leaf",
        "folia",
    ];
    if plugin_platforms.contains(&requested.as_str()) {
        return available
            .iter()
            .any(|loader| plugin_platforms.contains(&loader.to_ascii_lowercase().as_str()));
    }
    available
        .iter()
        .any(|loader| loader.eq_ignore_ascii_case(&requested))
}

/// Picks one usable archive. A mod/plugin must be a JAR, while resource packs
/// and data packs are ZIPs. A modpack is an `.mrpack`. The file name is checked
/// case-insensitively and development artifacts are refused.
fn usable_file(kind: ContentKind, files: &[VersionFile]) -> Option<VersionFile> {
    let extension = match kind {
        ContentKind::Mods | ContentKind::Plugins => ".jar",
        ContentKind::DataPacks | ContentKind::ResourcePacks | ContentKind::Shaders => ".zip",
        ContentKind::Modpacks => ".mrpack",
    };
    let mut usable: Vec<VersionFile> = files
        .iter()
        .filter(|file| {
            file.size <= MAX_FILE_BYTES
                && !file.url.trim().is_empty()
                && !file.filename.trim().is_empty()
        })
        .filter(|file| {
            let name = file.filename.to_ascii_lowercase();
            name.ends_with(extension)
                && !name.contains("-sources")
                && !name.contains("-javadoc")
                && !name.contains("-dev")
        })
        .cloned()
        .collect();
    usable.sort_by_key(|file| !file.primary);
    usable.into_iter().next()
}

fn better_choice(
    candidate: &VersionChoice,
    current: Option<&VersionChoice>,
    prefer_higher_game_version: bool,
) -> bool {
    let Some(current) = current else {
        return true;
    };
    let candidate_key = version_key(&candidate.game_version);
    let current_key = version_key(&current.game_version);
    let ordering = candidate_key.cmp(&current_key);
    let closer = if prefer_higher_game_version {
        ordering.is_gt()
    } else {
        ordering.is_lt()
    };
    if ordering.is_eq() {
        newer_build(&candidate.version, &current.version)
    } else {
        closer
    }
}

fn newer_build(candidate: &ProjectVersion, current: &ProjectVersion) -> bool {
    if candidate.date_published != current.date_published {
        return candidate.date_published > current.date_published;
    }
    version_key(&candidate.version_number) >= version_key(&current.version_number)
}

/// A numeric dotted version key. Pre-release suffixes compare after the plain
/// numeric prefix. This handles 26.4 > 26.3 and 1.21.10 > 1.21.8 without
/// treating the text as a decimal number.
fn version_key(value: &str) -> Vec<u64> {
    let mut parts = Vec::new();
    let mut current = 0u64;
    let mut has_digit = false;
    for character in value.trim().trim_start_matches(['v', 'V']).chars() {
        if let Some(digit) = character.to_digit(10) {
            current = current.saturating_mul(10).saturating_add(u64::from(digit));
            has_digit = true;
        } else if has_digit {
            parts.push(current);
            current = 0;
            has_digit = false;
        }
    }
    if has_digit {
        parts.push(current);
    }
    if parts.is_empty() {
        parts.push(0);
    }
    parts
}

fn key_distance(left: &[u64], right: &[u64]) -> Vec<u64> {
    let mut distance = Vec::new();
    for index in 0..left.len().max(right.len()) {
        let a = left.get(index).copied().unwrap_or(0);
        let b = right.get(index).copied().unwrap_or(0);
        distance.push(a.abs_diff(b));
    }
    distance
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

fn api_base(base: &str) -> Result<&str> {
    let base = base.trim().trim_end_matches('/');
    if !(base.starts_with("https://") || base.starts_with("http://")) {
        bail!("The Modrinth address must start with http:// or https://");
    }
    Ok(base)
}

fn safe_slug(slug: &str) -> Result<&str> {
    let slug = slug.trim();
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

fn percent_encode(value: &str) -> String {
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

fn get_text(url: &str, context: &str) -> Result<String> {
    let mut response = ureq::get(url)
        .config()
        .timeout_global(Some(REQUEST_TIMEOUT))
        .build()
        .header("User-Agent", USER_AGENT)
        .call()
        .map_err(|error| request_error(context, error))?;
    response
        .body_mut()
        .read_to_string()
        .with_context(|| format!("unexpected Modrinth response while {context}"))
}

fn get_json<T: DeserializeOwned>(url: &str, context: &str) -> Result<T> {
    let text = get_text(url, context)?;
    serde_json::from_str(&text)
        .with_context(|| format!("unexpected Modrinth response while {context}"))
}

fn request_error(context: &str, error: ureq::Error) -> anyhow::Error {
    if matches!(error, ureq::Error::StatusCode(429)) {
        anyhow!("Modrinth is rate limiting Crafthost. Wait a minute and try again.")
    } else {
        anyhow!("{context}: {error}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(filename: &str, size: u64) -> VersionFile {
        VersionFile {
            url: format!("https://example.test/{filename}"),
            filename: filename.to_string(),
            primary: true,
            size,
        }
    }

    fn version(
        number: &str,
        game_versions: &[&str],
        loaders: &[&str],
        filename: &str,
    ) -> ProjectVersion {
        ProjectVersion {
            id: format!("{number}-id"),
            name: format!("Build {number}"),
            version_number: number.to_string(),
            version_type: "release".to_string(),
            game_versions: game_versions
                .iter()
                .map(|value| value.to_string())
                .collect(),
            loaders: loaders.iter().map(|value| value.to_string()).collect(),
            date_published: format!(
                "2026-01-0{}T00:00:00Z",
                number.chars().next().unwrap_or('1')
            ),
            environment: "server_only".to_string(),
            files: vec![file(filename, 100)],
            dependencies: Vec::new(),
        }
    }

    #[test]
    fn parses_a_search_page_and_removes_client_only_hits() {
        let text = r#"{
            "hits": [
                {"project_id":"aaa","slug":"test-project","title":"Test Project","description":"Works on a server","author":"PlayerOne","downloads":12345,"icon_url":"https://example.test/icon.png","latest_version":"v2","versions":["26.4"],"categories":["fabric"],"project_type":"mod","server_side":"required"},
                {"project_id":"bbb","slug":"client-only","title":"Client Only","description":"No","author":"PlayerTwo","downloads":5,"icon_url":"","latest_version":"v1","versions":["26.4"],"categories":["fabric"],"project_type":"mod","server_side":"unsupported"}
            ],
            "offset": 20,
            "limit": 10,
            "total_hits": 31
        }"#;
        let page = parse_search(text).unwrap();
        assert_eq!(page.total_hits, 31);
        assert_eq!(page.offset, 20);
        assert_eq!(page.limit, 10);
        assert_eq!(page.hits.len(), 1);
        assert_eq!(page.hits[0].title, "Test Project");
        assert_eq!(page.hits[0].downloads_label(), "12.3k");
    }

    #[test]
    fn real_modrinth_date_modified_field_is_kept_as_updated_recency() {
        let text = r#"{"hits":[{"project_id":"p1","slug":"test-plugin","title":"Test Plugin","date_modified":"2026-12-22T19:12:27Z"}],"offset":0,"limit":20,"total_hits":1}"#;
        let page = parse_search(text).unwrap();
        assert_eq!(page.hits[0].date_updated, "2026-12-22T19:12:27Z");
    }

    fn project(server_side: Option<&str>) -> ProjectHit {
        ProjectHit {
            server_side: server_side.map(str::to_string),
            ..ProjectHit::default()
        }
    }

    #[test]
    fn client_only_shader_and_modpack_are_recognized() {
        let shader = project(Some("required"));
        assert_eq!(
            server_part(ContentKind::Shaders, &shader, &[]),
            ServerPart::ClientOnly
        );

        let modpack = project(Some("unsupported"));
        assert_eq!(
            server_part(
                ContentKind::Modpacks,
                &modpack,
                &[version("1", &["26.4"], &["fabric"], "Pack.mrpack")]
            ),
            ServerPart::ClientOnly
        );

        assert_eq!(
            server_part(ContentKind::Modpacks, &ProjectHit::default(), &[]),
            ServerPart::ClientOnly
        );

        let mut client_only_version = version("1", &["26.4"], &["fabric"], "Pack.mrpack");
        client_only_version.environment = "client_only".to_string();
        let declared = project(Some("required"));
        assert_eq!(
            server_part(ContentKind::Modpacks, &declared, &[client_only_version]),
            ServerPart::ClientOnly
        );
    }

    #[test]
    fn modpack_with_a_server_part_and_normal_server_content_are_not_client_only() {
        let modpack = project(Some("required"));
        let server_version = version("1", &["26.4"], &["fabric"], "Pack.mrpack");
        assert_eq!(
            server_part(ContentKind::Modpacks, &modpack, &[server_version]),
            ServerPart::HasServerPart
        );

        let optional = project(Some("optional"));
        assert_eq!(
            server_part(ContentKind::Modpacks, &optional, &[]),
            ServerPart::HasServerPart
        );

        let normal_mod = project(Some("required"));
        assert_eq!(
            server_part(ContentKind::Mods, &normal_mod, &[]),
            ServerPart::HasServerPart
        );
        let resource_pack = project(Some("unsupported"));
        assert_eq!(
            server_part(ContentKind::ResourcePacks, &resource_pack, &[]),
            ServerPart::HasServerPart
        );
    }

    #[test]
    fn resource_packs_stay_visible_even_when_modrinth_marks_them_client_side() {
        let text = r#"{"hits":[{"project_id":"pack","slug":"pack","title":"Pack","project_type":"resourcepack","server_side":"unsupported"}],"total_hits":1}"#;
        assert!(parse_search(text).unwrap().hits.is_empty());
        assert_eq!(
            parse_search_for(ContentKind::ResourcePacks, text)
                .unwrap()
                .hits
                .len(),
            1
        );
    }

    #[test]
    fn parses_live_tag_lists() {
        let game_versions = r#"[{"version":"26.4","version_type":"release","date":"2026-12-01"},{"version":"26.3","version_type":"release","date":"2026-11-01"}]"#;
        let loaders = r#"[{"name":"fabric","supported_project_types":["mod","modpack"]},{"name":"paper","supported_project_types":["plugin"]}]"#;
        let categories = r#"[{"name":"adventure","project_type":"mod","header":"categories"},{"name":"optimization","project_type":"mod","header":"categories"}]"#;
        let tags = parse_tags(game_versions, loaders, categories).unwrap();
        assert_eq!(tags.game_versions, ["26.4", "26.3"]);
        assert_eq!(tags.loaders[0].name, "fabric");
        assert_eq!(tags.categories[0].name, "adventure");
    }

    #[test]
    fn parses_project_versions_with_files_and_dependencies() {
        let text = r#"[{
            "id":"version-1","name":"Release 1.0","version_number":"1.0","version_type":"release",
            "game_versions":["26.4"],"loaders":["fabric"],"date_published":"2026-01-01T00:00:00Z",
            "environment":"server_only",
            "files":[{"url":"https://example.test/Test-1.0.jar","filename":"Test-1.0.jar","primary":true,"size":1024}],
            "dependencies":[{"project_id":"dep","version_id":"dep-version","dependency_type":"required"}]
        }]"#;
        let versions = parse_versions(text).unwrap();
        assert_eq!(versions.len(), 1);
        assert_eq!(versions[0].version_number, "1.0");
        assert_eq!(versions[0].files[0].filename, "Test-1.0.jar");
        assert_eq!(
            versions[0].dependencies[0].project_id.as_deref(),
            Some("dep")
        );
    }

    #[test]
    fn exact_build_wins_when_the_server_version_is_present() {
        let versions = vec![
            version("1.0", &["26.3"], &["fabric"], "Test-1.0.jar"),
            version("2.0", &["26.4"], &["fabric"], "Test-2.0.jar"),
        ];
        let nearest = nearest_versions(&versions, "fabric", "26.4");
        let chosen = nearest.chosen.expect("exact choice");
        assert_eq!(chosen.game_version, "26.4");
        assert_eq!(chosen.version.version_number, "2.0");
        assert_eq!(chosen.relation, VersionRelation::Exact);
        assert!(chosen.exact);
        assert_eq!(nearest.older.unwrap().game_version, "26.3");
        assert!(nearest.newer.is_none());
    }

    #[test]
    fn nearest_older_and_newer_are_offered_when_no_exact_build_exists() {
        let versions = vec![
            version("1.0", &["26.3"], &["fabric"], "Test-1.0.jar"),
            version("2.0", &["26.6"], &["fabric"], "Test-2.0.jar"),
        ];
        let nearest = nearest_versions(&versions, "fabric", "26.4");
        assert_eq!(nearest.older.as_ref().unwrap().game_version, "26.3");
        assert_eq!(nearest.newer.as_ref().unwrap().game_version, "26.6");
        let chosen = nearest.chosen.expect("nearest choice");
        assert_eq!(chosen.game_version, "26.3");
        assert_eq!(chosen.relation, VersionRelation::Older);
        assert!(!chosen.exact);
    }

    #[test]
    fn tie_prefers_the_older_game_version() {
        let versions = vec![
            version("1.0", &["26.3"], &["fabric"], "Test-1.0.jar"),
            version("2.0", &["26.5"], &["fabric"], "Test-2.0.jar"),
        ];
        let nearest = nearest_versions(&versions, "fabric", "26.4");
        assert_eq!(nearest.chosen.unwrap().game_version, "26.3");
    }

    #[test]
    fn a_loader_mismatch_is_never_offered() {
        let versions = vec![version("1.0", &["26.4"], &["forge"], "Test-1.0.jar")];
        let nearest = nearest_versions(&versions, "fabric", "26.4");
        assert!(nearest.chosen.is_none());
        assert!(nearest.older.is_none());
        assert!(nearest.newer.is_none());
    }

    #[test]
    fn paper_accepts_any_bukkit_platform_but_not_a_mod_loader() {
        let versions = vec![
            version("1.0", &["26.3"], &["spigot"], "Plugin-1.0.jar"),
            version("2.0", &["26.4"], &["fabric"], "Mod-2.0.jar"),
        ];
        let nearest = nearest_versions(&versions, "paper", "26.4");
        let chosen = nearest.chosen.expect("spigot plugin is valid on Paper");
        assert_eq!(chosen.game_version, "26.3");
        assert_eq!(chosen.version.version_number, "1.0");
    }

    #[test]
    fn data_pack_nearest_uses_the_zip_not_a_jar() {
        let mut pack = version("1.0", &["26.3"], &["datapack"], "Pack-1.0.jar");
        pack.files.push(file("Pack-1.0.zip", 1024));
        let nearest = nearest_versions_for(ContentKind::DataPacks, &[pack], "datapack", "26.4");
        let chosen = nearest.chosen.expect("nearest data pack");
        assert_eq!(chosen.file.filename, "Pack-1.0.zip");
        assert_eq!(chosen.game_version, "26.3");
    }

    #[test]
    fn no_versions_returns_no_choice() {
        let nearest = nearest_versions(&[], "fabric", "26.4");
        assert!(nearest.chosen.is_none());
        assert!(nearest.older.is_none());
        assert!(nearest.newer.is_none());
    }

    #[test]
    fn dotted_versions_compare_as_numbers() {
        assert!(version_key("1.21.10") > version_key("1.21.8"));
        assert!(version_key("26.4") > version_key("26.3"));
        assert_eq!(version_key("v26.4"), vec![26, 4]);
    }

    #[test]
    fn curated_fallback_filters_by_kind_loader_and_query() {
        let mut request = SearchRequest::new(ContentKind::Mods);
        request.loader = Some("fabric".to_string());
        request.game_version = Some("1.21.4".to_string());
        let page = curated_search(&request);
        assert!(page.fallback, "the page must say it is the fallback list");
        assert_eq!(page.total_hits as usize, page.hits.len());
        let slugs: Vec<&str> = page.hits.iter().map(|hit| hit.slug.as_str()).collect();
        assert!(slugs.contains(&"fabric-api"), "{slugs:?}");
        assert!(slugs.contains(&"lithium"), "{slugs:?}");
        assert!(
            !slugs.contains(&"create"),
            "Forge-only mod leaked: {slugs:?}"
        );
        assert!(
            page.hits
                .iter()
                .all(|hit| hit.categories.iter().any(|name| name == "fabric")),
            "every fallback hit must fit the loader filter"
        );

        request.query = "lith".to_string();
        let page = curated_search(&request);
        assert_eq!(page.hits.len(), 1);
        assert_eq!(page.hits[0].slug, "lithium");

        let mut plugins = SearchRequest::new(ContentKind::Plugins);
        plugins.loader = Some("paper".to_string());
        plugins.query = "luck".to_string();
        let page = curated_search(&plugins);
        assert_eq!(page.hits.len(), 1);
        assert_eq!(page.hits[0].slug, "luckperms");
        assert!(page.hits[0].categories.iter().any(|name| name == "paper"));
        assert!(
            page.hits.iter().all(|hit| hit.project_type == "plugin"),
            "plugin fallback hits keep their project type"
        );
    }
}
