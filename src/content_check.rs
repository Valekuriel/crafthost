//! Server-start checks for installed mods and plugins.
//!
//! The panel collects these warnings when a server starts and stores them for
//! display. A missing required dependency, a build for the wrong Minecraft
//! version or loader, and a client-only Fabric mod are reported once per
//! affected file.

use std::fs::File;
use std::io::Read;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::content_install::{InstallContentKind, InstallRecord};
use crate::content_source::{self, ContentKind};

/// One warning from the last server start.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentWarning {
    /// `missing_dependency`, `wrong_version`, `wrong_loader` or `client_only`.
    pub kind: String,
    pub file_name: String,
    pub title: String,
    pub message: String,
}

fn enabled_key(kind: InstallContentKind, name: &str) -> (InstallContentKind, String) {
    (kind, name.to_ascii_lowercase())
}

/// Builds the start warnings for the active mods and plugins. `enabled_files`
/// lists the file names that are present and not disabled; records whose file
/// is missing or disabled produce no warning because the server will not load
/// them.
pub fn startup_warnings(
    software: &str,
    server_version: &str,
    records: &[InstallRecord],
    enabled_files: &[(InstallContentKind, String)],
) -> Vec<ContentWarning> {
    let active: std::collections::HashSet<(InstallContentKind, String)> = enabled_files
        .iter()
        .map(|(kind, name)| enabled_key(*kind, name))
        .collect();
    let mut active_records: Vec<&InstallRecord> = Vec::new();
    for record in records {
        if !matches!(
            record.kind,
            InstallContentKind::Mods | InstallContentKind::Plugins
        ) {
            continue;
        }
        if active.contains(&enabled_key(record.kind, &record.file_name)) {
            active_records.push(record);
        }
    }
    let mut warnings = Vec::new();
    for record in &active_records {
        let content_kind = match record.kind {
            InstallContentKind::Mods => ContentKind::Mods,
            InstallContentKind::Plugins => ContentKind::Plugins,
            _ => continue,
        };
        let loaders: Vec<String> = record
            .loader
            .split('/')
            .map(str::trim)
            .filter(|loader| !loader.is_empty())
            .map(str::to_string)
            .collect();
        if !content_source::loaders_match_software(content_kind, software, &loaders) {
            let build_loader = if loaders.is_empty() {
                "no loader".to_string()
            } else {
                loaders.join("/")
            };
            warnings.push(ContentWarning {
                kind: "wrong_loader".to_string(),
                file_name: record.file_name.clone(),
                title: record.title.clone(),
                message: format!(
                    "{} was built for {}, but this server runs {}.",
                    record.file_name, build_loader, software
                ),
            });
        }
        let expected_version = record.game_version.trim();
        if !server_version.trim().is_empty()
            && !expected_version.eq_ignore_ascii_case(server_version.trim())
        {
            warnings.push(ContentWarning {
                kind: "wrong_version".to_string(),
                file_name: record.file_name.clone(),
                title: record.title.clone(),
                message: format!(
                    "{} was built for Minecraft {}, but this server runs Minecraft {}.",
                    record.file_name,
                    if expected_version.is_empty() {
                        "an unknown version"
                    } else {
                        expected_version
                    },
                    server_version.trim()
                ),
            });
        }
        for dependency in &record.required_dependencies {
            let installed = active_records.iter().find(|other| {
                other.kind == record.kind
                    && (other.project_id == dependency.project_id
                        || (!dependency.slug.is_empty()
                            && other.slug.eq_ignore_ascii_case(&dependency.slug)))
            });
            let label = if dependency.title.trim().is_empty() {
                if dependency.slug.trim().is_empty() {
                    dependency.project_id.as_str()
                } else {
                    dependency.slug.as_str()
                }
            } else {
                dependency.title.as_str()
            };
            match installed {
                None => warnings.push(ContentWarning {
                    kind: "missing_dependency".to_string(),
                    file_name: record.file_name.clone(),
                    title: record.title.clone(),
                    message: format!(
                        "Missing required dependency {label}, needed by {}.",
                        record.file_name
                    ),
                }),
                Some(other) => {
                    if let Some(required) = dependency
                        .version_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|id| !id.is_empty())
                    {
                        if !other.version_id.is_empty() && other.version_id != required {
                            warnings.push(ContentWarning {
                                kind: "wrong_version".to_string(),
                                file_name: record.file_name.clone(),
                                title: record.title.clone(),
                                message: format!(
                                    "{} requires {label} build {required}, but {} is installed.",
                                    record.file_name, other.file_name
                                ),
                            });
                        }
                    }
                }
            }
        }
    }
    warnings
}

/// Checks enabled mod jars for Fabric metadata that marks the mod as
/// client-only. Only local server folders are read; a missing folder or an
/// unreadable jar is skipped so a start is never blocked by this check.
/// `enabled_files` lists the files in `mods/` that are not disabled.
pub fn jar_mod_warnings(
    root: &Path,
    enabled_files: &[(InstallContentKind, String)],
) -> Vec<ContentWarning> {
    const MAX_METADATA_BYTES: u64 = 64 * 1024;
    let mods = root.join("mods");
    let mut warnings = Vec::new();
    for (kind, file_name) in enabled_files {
        if *kind != InstallContentKind::Mods || !file_name.to_ascii_lowercase().ends_with(".jar") {
            continue;
        }
        let path = mods.join(file_name);
        let Ok(file) = File::open(&path) else {
            continue;
        };
        let Ok(mut archive) = zip::ZipArchive::new(file) else {
            continue;
        };
        let Ok(entry) = archive.by_name("fabric.mod.json") else {
            continue;
        };
        let mut text = String::new();
        if entry
            .take(MAX_METADATA_BYTES + 1)
            .read_to_string(&mut text)
            .is_err()
            || text.len() as u64 > MAX_METADATA_BYTES
        {
            continue;
        }
        let Ok(metadata) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        let client_only = metadata
            .get("environment")
            .and_then(|value| value.as_str())
            .is_some_and(|value| value.trim().eq_ignore_ascii_case("client"));
        if !client_only {
            continue;
        }
        let title = metadata
            .get("name")
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| file_name.trim_end_matches(".jar").to_string());
        warnings.push(ContentWarning {
            kind: "client_only".to_string(),
            file_name: file_name.clone(),
            title,
            message: format!(
                "{file_name} is marked client-only in its Fabric metadata and cannot run on a server. Remove it from the mods folder."
            ),
        });
    }
    warnings
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::content_install::RequiredDependency;

    fn record(
        slug: &str,
        title: &str,
        kind: InstallContentKind,
        loader: &str,
        game_version: &str,
        file_name: &str,
    ) -> InstallRecord {
        InstallRecord {
            project_id: format!("id-{slug}"),
            slug: slug.to_string(),
            title: title.to_string(),
            version_id: "version-1".to_string(),
            version_number: "1.0".to_string(),
            game_version: game_version.to_string(),
            loader: loader.to_string(),
            kind,
            file_name: file_name.to_string(),
            installed_at_unix: 0,
            required_dependencies: Vec::new(),
        }
    }

    #[test]
    fn reports_a_missing_required_dependency() {
        let mut main = record(
            "main",
            "Main Mod",
            InstallContentKind::Mods,
            "fabric",
            "1.21.4",
            "main-1.0.jar",
        );
        main.required_dependencies.push(RequiredDependency {
            project_id: "id-library".to_string(),
            version_id: Some("version-lib".to_string()),
            slug: "library".to_string(),
            title: "Library".to_string(),
        });
        let enabled = vec![(InstallContentKind::Mods, "main-1.0.jar".to_string())];
        let warnings = startup_warnings("fabric", "1.21.4", &[main], &enabled);
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].kind, "missing_dependency");
        assert!(warnings[0].message.contains("Library"));
    }

    #[test]
    fn dependency_present_removes_the_missing_warning_but_wrong_version_is_reported() {
        let mut main = record(
            "main",
            "Main Mod",
            InstallContentKind::Mods,
            "fabric",
            "1.21.4",
            "main-1.0.jar",
        );
        main.required_dependencies.push(RequiredDependency {
            project_id: "id-library".to_string(),
            version_id: Some("version-lib-2".to_string()),
            slug: "library".to_string(),
            title: "Library".to_string(),
        });
        let library = record(
            "library",
            "Library",
            InstallContentKind::Mods,
            "fabric",
            "1.21.4",
            "library-1.0.jar",
        );
        let enabled = vec![
            (InstallContentKind::Mods, "main-1.0.jar".to_string()),
            (InstallContentKind::Mods, "library-1.0.jar".to_string()),
        ];
        let warnings = startup_warnings("fabric", "1.21.4", &[main, library], &enabled);
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].kind, "wrong_version");
        assert!(warnings[0].message.contains("Library"));
    }

    #[test]
    fn reports_wrong_minecraft_version_and_loader_but_skips_disabled_files() {
        let wrong_version = record(
            "old",
            "Old Mod",
            InstallContentKind::Mods,
            "fabric",
            "1.20.1",
            "old-1.0.jar",
        );
        let wrong_loader = record(
            "forge-mod",
            "Forge Mod",
            InstallContentKind::Mods,
            "forge",
            "1.21.4",
            "forge-mod-1.0.jar",
        );
        let disabled = record(
            "off",
            "Off Mod",
            InstallContentKind::Mods,
            "forge",
            "1.20.1",
            "off-1.0.jar",
        );
        let enabled = vec![
            (InstallContentKind::Mods, "old-1.0.jar".to_string()),
            (InstallContentKind::Mods, "forge-mod-1.0.jar".to_string()),
        ];
        let warnings = startup_warnings(
            "fabric",
            "1.21.4",
            &[wrong_version, wrong_loader, disabled],
            &enabled,
        );
        assert_eq!(warnings.len(), 2);
        assert!(warnings
            .iter()
            .any(|warning| warning.kind == "wrong_version"));
        assert!(warnings
            .iter()
            .any(|warning| warning.kind == "wrong_loader"));
        assert!(warnings
            .iter()
            .all(|warning| warning.file_name != "off-1.0.jar"));
    }

    #[test]
    fn jar_check_flags_client_only_fabric_mods_and_skips_server_mods() {
        let dir =
            std::env::temp_dir().join(format!("crafthost-content-check-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mods = dir.join("mods");
        std::fs::create_dir_all(&mods).unwrap();
        let write_jar = |name: &str, metadata: &str| {
            let file = std::fs::File::create(mods.join(name)).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            zip.start_file("fabric.mod.json", zip::write::SimpleFileOptions::default())
                .unwrap();
            std::io::Write::write_all(&mut zip, metadata.as_bytes()).unwrap();
            zip.finish().unwrap();
        };
        write_jar(
            "sodium.jar",
            r#"{"schemaVersion":1,"id":"sodium","name":"Sodium","environment":"client"}"#,
        );
        write_jar(
            "lithium.jar",
            r#"{"schemaVersion":1,"id":"lithium","name":"Lithium","environment":"*"}"#,
        );
        std::fs::write(mods.join("broken.jar"), b"not a zip").unwrap();
        let enabled = vec![
            (InstallContentKind::Mods, "sodium.jar".to_string()),
            (InstallContentKind::Mods, "lithium.jar".to_string()),
            (InstallContentKind::Mods, "broken.jar".to_string()),
            (InstallContentKind::Plugins, "sodium.jar".to_string()),
        ];
        let warnings = jar_mod_warnings(&dir, &enabled);
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].kind, "client_only");
        assert_eq!(warnings[0].file_name, "sodium.jar");
        assert_eq!(warnings[0].title, "Sodium");
        assert!(warnings[0].message.contains("client-only"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn plugins_accept_any_bukkit_platform() {
        let plugin = record(
            "essentials",
            "Essentials",
            InstallContentKind::Plugins,
            "spigot",
            "1.21.4",
            "essentials-1.0.jar",
        );
        let enabled = vec![(
            InstallContentKind::Plugins,
            "essentials-1.0.jar".to_string(),
        )];
        let warnings = startup_warnings("paper", "1.21.4", &[plugin], &enabled);
        assert!(warnings.is_empty());
    }
}
