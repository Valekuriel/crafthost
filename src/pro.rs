//! Pro mode: validation and safe defaults for a server the user runs manually.
//!
//! Pro mode never executes a shell string. A custom launch is split into an
//! argument list and handed to `Command` one argument at a time. Validation is
//! read-only: a rejected custom jar or folder is reported, never replaced or
//! deleted.

use std::fs;
use std::path::{Path, PathBuf};

use crate::minecraft;
use crate::model::ServerConfig;

pub const DEFAULT_JVM_ARGS: &str =
    "-XX:+UseG1GC -XX:+ParallelRefProcEnabled -XX:MaxGCPauseMillis=200";

/// A jar accepted for a Pro launch plus the loader name detected from it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetectedJar {
    pub software: String,
}

/// Checks that `path` is a readable JAR and looks like a launchable Java server.
///
/// This deliberately does not use the download validator: that function deletes
/// a file it rejects, which must never happen to a user-chosen jar.
pub fn validate_jar(path: &Path) -> Result<DetectedJar, String> {
    let metadata = fs::metadata(path)
        .map_err(|error| format!("Could not read {}: {error}", path.display()))?;
    if !metadata.is_file() {
        return Err(format!("{} is not a file.", path.display()));
    }
    if !path
        .extension()
        .map(|ext| ext.to_string_lossy().eq_ignore_ascii_case("jar"))
        .unwrap_or(false)
    {
        return Err(format!("{} is not a .jar file.", path.display()));
    }
    let file = fs::File::open(path).map_err(|error| format!("Could not open that jar: {error}"))?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|error| format!("{} is not a valid JAR archive: {error}", path.display()))?;
    if archive.is_empty() {
        return Err("That JAR archive is empty.".to_string());
    }

    let mut manifest = String::new();
    if let Ok(mut entry) = archive.by_name("META-INF/MANIFEST.MF") {
        use std::io::Read;
        entry
            .read_to_string(&mut manifest)
            .map_err(|error| format!("Could not read that jar's manifest: {error}"))?;
    }
    let main_class = manifest.lines().find_map(|line| {
        line.trim_start()
            .strip_prefix("Main-Class:")
            .map(|name| name.trim().to_string())
    });
    let main_class_exists = main_class
        .as_deref()
        .map(|name| {
            archive
                .by_name(&format!("{}.class", name.replace('.', "/")))
                .is_ok()
        })
        .unwrap_or(false);
    let has_server_main = archive.file_names().any(|name| {
        name == "net/minecraft/server/Main.class"
            || name == "net/minecraft/bundler/Main.class"
            || name.starts_with("net/neoforged/")
            || name.starts_with("io/papermc/paperclip/")
            || name == "velocity" // proxy bootstrap is usually via the manifest
    });
    let software = minecraft::detect_server_software(path).unwrap_or(minecraft::SOFTWARE_UNKNOWN);
    // A filename such as `forge-foo.jar` is not evidence by itself: the
    // archive must name an existing main class or contain a known server
    // entry point. `detect_server_software` is still used for the label.
    if !main_class_exists && !has_server_main {
        return Err(format!(
            "{} does not look like a launchable server jar (its Main-Class or known server entry point is missing).",
            path.display()
        ));
    }
    Ok(DetectedJar {
        software: software.to_string(),
    })
}

/// Points a config at a user-chosen jar. The jar is recorded, not copied over
/// or renamed. A jar outside the server folder is stored as an absolute path.
pub fn apply_custom_jar(cfg: &mut ServerConfig, jar: &Path) -> Result<DetectedJar, String> {
    let detected = validate_jar(jar)?;
    let stored = if let Ok(relative) = jar.strip_prefix(&cfg.dir) {
        if relative.as_os_str().is_empty() {
            jar.to_string_lossy().into_owned()
        } else {
            relative.to_string_lossy().into_owned()
        }
    } else {
        jar.to_string_lossy().into_owned()
    };
    cfg.jar = stored;
    cfg.software = detected.software.clone();
    // A chosen jar replaces a Forge/NeoForge @args launch; the user can still
    // enter a custom launch override afterwards.
    cfg.launch_args.clear();
    Ok(detected)
}

/// Points a config at an existing server folder, finding its jar without
/// changing any file in that folder.
pub fn apply_custom_folder(cfg: &mut ServerConfig, folder: &Path) -> Result<DetectedJar, String> {
    if !folder.is_dir() {
        return Err(format!("{} is not a folder.", folder.display()));
    }
    // Modern Forge/NeoForge folders launch through a generated args file, not
    // a root jar. Detect that layout first so importing one does not silently
    // turn it into a broken `-jar` launch.
    if let Some(args) = crate::loader::find_launch_args(folder) {
        if fs::metadata(&args).map(|meta| meta.len()).unwrap_or(0) == 0 {
            return Err(format!(
                "{} has an empty loader launch args file.",
                args.display()
            ));
        }
        let relative = args
            .strip_prefix(folder)
            .map_err(|_| format!("{} is outside the chosen folder.", args.display()))?
            .to_string_lossy()
            .into_owned();
        let software = if args
            .to_string_lossy()
            .to_ascii_lowercase()
            .contains("neoforged")
        {
            minecraft::SOFTWARE_NEOFORGE
        } else {
            minecraft::SOFTWARE_FORGE
        };
        cfg.dir = folder.to_path_buf();
        cfg.jar.clear();
        cfg.launch_args = relative;
        cfg.software = software.to_string();
        return Ok(DetectedJar {
            software: software.to_string(),
        });
    }
    let jars = minecraft::find_server_jars(folder);
    if jars.is_empty() {
        return Err(format!(
            "{} contains no .jar server file or loader launch args. Choose a folder that already holds a server.",
            folder.display()
        ));
    }
    // A folder can contain helper jars or an old broken jar before the real
    // server jar. Try each root jar, keeping server.jar first, and accept the
    // first one that validates instead of rejecting the whole folder.
    let mut first_error = None;
    let mut found = None;
    for jar_name in jars {
        match validate_jar(&folder.join(&jar_name)) {
            Ok(detected) => {
                found = Some((jar_name, detected));
                break;
            }
            Err(error) => {
                if first_error.is_none() {
                    first_error = Some(error);
                }
            }
        }
    }
    let Some((jar_name, detected)) = found else {
        return Err(first_error.unwrap_or_else(|| {
            format!("{} contains no launchable server jar.", folder.display())
        }));
    };
    cfg.dir = folder.to_path_buf();
    cfg.jar = jar_name;
    cfg.launch_args.clear();
    cfg.software = detected.software.clone();
    Ok(detected)
}

/// Splits a Pro launch string into arguments without a shell.
///
/// Single and double quotes group whitespace; quote characters are removed.
/// Backslashes are preserved literally so Windows paths work. Shell operators
/// are just ordinary characters in an argument and are never executed.
pub fn split_arguments(input: &str) -> Result<Vec<String>, String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut has_token = false;
    for ch in input.chars() {
        match quote {
            Some(open) => {
                if ch == open {
                    quote = None;
                } else {
                    current.push(ch);
                }
                has_token = true;
            }
            None => match ch {
                '"' | '\'' => {
                    quote = Some(ch);
                    has_token = true;
                }
                c if c.is_whitespace() => {
                    if has_token {
                        args.push(std::mem::take(&mut current));
                        has_token = false;
                    }
                }
                c => {
                    current.push(c);
                    has_token = true;
                }
            },
        }
    }
    if let Some(open) = quote {
        return Err(format!("The launch command has an unclosed {open} quote."));
    }
    if has_token {
        args.push(current);
    }
    Ok(args)
}

/// Reports problems that would make Start fail, before any process is spawned.
pub fn preflight(cfg: &ServerConfig) -> Result<(), String> {
    if !cfg.pro_mode {
        return Ok(());
    }
    if !cfg.dir.is_dir() {
        return Err(format!(
            "Pro mode: the server folder {} does not exist.",
            cfg.dir.display()
        ));
    }
    if !cfg.pro_launch_override.trim().is_empty() {
        let args = split_arguments(&cfg.pro_launch_override)?;
        if args.is_empty() {
            return Err("Pro mode: the custom launch command is empty.".to_string());
        }
        // If the custom command uses -jar, check that path now. Relative paths
        // are resolved against the server folder, exactly like Java will.
        for pair in args.windows(2) {
            if pair[0] == "-jar" && !pair[1].starts_with('-') {
                let mut jar = PathBuf::from(&pair[1]);
                if !jar.is_absolute() {
                    jar = cfg.dir.join(jar);
                }
                if !jar.is_file() {
                    return Err(format!(
                        "Pro mode: the custom command names {}, but that file does not exist.",
                        jar.display()
                    ));
                }
                validate_jar(&jar).map_err(|error| format!("Pro mode: {error}"))?;
            }
        }
        return Ok(());
    }
    if !cfg.has_launch_target() {
        return Err(format!(
            "Pro mode: {} is missing. Choose a jar/folder or fix the launch command; Crafthost will not download over your setup.",
            cfg.launch_description()
        ));
    }
    if cfg.launch_args.trim().is_empty() {
        validate_jar(&cfg.jar_path()).map_err(|error| format!("Pro mode: {error}"))?;
    }
    Ok(())
}

/// User-facing warnings for a Pro launch. These do not block Start: Pro means
/// the user can intentionally choose an unusual command.
pub fn warnings(cfg: &ServerConfig) -> Vec<String> {
    let mut warnings = Vec::new();
    if !cfg.pro_mode {
        return warnings;
    }
    if cfg.memory_min_mb > cfg.memory_max_mb {
        warnings.push("Initial memory is larger than maximum memory.".to_string());
    }
    if cfg.memory_max_mb < 512 {
        warnings.push("Maximum memory is below 512 MB; most servers will fail.".to_string());
    }
    if !cfg.pro_launch_override.trim().is_empty() {
        match split_arguments(&cfg.pro_launch_override) {
            Ok(args) => {
                if !args
                    .iter()
                    .any(|arg| arg == "-jar" || arg == "-cp" || arg == "--module-path")
                {
                    warnings.push(
                        "The custom command has no -jar, -cp or --module-path; check the entry point."
                            .to_string(),
                    );
                }
                if args.iter().any(|arg| {
                    matches!(
                        arg.as_str(),
                        "|" | "||" | "&&" | ";" | ">" | ">>" | "<" | "&"
                    )
                }) {
                    warnings.push(
                        "Shell operators are passed as literal arguments; no shell runs them."
                            .to_string(),
                    );
                }
                if args.iter().enumerate().any(|(index, arg)| {
                    arg == "-jar"
                        && !args
                            .get(index + 1)
                            .is_some_and(|next| !next.starts_with('-'))
                }) {
                    warnings.push("-jar names no file.".to_string());
                }
                for arg in &args {
                    for flag in ["-Xmx", "-Xms"] {
                        if let Some(value) = arg.strip_prefix(flag) {
                            if value.is_empty()
                                || !value.chars().next().is_some_and(|ch| ch.is_ascii_digit())
                            {
                                warnings.push(format!("{flag} has no memory value."));
                            }
                        }
                    }
                }
            }
            Err(error) => warnings.push(error),
        }
    } else if !cfg.has_launch_target() {
        warnings.push(format!("{} does not exist yet.", cfg.launch_description()));
    }
    warnings
}

/// Restores Crafthost's fixed launch defaults without touching the chosen jar,
/// folder or detected loader args file. This is not a per-server recommendation.
pub fn reset_to_defaults(cfg: &mut ServerConfig) {
    cfg.pro_launch_override.clear();
    cfg.jvm_args = DEFAULT_JVM_ARGS.to_string();
    cfg.server_args = "--nogui".to_string();
    cfg.memory_min_mb = 1024;
    cfg.memory_max_mb = 4096;
}

/// Config files Pro offers in the raw editor. Missing files are listed only
/// when they exist on disk; `server.properties` and `eula.txt` are always
/// offered because the server itself creates them.
pub fn config_files(dir: &Path) -> Vec<(String, String)> {
    let mut files = vec![
        (
            "server.properties".to_string(),
            "server.properties".to_string(),
        ),
        ("eula.txt".to_string(), "eula.txt".to_string()),
    ];
    // Common loader/proxy root configs. These are added only when present so
    // the editor does not advertise files that do not exist yet.
    for name in [
        "spigot.yml",
        "bukkit.yml",
        "paper-global.yml",
        "paper-world-defaults.yml",
    ] {
        if dir.join(name).is_file() {
            files.push((name.to_string(), name.to_string()));
        }
    }
    for (root, label) in [("config", "loader config"), ("plugins", "plugin config")] {
        let base = dir.join(root);
        let mut found = Vec::new();
        collect_configs(&base, dir, 2, &mut found);
        for path in found {
            files.push((path.clone(), format!("{label}: {path}")));
        }
    }
    files.truncate(40);
    files
}

/// Collects editable config files below `base`, bounded by `depth` folder
/// levels so a huge plugin data tree cannot stall Settings. Symlinked folders
/// are not followed.
fn collect_configs(base: &Path, server_dir: &Path, depth: u8, out: &mut Vec<String>) {
    if out.len() >= 40 {
        return;
    }
    let Ok(entries) = fs::read_dir(base) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() {
            if config_extension(&path).is_some() {
                if let Ok(relative) = path.strip_prefix(server_dir) {
                    out.push(relative.to_string_lossy().into_owned());
                }
            }
        } else if depth > 0
            && entry
                .file_type()
                .map(|kind| kind.is_dir() && !kind.is_symlink())
                .unwrap_or(false)
        {
            collect_configs(&path, server_dir, depth - 1, out);
        }
    }
}

fn config_extension(path: &Path) -> Option<String> {
    let ext = path.extension()?.to_string_lossy().to_ascii_lowercase();
    if matches!(
        ext.as_str(),
        "yml" | "yaml" | "toml" | "json" | "properties" | "conf" | "cfg" | "txt"
    ) {
        Some(path.file_name()?.to_string_lossy().into_owned())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    struct Scratch(PathBuf);

    impl std::ops::Deref for Scratch {
        type Target = Path;
        fn deref(&self) -> &Self::Target {
            &self.0
        }
    }

    impl AsRef<Path> for Scratch {
        fn as_ref(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn scratch(name: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("crafthost-pro-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    fn write_jar(path: &Path, main: bool) {
        let file = fs::File::create(path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        if main {
            zip.start_file("META-INF/MANIFEST.MF", options).unwrap();
            zip.write_all(b"Manifest-Version: 1.0\r\nMain-Class: net.minecraft.server.Main\r\n")
                .unwrap();
            zip.start_file("net/minecraft/server/Main.class", options)
                .unwrap();
            zip.write_all(b"\xca\xfe\xba\xbe").unwrap();
        } else {
            zip.start_file("notes.txt", options).unwrap();
            zip.write_all(b"not a server").unwrap();
        }
        zip.finish().unwrap();
    }

    #[test]
    fn accepts_launchable_jar_and_records_software() {
        let dir = scratch("accept");
        let jar = dir.join("custom.jar");
        write_jar(&jar, true);
        let detected = validate_jar(&jar).unwrap();
        assert_eq!(detected.software, minecraft::SOFTWARE_VANILLA);
        let mut cfg = ServerConfig::new("Pro", dir.to_path_buf());
        apply_custom_jar(&mut cfg, &jar).unwrap();
        assert_eq!(cfg.jar, "custom.jar");
        assert_eq!(cfg.software, minecraft::SOFTWARE_VANILLA);
    }

    #[test]
    fn rejects_a_manifest_main_class_that_is_not_in_the_jar() {
        let dir = scratch("bogus-main");
        let jar = dir.join("bogus.jar");
        let file = fs::File::create(&jar).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("META-INF/MANIFEST.MF", options).unwrap();
        zip.write_all(b"Manifest-Version: 1.0\r\nMain-Class: no.such.Class\r\n")
            .unwrap();
        zip.start_file("notes.txt", options).unwrap();
        zip.write_all(b"not the named main class").unwrap();
        zip.finish().unwrap();
        assert!(validate_jar(&jar).is_err());
    }

    #[test]
    fn rejects_plain_file_and_keeps_config_unchanged() {
        let dir = scratch("reject");
        let bad = dir.join("server.jar");
        fs::write(&bad, b"an error page, not a jar").unwrap();
        let mut cfg = ServerConfig::new("Pro", dir.to_path_buf());
        let before = cfg.clone();
        assert!(apply_custom_jar(&mut cfg, &bad).is_err());
        assert_eq!(cfg, before);
    }

    #[test]
    fn applies_a_folder_by_skipping_an_unlaunchable_jar_before_the_server_jar() {
        let dir = scratch("folder-many-jars");
        write_jar(&dir.join("a-helper.jar"), false);
        write_jar(&dir.join("z-server.jar"), true);
        let mut cfg = ServerConfig::new("Pro", dir.join("old"));
        apply_custom_folder(&mut cfg, &dir).unwrap();
        assert_eq!(cfg.dir, dir.to_path_buf());
        assert_eq!(cfg.jar, "z-server.jar");
        assert!(cfg.launch_args.is_empty());
        assert_eq!(cfg.software, minecraft::SOFTWARE_VANILLA);
    }

    #[test]
    fn applies_an_existing_folder_without_writing_to_it() {
        let dir = scratch("folder");
        write_jar(&dir.join("paper.jar"), true);
        let before: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        let mut cfg = ServerConfig::new("Pro", dir.join("old"));
        apply_custom_folder(&mut cfg, &dir).unwrap();
        assert_eq!(cfg.dir, dir.to_path_buf());
        assert_eq!(cfg.jar, "paper.jar");
        let after: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(before, after);
    }

    #[test]
    fn applies_a_loader_folder_by_its_generated_launch_args() {
        let dir = scratch("loader-folder");
        let args_dir = dir.join("libraries/net/minecraftforge/forge/1.21.4-54.0.0");
        fs::create_dir_all(&args_dir).unwrap();
        let platform = if cfg!(windows) {
            "win_args.txt"
        } else {
            "unix_args.txt"
        };
        fs::write(args_dir.join(platform), "-cp libraries/forge.jar\n").unwrap();
        let mut cfg = ServerConfig::new("Pro", dir.join("old"));
        let detected = apply_custom_folder(&mut cfg, &dir).unwrap();
        assert_eq!(cfg.dir, dir.to_path_buf());
        assert!(cfg.jar.is_empty());
        assert_eq!(detected.software, minecraft::SOFTWARE_FORGE);
        assert!(cfg.launch_args.ends_with(platform));
        assert!(cfg.has_launch_target());
    }

    #[test]
    fn split_arguments_handles_quotes_and_windows_paths() {
        let args = split_arguments(
            "-Xmx2G \"-Dname=My Server\" '-Dpath=C:\\Users\\me\\srv' -jar \"my server.jar\"",
        )
        .unwrap();
        assert_eq!(
            args,
            vec![
                "-Xmx2G",
                "-Dname=My Server",
                "-Dpath=C:\\Users\\me\\srv",
                "-jar",
                "my server.jar"
            ]
        );
        assert!(split_arguments("-jar \"unterminated").is_err());
    }

    #[test]
    fn preflight_reports_missing_custom_targets() {
        let dir = scratch("preflight");
        let mut cfg = ServerConfig::new("Pro", dir.to_path_buf());
        cfg.pro_mode = true;
        cfg.jar = "missing.jar".to_string();
        assert!(preflight(&cfg).is_err());
        cfg.pro_launch_override = "-jar missing.jar".to_string();
        assert!(preflight(&cfg).is_err());
        write_jar(&dir.join("custom.jar"), true);
        cfg.pro_launch_override = "-Xmx1G -jar custom.jar nogui".to_string();
        assert!(preflight(&cfg).is_ok());
        assert!(warnings(&cfg).is_empty());
    }

    #[test]
    fn reset_restores_fixed_defaults_but_keeps_chosen_jar_and_loader_args() {
        let dir = scratch("reset");
        let mut cfg = ServerConfig::new("Pro", dir.to_path_buf());
        cfg.jar = "my.jar".to_string();
        cfg.launch_args = "libraries/net/minecraftforge/forge/1/win_args.txt".to_string();
        cfg.pro_launch_override = "-Xmx8G -jar my.jar".to_string();
        cfg.jvm_args = "-Xmx8G".to_string();
        reset_to_defaults(&mut cfg);
        assert_eq!(cfg.jar, "my.jar");
        assert_eq!(
            cfg.launch_args, "libraries/net/minecraftforge/forge/1/win_args.txt",
            "reset must keep a detected loader launch"
        );
        assert!(cfg.pro_launch_override.is_empty());
        assert_eq!(cfg.jvm_args, DEFAULT_JVM_ARGS);
        assert_eq!(cfg.memory_min_mb, 1024);
        assert_eq!(cfg.memory_max_mb, 4096);
    }
}
