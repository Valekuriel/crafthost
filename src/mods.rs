//! Installed plugin/mod files for one server, plus the small rename rules that
//! enable and disable them.
//!
//! The folder is always `mods/` or `plugins/` under the server root. Only direct
//! child files are listed and changed, so a symlink or a hand-made path cannot
//! escape that folder.

use std::fs;
use std::path::{Path, PathBuf};

use crate::files::InstallDestination;

/// The catalog a server owner can browse. Only Modrinth is built in; the
/// CurseForge entry opens the key explanation until its client is added.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Provider {
    #[default]
    Modrinth,
    CurseForge,
}

impl Provider {
    pub fn label(self) -> &'static str {
        match self {
            Self::Modrinth => "Modrinth",
            Self::CurseForge => "CurseForge",
        }
    }

    pub fn key_url(self) -> &'static str {
        match self {
            Self::Modrinth => "https://modrinth.com",
            Self::CurseForge => "https://console.curseforge.com/",
        }
    }
}

/// The suffix Minecraft server launchers use for a file that is present but
/// must not load.
pub const DISABLED_SUFFIX: &str = ".disabled";

/// Which installed files the Mods tab shows before the typed filter is applied.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LoadFilter {
    #[default]
    All,
    Enabled,
    NotLoaded,
}

impl LoadFilter {
    pub const ALL: [Self; 3] = [Self::All, Self::Enabled, Self::NotLoaded];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Enabled => "Enabled",
            Self::NotLoaded => "Not loaded",
        }
    }

    fn matches(self, enabled: bool) -> bool {
        match self {
            Self::All => true,
            Self::Enabled => enabled,
            Self::NotLoaded => !enabled,
        }
    }
}

/// One predicate for the Mods tab filter. The typed text matches the display
/// name, slug and author without case; the load filter is applied at the same
/// time, so a status choice and the search text combine instead of replacing
/// each other.
pub fn matches_filter(
    query: &str,
    name: &str,
    slug: &str,
    author: &str,
    load: LoadFilter,
    enabled: bool,
) -> bool {
    if !load.matches(enabled) {
        return false;
    }
    let query = query.trim().to_lowercase();
    query.is_empty()
        || name.to_lowercase().contains(&query)
        || slug.to_lowercase().contains(&query)
        || author.to_lowercase().contains(&query)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledFile {
    /// The file name on disk, including `.disabled` when disabled.
    pub name: String,
    /// The name without `.disabled`, used for the enable/disable action.
    pub base_name: String,
    pub disabled: bool,
    pub size: u64,
}

impl InstalledFile {
    pub fn display_name(&self) -> &str {
        &self.base_name
    }

    pub fn state_label(&self) -> &'static str {
        if self.disabled {
            "not loaded"
        } else {
            "enabled"
        }
    }
}

/// Reads the server's plugin or mod folder. A missing folder is an empty list,
/// not an error: a server without mods has nothing to manage.
pub fn scan(
    server_dir: &Path,
    destination: InstallDestination,
) -> Result<Vec<InstalledFile>, String> {
    let folder = server_dir.join(destination.folder());
    let read = match fs::read_dir(&folder) {
        Ok(read) => read,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("Could not read {}: {error}", folder.display())),
    };
    let mut files = Vec::new();
    for entry in read {
        let entry =
            entry.map_err(|error| format!("Could not read {}: {error}", folder.display()))?;
        let file_type = entry
            .file_type()
            .map_err(|error| format!("Could not read {}: {error}", entry.path().display()))?;
        if !file_type.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some((base_name, disabled)) = split_disabled(&name) else {
            continue;
        };
        if !is_plugin_file(&base_name) {
            continue;
        }
        files.push(InstalledFile {
            name,
            base_name,
            disabled,
            size: entry.metadata().map(|meta| meta.len()).unwrap_or(0),
        });
    }
    files.sort_by(|a, b| {
        a.base_name
            .to_ascii_lowercase()
            .cmp(&b.base_name.to_ascii_lowercase())
    });
    Ok(files)
}

fn is_plugin_file(name: &str) -> bool {
    name.to_ascii_lowercase().ends_with(".jar")
}

fn split_disabled(name: &str) -> Option<(String, bool)> {
    if let Some(stem) = name.strip_suffix(DISABLED_SUFFIX) {
        if stem.is_empty() || !is_plugin_file(stem) {
            return None;
        }
        return Some((stem.to_string(), true));
    }
    is_plugin_file(name).then(|| (name.to_string(), false))
}

/// Path of one installed file inside the folder. The name is taken from a real
/// directory entry, never from a remote result, so it has no separators.
pub fn file_path(server_dir: &Path, destination: InstallDestination, name: &str) -> PathBuf {
    server_dir.join(destination.folder()).join(name)
}

/// Renames a plugin/mod to add or remove `.disabled`. The target must not
/// already exist, so the action cannot replace another file by accident.
pub fn set_enabled(
    server_dir: &Path,
    destination: InstallDestination,
    file: &InstalledFile,
    enabled: bool,
) -> Result<(), String> {
    let folder = server_dir.join(destination.folder());
    let target_name = if enabled {
        file.base_name.clone()
    } else {
        format!("{}{DISABLED_SUFFIX}", file.base_name)
    };
    if target_name == file.name {
        return Ok(());
    }
    // A name from `scan` is one path component; reject anything else even if a
    // caller builds an `InstalledFile` by hand.
    if Path::new(&file.name).components().count() != 1
        || Path::new(&target_name).components().count() != 1
    {
        return Err("That file name is not inside the plugin or mod folder.".to_string());
    }
    let source = folder.join(&file.name);
    let target = folder.join(&target_name);
    if !source.is_file() {
        return Err(format!("{} is no longer in the folder.", file.name));
    }
    if target.exists() {
        return Err(format!(
            "{} already exists; Crafthost will not replace it.",
            target_name
        ));
    }
    fs::rename(&source, &target).map_err(|error| format!("Could not rename {}: {error}", file.name))
}

/// Deletes one installed file. The caller asks for confirmation first.
pub fn delete(
    server_dir: &Path,
    destination: InstallDestination,
    file: &InstalledFile,
) -> Result<(), String> {
    if Path::new(&file.name).components().count() != 1 {
        return Err("That file name is not inside the plugin or mod folder.".to_string());
    }
    let path = file_path(server_dir, destination, &file.name);
    if !path.is_file() {
        return Err(format!("{} is no longer in the folder.", file.name));
    }
    fs::remove_file(&path).map_err(|error| format!("Could not delete {}: {error}", file.name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn scratch(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "crafthost-mods-{name}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(dir.join("plugins")).unwrap();
        dir
    }

    fn entry(name: &str) -> InstalledFile {
        let disabled = name.ends_with(DISABLED_SUFFIX);
        InstalledFile {
            name: name.to_string(),
            base_name: name
                .strip_suffix(DISABLED_SUFFIX)
                .unwrap_or(name)
                .to_string(),
            disabled,
            size: 1,
        }
    }

    #[test]
    fn scan_lists_jars_and_their_disabled_twins_only() {
        let dir = scratch("scan");
        fs::write(dir.join("plugins/Alpha.jar"), b"a").unwrap();
        fs::write(dir.join("plugins/Beta.jar.disabled"), b"b").unwrap();
        fs::write(dir.join("plugins/notes.txt"), b"c").unwrap();
        fs::write(dir.join("plugins/archive.zip"), b"d").unwrap();
        fs::create_dir(dir.join("plugins/Folder.jar")).unwrap();

        let files = scan(&dir, InstallDestination::Plugins).unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].base_name, "Alpha.jar");
        assert!(!files[0].disabled);
        assert_eq!(files[1].base_name, "Beta.jar");
        assert!(files[1].disabled);
        assert!(scan(&dir, InstallDestination::Mods).unwrap().is_empty());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn disable_and_enable_round_trip_through_the_disabled_suffix() {
        let dir = scratch("toggle");
        fs::write(dir.join("plugins/Alpha.jar"), b"a").unwrap();
        let files = scan(&dir, InstallDestination::Plugins).unwrap();

        set_enabled(&dir, InstallDestination::Plugins, &files[0], false).unwrap();
        assert!(dir.join("plugins/Alpha.jar.disabled").is_file());
        assert!(!dir.join("plugins/Alpha.jar").exists());

        let files = scan(&dir, InstallDestination::Plugins).unwrap();
        assert!(files[0].disabled);
        set_enabled(&dir, InstallDestination::Plugins, &files[0], true).unwrap();
        assert!(dir.join("plugins/Alpha.jar").is_file());
        assert!(!dir.join("plugins/Alpha.jar.disabled").exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_taken_disabled_name_is_not_overwritten() {
        let dir = scratch("collision");
        fs::write(dir.join("plugins/Alpha.jar"), b"a").unwrap();
        fs::write(dir.join("plugins/Alpha.jar.disabled"), b"b").unwrap();
        let files = scan(&dir, InstallDestination::Plugins).unwrap();
        let enabled = files.iter().find(|file| !file.disabled).unwrap();
        let error = set_enabled(&dir, InstallDestination::Plugins, enabled, false).unwrap_err();
        assert!(error.contains("already exists"));
        assert!(dir.join("plugins/Alpha.jar.disabled").is_file());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn delete_removes_only_the_named_file() {
        let dir = scratch("delete");
        fs::write(dir.join("plugins/Alpha.jar"), b"a").unwrap();
        fs::write(dir.join("plugins/Beta.jar"), b"b").unwrap();
        let files = scan(&dir, InstallDestination::Plugins).unwrap();
        delete(&dir, InstallDestination::Plugins, &files[0]).unwrap();
        assert!(!dir.join("plugins/Alpha.jar").exists());
        assert!(dir.join("plugins/Beta.jar").is_file());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn filter_matches_name_slug_and_author_ignoring_case() {
        for query in ["cool", "COOL-MOD", "aLiCe"] {
            assert!(
                matches_filter(
                    query,
                    "Cool Mod",
                    "cool-mod",
                    "Alice",
                    LoadFilter::All,
                    true
                ),
                "{query:?} should match one of the three fields"
            );
        }
    }

    #[test]
    fn filter_returns_all_for_empty_text_and_none_for_no_match() {
        assert!(matches_filter(
            "  ",
            "Cool Mod",
            "cool-mod",
            "Alice",
            LoadFilter::All,
            true
        ));
        assert!(!matches_filter(
            "unrelated",
            "Cool Mod",
            "cool-mod",
            "Alice",
            LoadFilter::All,
            true
        ));
    }

    #[test]
    fn filter_combines_with_the_load_state() {
        let name = "Cool Mod";
        let slug = "cool-mod";
        let author = "Alice";
        assert!(matches_filter(
            "cool",
            name,
            slug,
            author,
            LoadFilter::NotLoaded,
            false
        ));
        assert!(!matches_filter(
            "cool",
            name,
            slug,
            author,
            LoadFilter::NotLoaded,
            true
        ));
        assert!(matches_filter(
            "cool",
            name,
            slug,
            author,
            LoadFilter::Enabled,
            true
        ));
        assert!(!matches_filter(
            "cool",
            name,
            slug,
            author,
            LoadFilter::Enabled,
            false
        ));
    }

    #[test]
    fn a_hand_built_name_with_a_separator_is_refused() {
        let dir = scratch("escape");
        let bad = entry("../Alpha.jar");
        assert!(set_enabled(&dir, InstallDestination::Plugins, &bad, false).is_err());
        assert!(delete(&dir, InstallDestination::Plugins, &bad).is_err());
        let _ = fs::remove_dir_all(dir);
    }
}
