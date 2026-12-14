//! A small append-only log for decisions the desktop app makes on its own.
//!
//! A window started from the dock has no console, so an update that is not
//! offered, or a package that cannot be installed, would leave no trace. Those
//! reasons go to `crafthost.log` in the app data folder with an `INFO` level.
//!
//! A missing or read-only folder loses the line, never the app: every write is
//! best effort and no caller gets a result.

use std::fs;
use std::io::Write;
use std::path::Path;

pub const FILE_NAME: &str = "crafthost.log";
/// One old log is kept beside the current one, so the folder cannot grow
/// without a bound on a machine that runs the app for months.
const MAX_BYTES: u64 = 512 * 1024;

/// Append one `INFO` line. No file or network error reaches the caller.
pub fn info(message: &str) {
    info_in(&crate::model::data_dir(), message);
}

fn info_in(dir: &Path, message: &str) {
    let path = dir.join(FILE_NAME);
    let too_big = fs::metadata(&path)
        .map(|metadata| metadata.len() > MAX_BYTES)
        .unwrap_or(false);
    if too_big {
        let old = dir.join(format!("{FILE_NAME}.1"));
        let _ = fs::remove_file(&old);
        let _ = fs::rename(&path, old);
    }
    if fs::create_dir_all(dir).is_err() {
        return;
    }
    let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(&path) else {
        return;
    };
    let stamp = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ");
    let _ = writeln!(file, "{stamp} INFO {}", message.trim());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("crafthost-applog-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn info_lines_are_appended_with_their_level() {
        let dir = scratch("append");
        info_in(&dir, "update check: feed 0.3.6, newer=true");
        info_in(&dir, "update download: deb package");
        let text = fs::read_to_string(dir.join(FILE_NAME)).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains(" INFO update check: feed 0.3.6, newer=true"));
        assert!(lines[1].contains(" INFO update download: deb package"));
        let stamp = lines[0].split(' ').next().unwrap_or_default();
        assert!(stamp.starts_with("20") && stamp.ends_with('Z'), "{stamp:?}");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_full_log_keeps_one_previous_file() {
        let dir = scratch("rotate");
        let path = dir.join(FILE_NAME);
        fs::write(&path, "x".repeat(MAX_BYTES as usize + 1)).unwrap();
        info_in(&dir, "first line after rotation");
        assert!(dir.join(format!("{FILE_NAME}.1")).is_file());
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().count(), 1);
        assert!(text.contains("first line after rotation"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn an_unwritable_folder_is_ignored() {
        // A file where the folder should be cannot be created as a folder.
        let file =
            std::env::temp_dir().join(format!("crafthost-applog-file-{}", std::process::id()));
        fs::write(&file, "not a folder").unwrap();
        info_in(&file, "this line is lost");
        assert_eq!(fs::read_to_string(&file).unwrap(), "not a folder");
        let _ = fs::remove_file(file);
    }
}
