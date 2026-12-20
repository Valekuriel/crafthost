//! A small append-only log for decisions the desktop app makes on its own.
//!
//! A window started from the dock has no console, so an update that is not
//! offered, or a package that cannot be installed, would leave no trace. Those
//! reasons go to `crafthost.log` in the app data folder with an `INFO` level.
//!
//! A missing or read-only folder loses the line, never the app: every write is
//! best effort and no caller gets a result. Every line is redacted before it is
//! written, and the file rotates at a fixed size so it cannot grow forever.

use std::fs;
use std::io::Write;
use std::path::Path;

pub const FILE_NAME: &str = "crafthost.log";
/// The current log never grows past this size. One old file is kept beside it,
/// so the folder stays bounded on a machine that runs the app for months.
const MAX_BYTES: u64 = 512 * 1024;

/// Append one `INFO` line. No file or network error reaches the caller.
pub fn info(message: &str) {
    info_in(&crate::model::data_dir(), message);
}

fn fit_line(mut line: String) -> String {
    let max = MAX_BYTES.saturating_sub(1) as usize;
    if line.len() <= max {
        return line;
    }
    let mut end = max;
    while end > 0 && !line.is_char_boundary(end) {
        end -= 1;
    }
    line.truncate(end);
    line
}

fn info_in(dir: &Path, message: &str) {
    let path = dir.join(FILE_NAME);
    let stamp = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ");
    let line = fit_line(format!(
        "{stamp} INFO {}",
        crate::redact::text(message.trim())
    ));
    let line_bytes = line.len() as u64 + 1;
    let too_big = fs::metadata(&path)
        .map(|metadata| metadata.len() > 0 && metadata.len().saturating_add(line_bytes) > MAX_BYTES)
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
    let _ = writeln!(file, "{line}");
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
    fn rotation_creates_a_new_file_and_the_old_file_stops_growing() {
        let dir = scratch("rotation-freeze");
        let path = dir.join(FILE_NAME);
        let old = dir.join(format!("{FILE_NAME}.1"));

        info_in(&dir, &"x".repeat(MAX_BYTES as usize));
        assert_eq!(fs::metadata(&path).unwrap().len(), MAX_BYTES);
        assert!(!old.exists());

        info_in(&dir, "after rotation");
        assert!(old.is_file(), "the old log is kept");
        assert!(path.is_file(), "the new log is created");
        let old_before = fs::read(&old).unwrap();
        let new_before = fs::read_to_string(&path).unwrap();
        assert!(new_before.contains("after rotation"));
        assert!(new_before.lines().count() == 1);

        info_in(&dir, "second line in the new file");
        assert_eq!(fs::read(&old).unwrap(), old_before, "old log must not grow");
        let new_after = fs::read_to_string(&path).unwrap();
        assert!(new_after.contains("second line in the new file"));
        assert!(new_after.len() > new_before.len());

        info_in(&dir, &"y".repeat(MAX_BYTES as usize));
        assert!(old.is_file());
        assert!(!dir.join(format!("{FILE_NAME}.2")).exists());
        assert!(fs::read_to_string(&path).unwrap().contains("yyyy"));
        assert!(fs::metadata(&path).unwrap().len() <= MAX_BYTES);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn log_lines_never_store_raw_tokens_or_passwords() {
        let dir = scratch("secrets");
        let token = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        info_in(
            &dir,
            &format!(
                "login failed path C:\\Users\\Joris\\AppData\\Crafthost\\config.json password=hunter2 node_token={token} token=abc123 Cookie: crafthost_panel_session=rawcookie Authorization: Bearer bearer-secret"
            ),
        );
        let text = fs::read_to_string(dir.join(FILE_NAME)).unwrap();
        for raw in [
            "hunter2",
            token,
            "abc123",
            "rawcookie",
            "bearer-secret",
            "Joris",
        ] {
            assert!(!text.contains(raw), "{raw:?} leaked in {text:?}");
        }
        assert!(text.contains("[redacted]"), "{text:?}");
        assert!(text.contains("[home]"), "{text:?}");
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
