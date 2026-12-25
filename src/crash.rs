//! Turns a crash log into a short, plain-language explanation.
//!
//! The desktop console and `crafthost logs` both use this module. It reads the
//! newest file in `crash-reports/` and the end of `logs/latest.log`, looks for
//! well-known failure messages and returns a title, what happened and what to
//! do next. It never changes a file.

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CrashExplanation {
    pub title: String,
    pub what_happened: String,
    pub what_to_do: String,
}

impl CrashExplanation {
    fn new(title: &str, what_happened: &str, what_to_do: &str) -> Self {
        Self {
            title: title.to_string(),
            what_happened: what_happened.to_string(),
            what_to_do: what_to_do.to_string(),
        }
    }
}

const LOG_TAIL_BYTES: u64 = 256 * 1024;
const CRASH_REPORT_BYTES: u64 = 256 * 1024;

/// Explain the newest crash for a server folder, or return None when the files
/// show no crash or error.
pub fn explain(server_dir: &Path) -> Option<CrashExplanation> {
    let crash_report =
        newest_crash_report(server_dir).and_then(|path| read_head(&path, CRASH_REPORT_BYTES));
    let log_tail = read_tail(&server_dir.join("logs").join("latest.log"), LOG_TAIL_BYTES);
    if crash_report.is_none() && log_tail.is_none() {
        return None;
    }
    let mut combined = String::new();
    if let Some(report) = &crash_report {
        combined.push_str(report);
        combined.push('\n');
    }
    if let Some(log) = &log_tail {
        combined.push_str(log);
    }
    let lower = combined.to_lowercase();
    if let Some(explanation) = classify(&lower, crash_report.as_deref()) {
        return Some(explanation);
    }
    if let Some(report) = crash_report.as_deref() {
        let description = crash_description(report);
        let what_happened = match description {
            Some(description) => format!("Minecraft reported: {description}"),
            None => "Minecraft wrote a crash report and stopped.".to_string(),
        };
        return Some(CrashExplanation::new(
            "The server crashed.",
            &what_happened,
            "Open the crash report in Server files > crash-reports, or read the last red lines in Live console. Update or remove the newest mod or plugin, then start the server again.",
        ));
    }
    if let Some(log) = log_tail.as_deref() {
        if log_ends_with_error(log) {
            return Some(CrashExplanation::new(
                "The server stopped with an error.",
                "The end of the log shows an error that stopped the server.",
                "Read the last red lines in Live console. If you added a mod or plugin, remove it and start the server again.",
            ));
        }
    }
    None
}

fn classify(lower: &str, crash_report: Option<&str>) -> Option<CrashExplanation> {
    // 1. Memory
    if contains_any(
        lower,
        &[
            "java.lang.outofmemoryerror",
            "outofmemoryerror",
            "java heap space",
            "gc overhead limit exceeded",
            "insufficient memory",
            "native memory allocation",
        ],
    ) {
        return Some(CrashExplanation::new(
            "The server ran out of memory.",
            "Minecraft did not have enough memory to keep running and stopped.",
            "Open Settings and raise Memory, close other apps, or remove some mods or plugins, then start the server again.",
        ));
    }

    // 2. Java too old for the server file
    if contains_any(
        lower,
        &[
            "unsupportedclassversionerror",
            "compiled by a more recent version",
            "unsupported class file version",
            "class file version",
        ],
    ) && !lower.contains("unrecognized vm option")
    {
        let needed = class_file_java_version(lower);
        let (what, action) = match needed {
            Some(java) => (
                format!("This server needs Java {java}, but the Java that started it is older."),
                format!(
                    "Open Settings and use the Java button to install or choose Java {java}, then start the server again."
                ),
            ),
            None => (
                "This server needs a newer Java than the one that started it.".to_string(),
                "Open Settings and use the Java button to install the newest Java for this Minecraft version, then start the server again.".to_string(),
            ),
        };
        return Some(CrashExplanation::new(
            "The Java version is too old.",
            &what,
            &action,
        ));
    }

    // 3. Port in use
    if contains_any(
        lower,
        &[
            "address already in use",
            "failed to bind to port",
            "failed to bind",
            "maybe a server is already running",
            "is another instance of the server already running",
        ],
    ) && lower.contains("port")
        || lower.contains("bind exception")
        || lower.contains("address already in use")
    {
        return Some(CrashExplanation::new(
            "The server port is already in use.",
            "Another program is using the port that Minecraft wants for this server.",
            "Open the server Settings and set a free port, or stop the other program, then start the server again.",
        ));
    }

    // 4. EULA not accepted
    if contains_any(
        lower,
        &[
            "you need to agree to the eula",
            "you have not agreed to the eula",
            "agree to the eula",
            "eula=false",
            "eula.txt",
        ],
    ) && (lower.contains("agree") || lower.contains("eula=false"))
    {
        return Some(CrashExplanation::new(
            "The Minecraft EULA is not accepted.",
            "Minecraft needs you to accept its rules before the server can start.",
            "Open Settings and press Accept EULA, or tick the EULA box in Server Assistant, then start the server again.",
        ));
    }

    // 5. Mods or plugins do not fit
    if contains_any(
        lower,
        &[
            "modresolutionexception",
            "mod resolution",
            "incompatible mod",
            "missing or unsupported mandatory dependencies",
            "could not find required mod",
            "requires mod",
            "requires any version of",
            "duplicate mods",
            "mod file",
            "unknown dependency",
            "incompatible plugin",
        ],
    ) && !lower.contains("unable to access jarfile")
    {
        return Some(CrashExplanation::new(
            "A mod is missing or does not fit.",
            "The mods or plugins do not match this Minecraft version, or one of them needs another mod that is not installed.",
            "Open Mods & Plugins and update or remove the mod named in the log, then start the server again.",
        ));
    }

    // 6. Damaged world
    if contains_any(
        lower,
        &[
            "world may be corrupted",
            "corrupt region",
            "corrupted world",
            "chunk file at",
            "region file",
            "invalid chunk",
            "level.dat",
        ],
    ) && (lower.contains("corrupt")
        || lower.contains("chunk")
        || lower.contains("region")
        || lower.contains("level.dat"))
    {
        return Some(CrashExplanation::new(
            "The world file may be damaged.",
            "Minecraft could not read part of the world and stopped.",
            "Open Backups and restore the newest backup for this server, then start it again.",
        ));
    }

    // 7. Missing or broken server file
    if contains_any(
        lower,
        &[
            "unable to access jarfile",
            "could not find or load main class",
            "no main manifest attribute",
            "invalid or corrupt jarfile",
        ],
    ) {
        return Some(CrashExplanation::new(
            "The server file is missing or broken.",
            "Crafthost could not start the server program because its file is missing or damaged.",
            "Open Settings and press the software button to download the server again, then start the server.",
        ));
    }

    // 8. Java itself crashed
    if contains_any(
        lower,
        &[
            "a fatal error has been detected by the java runtime environment",
            "exception_access_violation",
            "sigsegv",
            "hs_err_pid",
        ],
    ) {
        return Some(CrashExplanation::new(
            "Java crashed while the server was running.",
            "The Java program that runs Minecraft stopped with a system fault.",
            "Update or reinstall Java in Settings, close other heavy programs, then start the server again.",
        ));
    }

    // 9. Bad extra Java options
    if contains_any(
        lower,
        &[
            "unrecognized vm option",
            "could not create the java virtual machine",
            "unrecognized option:",
        ],
    ) {
        return Some(CrashExplanation::new(
            "The Java start options are not valid.",
            "Java did not accept one of the extra start options for this server.",
            "Open Settings and clear the extra Java options, or choose another Java version, then start the server again.",
        ));
    }

    let _ = crash_report;
    None
}

fn contains_any(text: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| text.contains(needle))
}

/// Read the Java version from a message such as "class file version 65.0".
/// Java class file major 65 is Java 21 (major minus 44).
fn class_file_java_version(lower: &str) -> Option<u32> {
    let marker = "class file version";
    let start = lower.find(marker)? + marker.len();
    let rest = lower[start..].trim_start();
    let digits: String = rest
        .chars()
        .take_while(|character| character.is_ascii_digit())
        .collect();
    let major: u32 = digits.parse().ok()?;
    (major >= 45).then_some(major - 44)
}

fn crash_description(report: &str) -> Option<String> {
    for line in report.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("Description:") {
            let rest = rest.trim();
            if !rest.is_empty() {
                let mut description: String = rest.chars().take(200).collect();
                if rest.chars().count() > 200 {
                    description.push_str("...");
                }
                return Some(description);
            }
        }
    }
    None
}

fn log_ends_with_error(log: &str) -> bool {
    let tail: Vec<&str> = log.lines().rev().take(25).collect();
    tail.iter().any(|line| {
        let line = line.to_lowercase();
        line.contains("fatal")
            || line.contains("uncaught exception")
            || line.contains("exception in thread")
            || line.contains("caused by:")
            || line.contains("crash")
            || line.contains("error]")
            || line.contains("error:")
    })
}

fn newest_crash_report(server_dir: &Path) -> Option<PathBuf> {
    let dir = server_dir.join("crash-reports");
    let entries = fs::read_dir(&dir).ok()?;
    let mut reports: Vec<(std::time::SystemTime, PathBuf)> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("txt"))
        })
        .map(|path| {
            let modified = fs::metadata(&path)
                .and_then(|meta| meta.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            (modified, path)
        })
        .collect();
    // File timestamps can tie on fast writes, so fall back to the crash name:
    // Minecraft names reports by date and time, and the later name is newer.
    reports.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| right.1.cmp(&left.1)));
    reports.into_iter().next().map(|(_, path)| path)
}

fn read_tail(path: &Path, max_bytes: u64) -> Option<String> {
    let length = fs::metadata(path).ok()?.len();
    let mut file = File::open(path).ok()?;
    if length > max_bytes {
        file.seek(SeekFrom::Start(length - max_bytes)).ok()?;
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn read_head(path: &Path, max_bytes: u64) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.by_ref().take(max_bytes).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "crafthost-crash-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("logs")).unwrap();
        fs::create_dir_all(dir.join("crash-reports")).unwrap();
        dir
    }

    fn write_log(dir: &Path, text: &str) {
        fs::write(dir.join("logs/latest.log"), text).unwrap();
    }

    #[test]
    fn out_of_memory_points_to_the_memory_setting() {
        let dir = server("oom");
        write_log(
            &dir,
            "[12:00:00] [Server thread/ERROR]: java.lang.OutOfMemoryError: Java heap space\n",
        );
        let crash = explain(&dir).expect("crash explanation");
        assert!(crash.title.contains("memory"));
        assert!(crash.what_to_do.contains("Memory"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn an_old_java_version_names_the_java_version_to_install() {
        let dir = server("java");
        write_log(
            &dir,
            "java.lang.UnsupportedClassVersionError: net/minecraft/server/Main has been compiled by a more recent version of the Java Runtime (class file version 65.0)\n",
        );
        let crash = explain(&dir).expect("crash explanation");
        assert!(crash.title.contains("Java"));
        assert!(crash.what_happened.contains("Java 21"));
        assert!(crash.what_to_do.contains("Java 21"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_busy_port_and_missing_eula_are_recognized() {
        let port = server("port");
        write_log(
            &port,
            "[12:00:00] [Server thread/WARN]: **** FAILED TO BIND TO PORT!\n[12:00:00] [Server thread/WARN]: The exception was: java.net.BindException: Address already in use\n",
        );
        let crash = explain(&port).expect("port crash");
        assert!(crash.title.contains("port"));
        assert!(crash.what_to_do.contains("set a free port"));
        let _ = fs::remove_dir_all(port);

        let eula = server("eula");
        write_log(
            &eula,
            "[12:00:00] [main/ERROR]: You need to agree to the EULA in order to run the server. Go to eula.txt for more info.\n",
        );
        let crash = explain(&eula).expect("eula crash");
        assert!(crash.title.contains("EULA"));
        assert!(crash.what_to_do.contains("Accept EULA"));
        let _ = fs::remove_dir_all(eula);
    }

    #[test]
    fn mod_and_world_problems_get_their_own_advice() {
        let mods = server("mods");
        write_log(
            &mods,
            "net.fabricmc.loader.impl.FormattedException: Mod resolution failed\nMissing or unsupported mandatory dependencies:\n",
        );
        let crash = explain(&mods).expect("mod crash");
        assert!(crash.title.contains("mod"));
        assert!(crash.what_to_do.contains("Mods & Plugins"));
        let _ = fs::remove_dir_all(mods);

        let world = server("world");
        write_log(
            &world,
            "java.io.IOException: Region file chunk error: the world may be corrupted\n",
        );
        let crash = explain(&world).expect("world crash");
        assert!(crash.title.contains("world"));
        assert!(crash.what_to_do.contains("Backups"));
        let _ = fs::remove_dir_all(world);
    }

    #[test]
    fn the_newest_crash_report_is_used_and_its_description_is_shown() {
        let dir = server("report");
        let old = dir.join("crash-reports/crash-2026-01-01_10.00.00-server.txt");
        let new = dir.join("crash-reports/crash-2026-01-02_10.00.00-server.txt");
        fs::write(&old, "Description: Old unrelated problem\n").unwrap();
        fs::write(
            &new,
            "---- Minecraft Crash Report ----\n// Who set us up the TNT?\n\nDescription: Ticking entity\n\njava.lang.NullPointerException: Cannot invoke foo\n",
        )
        .unwrap();
        fs::write(
            dir.join("logs/latest.log"),
            "[12:00:00] [Server thread/INFO]: Starting\n",
        )
        .unwrap();
        let crash = explain(&dir).expect("report crash");
        assert_eq!(crash.title, "The server crashed.");
        assert!(crash.what_happened.contains("Ticking entity"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_clean_or_missing_log_has_no_crash_explanation() {
        let dir = server("clean");
        write_log(
            &dir,
            "[12:00:00] [Server thread/INFO]: Starting minecraft server version 1.21.4\n[12:00:01] [Server thread/INFO]: Done (1.2s)!\n",
        );
        assert!(explain(&dir).is_none());
        let _ = fs::remove_dir_all(dir);
        assert!(explain(Path::new("C:/definitely-missing-crafthost-folder")).is_none());
    }

    #[test]
    fn a_long_log_is_read_from_the_end() {
        let dir = server("tail");
        let mut text = String::new();
        for index in 0..20_000 {
            text.push_str(&format!(
                "[12:00:00] [Server thread/INFO]: earlier line {index} padding padding padding\n"
            ));
        }
        text.push_str("java.lang.OutOfMemoryError: Java heap space\n");
        write_log(&dir, &text);
        let crash = explain(&dir).expect("tail crash");
        assert!(crash.title.contains("memory"));
        let _ = fs::remove_dir_all(dir);
    }
}
