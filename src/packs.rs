//! Required resource packs for one server.
//!
//! Several packs can be selected. Crafthost merges them, top of the list first,
//! into one real resource pack. The merged archive is written outside the
//! server folder so it never appears as another installed pack. Only the
//! finished ZIP is hashed and served.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::content_install;

/// A finished merged pack. `sha1` is the hash of the bytes on disk, after the
/// ZIP central directory was completed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuiltPack {
    pub path: PathBuf,
    pub sha1: String,
    pub count: usize,
}

pub fn selection_path(app_data: &Path, server_id: &str) -> PathBuf {
    let id = content_install::sanitize_install_name(server_id).unwrap_or_else(|_| "server".into());
    app_data.join("required-packs").join(format!("{id}.json"))
}

pub fn load_selection(path: &Path) -> Vec<String> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(names) = serde_json::from_str::<Vec<String>>(&text) else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    names
        .into_iter()
        .filter(|name| content_install::sanitize_install_name(name).is_ok())
        .filter(|name| seen.insert(name.to_ascii_lowercase()))
        .collect()
}

pub fn save_selection(path: &Path, names: &[String]) -> Result<(), String> {
    let Some(parent) = path.parent() else {
        return Err("The required-pack list has no folder.".to_string());
    };
    fs::create_dir_all(parent)
        .map_err(|error| format!("Could not create {}: {error}", parent.display()))?;
    let text = serde_json::to_string_pretty(names)
        .map_err(|error| format!("Could not encode the required-pack list: {error}"))?;
    fs::write(path, text).map_err(|error| format!("Could not write {}: {error}", path.display()))
}

/// Checks every resource-pack ZIP in one server's `resourcepacks` folder.
/// The keys are lower-case file names so the Installed list can look up one
/// short reason without opening each ZIP on every frame. An empty folder or a
/// missing folder gives an empty map.
pub fn check_installed_packs(server_dir: &Path) -> HashMap<String, Result<(), String>> {
    let mut checks = HashMap::new();
    let Ok(entries) = fs::read_dir(server_dir.join("resourcepacks")) else {
        return checks;
    };
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.to_ascii_lowercase().ends_with(".zip") {
            continue;
        }
        let result = check_pack_file(&entry.path());
        checks.insert(name.to_ascii_lowercase(), result);
    }
    checks
}

/// Checks one resource-pack ZIP before it is offered for serving. It accepts
/// the old `pack_format` / `supported_formats` metadata and the modern
/// `min_format` / `max_format` pair added in Minecraft 1.21.9. `pack.mcmeta`
/// must be a root entry in the ZIP.
pub fn check_pack_file(path: &Path) -> Result<(), String> {
    let file = fs::File::open(path).map_err(|_| "Could not open the pack file".to_string())?;
    let mut archive = zip::ZipArchive::new(file).map_err(|_| "Not a valid ZIP file".to_string())?;
    let meta = read_root_meta(&mut archive)?;
    let value: Value =
        serde_json::from_slice(&meta).map_err(|_| "pack.mcmeta is not valid JSON".to_string())?;
    validate_pack_meta(&value)
}

fn read_root_meta<R: Read + Seek>(archive: &mut zip::ZipArchive<R>) -> Result<Vec<u8>, String> {
    let mut nested = false;
    let mut root_index = None;
    for index in 0..archive.len() {
        let entry = archive
            .by_index(index)
            .map_err(|_| "Could not read the ZIP".to_string())?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().replace('\\', "/");
        if name == "pack.mcmeta" {
            root_index = Some(index);
            break;
        }
        if name
            .rsplit('/')
            .next()
            .is_some_and(|base| base.eq_ignore_ascii_case("pack.mcmeta"))
        {
            nested = true;
        }
    }
    let Some(index) = root_index else {
        return Err(if nested {
            "pack.mcmeta is not at the zip root".to_string()
        } else {
            "pack.mcmeta is missing from the zip".to_string()
        });
    };
    let mut entry = archive
        .by_index(index)
        .map_err(|_| "Could not read pack.mcmeta".to_string())?;
    let mut bytes = Vec::new();
    entry
        .read_to_end(&mut bytes)
        .map_err(|_| "Could not read pack.mcmeta".to_string())?;
    Ok(bytes)
}

fn validate_pack_meta(value: &Value) -> Result<(), String> {
    let Some(pack) = value.get("pack").and_then(Value::as_object) else {
        return Err("pack.mcmeta has no pack section".to_string());
    };
    let any_format = [
        "pack_format",
        "supported_formats",
        "min_format",
        "max_format",
    ]
    .iter()
    .any(|key| pack.contains_key(*key));
    if !any_format {
        return Err("pack.mcmeta does not declare a pack format".to_string());
    }
    let legacy = pack.get("pack_format").is_some_and(is_format_number)
        || pack
            .get("supported_formats")
            .is_some_and(valid_supported_formats);
    let modern = match (pack.get("min_format"), pack.get("max_format")) {
        (Some(min), Some(max)) => {
            is_format_value(min) && is_format_value(max) && format_range_is_ordered(min, max)
        }
        _ => false,
    };
    if legacy || modern {
        Ok(())
    } else {
        Err("pack.mcmeta has an invalid pack format".to_string())
    }
}

fn is_format_number(value: &Value) -> bool {
    value.as_u64().is_some()
}

/// A format is one integer or `[major]` / `[major, minor]`, as used since
/// Minecraft 1.21.9. Some modern packs also write their range as `[93]`.
fn is_format_value(value: &Value) -> bool {
    if is_format_number(value) {
        return true;
    }
    let Some(items) = value.as_array() else {
        return false;
    };
    (1..=2).contains(&items.len()) && items.iter().all(is_format_number)
}

fn valid_supported_formats(value: &Value) -> bool {
    if is_format_number(value) {
        return true;
    }
    if let Some(items) = value.as_array() {
        return (1..=2).contains(&items.len()) && items.iter().all(is_format_number);
    }
    if let Some(range) = value.as_object() {
        return range.get("min_inclusive").is_some_and(is_format_value)
            && range.get("max_inclusive").is_some_and(is_format_value);
    }
    false
}

fn format_parts(value: &Value, is_max: bool) -> Option<(u64, u64)> {
    if let Some(number) = value.as_u64() {
        return Some((number, if is_max { u64::MAX } else { 0 }));
    }
    let items = value.as_array()?;
    let major = items.first()?.as_u64()?;
    let minor = if items.len() == 2 {
        items[1].as_u64()?
    } else if is_max {
        u64::MAX
    } else {
        0
    };
    Some((major, minor))
}

fn format_range_is_ordered(min: &Value, max: &Value) -> bool {
    match (format_parts(min, false), format_parts(max, true)) {
        (Some(min), Some(max)) => min <= max,
        _ => false,
    }
}

/// Merges the selected packs into one ZIP. The first name has the highest
/// priority: its files win, then the next pack fills only missing paths. Every
/// source must be a real resource pack with a root `pack.mcmeta`.
pub fn build_required(
    server_dir: &Path,
    app_data: &Path,
    server_id: &str,
    names: &[String],
) -> Result<BuiltPack, String> {
    let mut selected = Vec::new();
    let mut seen_names = HashSet::new();
    for name in names {
        let clean = content_install::sanitize_install_name(name)?;
        if !clean.to_ascii_lowercase().ends_with(".zip") {
            return Err(format!("{clean} is not a resource-pack ZIP."));
        }
        if seen_names.insert(clean.to_ascii_lowercase()) {
            selected.push(clean);
        }
    }
    if selected.is_empty() {
        return Err("Choose at least one resource pack.".to_string());
    }

    let id = content_install::sanitize_install_name(server_id).unwrap_or_else(|_| "server".into());
    let output_dir = app_data.join("served-packs").join(&id);
    fs::create_dir_all(&output_dir)
        .map_err(|error| format!("Could not create {}: {error}", output_dir.display()))?;
    let target = output_dir.join("required.zip");
    let temp = output_dir.join(format!(
        ".required-{}-{}.tmp",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));

    let mut meta: Option<Vec<u8>> = None;
    let mut written = HashSet::new();
    let result = (|| -> Result<(), String> {
        {
            let mut file = fs::File::create(&temp)
                .map_err(|error| format!("Could not create {}: {error}", temp.display()))?;
            let mut zip = zip::ZipWriter::new(&mut file);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated)
                .unix_permissions(0o644);
            for (index, name) in selected.iter().enumerate() {
                let path = server_dir.join("resourcepacks").join(name);
                let source = fs::File::open(&path)
                    .map_err(|error| format!("Could not read {}: {error}", path.display()))?;
                let mut archive = zip::ZipArchive::new(source)
                    .map_err(|error| format!("{name} is not a valid ZIP: {error}"))?;
                let mut found_meta = None;
                for entry_index in 0..archive.len() {
                    let mut entry = archive
                        .by_index(entry_index)
                        .map_err(|error| format!("Could not read {name}: {error}"))?;
                    if entry.is_dir() {
                        continue;
                    }
                    let entry_name = entry.name().replace('\\', "/");
                    if entry_name == "pack.mcmeta" {
                        if index == 0 {
                            let mut bytes = Vec::new();
                            entry
                                .read_to_end(&mut bytes)
                                .map_err(|error| format!("Could not read pack.mcmeta: {error}"))?;
                            found_meta = Some(bytes);
                        }
                        continue;
                    }
                    if entry_name.starts_with("META-INF/") || !safe_entry(&entry_name) {
                        continue;
                    }
                    if !written.insert(entry_name.clone()) {
                        continue;
                    }
                    zip.start_file(&entry_name, options)
                        .map_err(|error| format!("Could not add {entry_name}: {error}"))?;
                    std::io::copy(&mut entry, &mut zip)
                        .map_err(|error| format!("Could not copy {entry_name}: {error}"))?;
                }
                if index == 0 {
                    meta = found_meta;
                }
            }

            let Some(meta) = meta else {
                return Err(format!(
                    "{} cannot be served: pack.mcmeta is missing from the zip.",
                    selected[0]
                ));
            };
            let mut value: Value = serde_json::from_slice(&meta).map_err(|_| {
                format!(
                    "{} cannot be served: pack.mcmeta is not valid JSON.",
                    selected[0]
                )
            })?;
            validate_pack_meta(&value)
                .map_err(|reason| format!("{} cannot be served: {reason}.", selected[0]))?;
            let pack = value
                .get_mut("pack")
                .and_then(Value::as_object_mut)
                .ok_or_else(|| format!("{} has no pack section in pack.mcmeta.", selected[0]))?;
            pack.insert(
                "description".to_string(),
                Value::String(format!(
                    "Crafthost required pack ({} pack{})",
                    selected.len(),
                    if selected.len() == 1 { "" } else { "s" }
                )),
            );
            let merged_meta = serde_json::to_vec_pretty(&value)
                .map_err(|error| format!("Could not encode pack.mcmeta: {error}"))?;
            zip.start_file("pack.mcmeta", options)
                .map_err(|error| format!("Could not add pack.mcmeta: {error}"))?;
            zip.write_all(&merged_meta)
                .map_err(|error| format!("Could not write pack.mcmeta: {error}"))?;
            zip.finish()
                .map_err(|error| format!("Could not finish the merged pack: {error}"))?;
            file.flush()
                .map_err(|error| format!("Could not flush the merged pack: {error}"))?;
            file.sync_all()
                .map_err(|error| format!("Could not sync the merged pack: {error}"))?;
        }
        if target.exists() {
            fs::remove_file(&target)
                .map_err(|error| format!("Could not replace {}: {error}", target.display()))?;
        }
        fs::rename(&temp, &target)
            .map_err(|error| format!("Could not finish {}: {error}", target.display()))?;
        Ok(())
    })();

    if let Err(error) = result {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }

    let sha1 = content_install::sha1_file(&target)?;
    Ok(BuiltPack {
        path: target,
        sha1,
        count: selected.len(),
    })
}

fn safe_entry(name: &str) -> bool {
    if name.is_empty() || name.starts_with('/') || name.contains('\0') {
        return false;
    }
    let parts: Vec<&str> = name.split('/').collect();
    !parts
        .iter()
        .any(|part| part.is_empty() || *part == "." || *part == "..")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Read};
    use zip::write::SimpleFileOptions;

    fn pack(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = SimpleFileOptions::default();
        for (name, bytes) in entries {
            writer.start_file(*name, options).unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "crafthost-packs-{name}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(dir.join("resourcepacks")).unwrap();
        dir
    }

    #[test]
    fn top_pack_wins_and_one_meta_is_written() {
        let dir = scratch("merge");
        let meta = br#"{"pack":{"pack_format":15,"description":"Top"}}"#;
        fs::write(
            dir.join("resourcepacks/Top.zip"),
            pack(&[
                ("pack.mcmeta", meta),
                ("assets/example/top.txt", b"top"),
                ("assets/example/both.txt", b"top-both"),
            ]),
        )
        .unwrap();
        fs::write(
            dir.join("resourcepacks/Bottom.zip"),
            pack(&[
                (
                    "pack.mcmeta",
                    br#"{"pack":{"pack_format":15,"description":"Bottom"}}"#,
                ),
                ("assets/example/bottom.txt", b"bottom"),
                ("assets/example/both.txt", b"bottom-both"),
            ]),
        )
        .unwrap();

        let built = build_required(
            &dir,
            &dir.join("app"),
            "server",
            &["Top.zip".to_string(), "Bottom.zip".to_string()],
        )
        .unwrap();
        assert_eq!(built.count, 2);
        assert_eq!(built.sha1, content_install::sha1_file(&built.path).unwrap());

        let file = fs::File::open(&built.path).unwrap();
        let mut archive = zip::ZipArchive::new(file).unwrap();
        assert_eq!(
            archive
                .file_names()
                .filter(|name| name.eq_ignore_ascii_case("pack.mcmeta"))
                .count(),
            1
        );
        let mut both = String::new();
        archive
            .by_name("assets/example/both.txt")
            .unwrap()
            .read_to_string(&mut both)
            .unwrap();
        assert_eq!(both, "top-both");
        let mut meta_text = String::new();
        archive
            .by_name("pack.mcmeta")
            .unwrap()
            .read_to_string(&mut meta_text)
            .unwrap();
        let value: Value = serde_json::from_str(&meta_text).unwrap();
        assert_eq!(value["pack"]["pack_format"], 15);
        assert!(value["pack"]["description"]
            .as_str()
            .unwrap()
            .contains("Crafthost required pack"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn the_selection_is_kept_per_server_and_reloads_in_order() {
        let root = scratch("selection");
        let first = selection_path(&root, "server-one");
        let second = selection_path(&root, "server-two");
        save_selection(&first, &["Alpha.zip".to_string(), "Zulu.zip".to_string()]).unwrap();
        assert_eq!(
            load_selection(&first),
            vec!["Alpha.zip".to_string(), "Zulu.zip".to_string()]
        );
        assert!(load_selection(&second).is_empty());
        save_selection(
            &first,
            &[
                "Alpha.zip".to_string(),
                "alpha.zip".to_string(),
                "Zulu.zip".to_string(),
            ],
        )
        .unwrap();
        assert_eq!(
            load_selection(&first),
            vec!["Alpha.zip".to_string(), "Zulu.zip".to_string()],
            "duplicate names must not stack twice"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_non_resource_zip_is_refused() {
        let dir = scratch("not-pack");
        fs::write(
            dir.join("resourcepacks/NoMeta.zip"),
            pack(&[("assets/example/a.txt", b"a")]),
        )
        .unwrap();
        let error = build_required(
            &dir,
            &dir.join("app"),
            "server",
            &["NoMeta.zip".to_string()],
        )
        .unwrap_err();
        assert!(error.contains("pack.mcmeta"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn modern_min_and_max_formats_are_accepted_and_kept_when_merged() {
        let dir = scratch("modern");
        let meta =
            br#"{"pack":{"min_format":[93],"max_format":[97],"description":"Default Dark Mode"}}"#;
        fs::write(
            dir.join("resourcepacks/Default-Dark-Mode-26.3-2026.12.0.zip"),
            pack(&[("pack.mcmeta", meta), ("assets/dark/icon.png", b"png")]),
        )
        .unwrap();
        let path = dir.join("resourcepacks/Default-Dark-Mode-26.3-2026.12.0.zip");
        assert_eq!(check_pack_file(&path), Ok(()));
        let checks = check_installed_packs(&dir);
        assert_eq!(
            checks.get("default-dark-mode-26.3-2026.12.0.zip"),
            Some(&Ok(()))
        );

        let built = build_required(
            &dir,
            &dir.join("app"),
            "server",
            &["Default-Dark-Mode-26.3-2026.12.0.zip".to_string()],
        )
        .unwrap();
        let file = fs::File::open(&built.path).unwrap();
        let mut archive = zip::ZipArchive::new(file).unwrap();
        let mut text = String::new();
        archive
            .by_name("pack.mcmeta")
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["pack"]["min_format"], serde_json::json!([93]));
        assert_eq!(value["pack"]["max_format"], serde_json::json!([97]));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn legacy_formats_and_supported_ranges_are_accepted() {
        let dir = scratch("legacy");
        let cases: [(&str, &[u8]); 4] = [
            (
                "Legacy.zip",
                br#"{"pack":{"pack_format":15,"description":"Legacy"}}"#,
            ),
            (
                "Range.zip",
                br#"{"pack":{"pack_format":15,"supported_formats":[15,18],"description":"Range"}}"#,
            ),
            (
                "ObjectRange.zip",
                br#"{"pack":{"pack_format":15,"supported_formats":{"min_inclusive":15,"max_inclusive":18},"description":"Object"}}"#,
            ),
            (
                "ModernInts.zip",
                br#"{"pack":{"min_format":93,"max_format":97,"description":"Modern"}}"#,
            ),
        ];
        for (name, meta) in cases {
            let path = dir.join("resourcepacks").join(name);
            fs::write(&path, pack(&[("pack.mcmeta", meta)])).unwrap();
            assert_eq!(check_pack_file(&path), Ok(()), "{name}");
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn invalid_or_missing_metadata_has_a_short_reason() {
        let dir = scratch("invalid");
        let cases: [(&str, Vec<u8>, &str); 6] = [
            (
                "NoFormat.zip",
                pack(&[("pack.mcmeta", br#"{"pack":{"description":"None"}}"#)]),
                "does not declare a pack format",
            ),
            (
                "BadFormat.zip",
                pack(&[("pack.mcmeta", br#"{"pack":{"pack_format":"15"}}"#)]),
                "invalid pack format",
            ),
            (
                "OnlyMin.zip",
                pack(&[("pack.mcmeta", br#"{"pack":{"min_format":93}}"#)]),
                "invalid pack format",
            ),
            (
                "Reversed.zip",
                pack(&[(
                    "pack.mcmeta",
                    br#"{"pack":{"min_format":[97,2],"max_format":[97,1]}}"#,
                )]),
                "invalid pack format",
            ),
            (
                "Nested.zip",
                pack(&[(
                    "Default-Dark-Mode/pack.mcmeta",
                    br#"{"pack":{"pack_format":15}}"#,
                )]),
                "not at the zip root",
            ),
            (
                "NoMeta.zip",
                pack(&[("assets/example/a.txt", b"a")]),
                "missing from the zip",
            ),
        ];
        for (name, bytes, expected) in cases {
            let path = dir.join("resourcepacks").join(name);
            fs::write(&path, bytes).unwrap();
            let error = check_pack_file(&path).unwrap_err();
            assert!(error.contains(expected), "{name}: {error}");
        }
        let broken = dir.join("resourcepacks/Broken.zip");
        fs::write(&broken, b"not a zip").unwrap();
        assert_eq!(
            check_pack_file(&broken).unwrap_err(),
            "Not a valid ZIP file"
        );
        let checks = check_installed_packs(&dir);
        assert!(checks["noformat.zip"].is_err());
        assert!(checks["nometa.zip"].is_err());
        assert!(!checks.contains_key("readme.txt"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn serving_an_invalid_pack_explains_the_reason() {
        let dir = scratch("serve-invalid");
        fs::write(
            dir.join("resourcepacks/NoFormat.zip"),
            pack(&[("pack.mcmeta", br#"{"pack":{"description":"None"}}"#)]),
        )
        .unwrap();
        let error = build_required(
            &dir,
            &dir.join("app"),
            "server",
            &["NoFormat.zip".to_string()],
        )
        .unwrap_err();
        assert!(error.contains("NoFormat.zip cannot be served"));
        assert!(error.contains("does not declare a pack format"));
        let _ = fs::remove_dir_all(dir);
    }
}
