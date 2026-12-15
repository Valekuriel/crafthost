//! Watches `config.json` for changes made outside this process.
//!
//! The desktop app and the CLI share one config file. The CLI writes the whole
//! file atomically, so a background thread can compare cheap metadata and wake
//! the window when a server was created or removed in another terminal. The
//! window itself stays idle: there is no per-frame polling or repaint timer.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, SystemTime};

use crate::model::AppConfig;

const POLL_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    modified: Option<SystemTime>,
    len: u64,
}

/// Owns the watcher thread. The thread ends when the app (and this value)
/// drops, because its stop channel disconnects.
pub struct ConfigWatch {
    path: PathBuf,
    updates: Receiver<AppConfig>,
    _stop: Sender<()>,
}

impl ConfigWatch {
    pub fn new(path: PathBuf, ctx: egui::Context) -> Self {
        let (updates, received) = mpsc::channel();
        let watch_path = path.clone();
        let (stop, stopped) = mpsc::channel();
        // Take the baseline before the thread starts. Otherwise a write that
        // lands between spawn and the first loop could become the baseline and
        // the change would be missed.
        let mut seen = stamp(&path);
        std::thread::Builder::new()
            .name("crafthost-config-watch".to_string())
            .spawn(move || {
                loop {
                    match stopped.recv_timeout(POLL_INTERVAL) {
                        Ok(()) | Err(RecvTimeoutError::Disconnected) => return,
                        Err(RecvTimeoutError::Timeout) => {}
                    }
                    let Some(current) = stamp(&path) else {
                        continue;
                    };
                    if Some(current) == seen {
                        continue;
                    }
                    // A successful parse is the commit point: a half-written
                    // or broken file is retried instead of clearing the list.
                    let Some(config) = read(&path) else {
                        continue;
                    };
                    seen = Some(current);
                    if updates.send(config).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                }
            })
            .ok();
        Self {
            path: watch_path,
            updates: received,
            _stop: stop,
        }
    }

    /// Takes the newest config the watcher saw, if any. Queued notifications
    /// are drained and the file is read again so several rapid writes (for
    /// example schedule changes followed by a persisted restart outcome) can
    /// never roll the in-memory state back to an older queued copy.
    pub fn poll(&mut self) -> Option<AppConfig> {
        let mut latest = self.updates.try_recv().ok()?;
        while let Ok(config) = self.updates.try_recv() {
            latest = config;
        }
        Some(read(&self.path).unwrap_or(latest))
    }
}

fn read(path: &Path) -> Option<AppConfig> {
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

fn stamp(path: &Path) -> Option<Stamp> {
    let metadata = fs::metadata(path).ok()?;
    Some(Stamp {
        modified: metadata.modified().ok(),
        len: metadata.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "crafthost-config-watch-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn wait(watch: &mut ConfigWatch) -> AppConfig {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(config) = watch.poll() {
                return config;
            }
            assert!(
                Instant::now() < deadline,
                "the watcher did not notice the file"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn a_rewritten_config_is_returned_once() {
        let dir = scratch("rewrite");
        let path = dir.join("config.json");
        let ctx = egui::Context::default();
        let mut watch = ConfigWatch::new(path.clone(), ctx);
        assert!(watch.poll().is_none());

        let mut config = AppConfig::default();
        config.servers.push(crate::model::ServerConfig::new(
            "CLI server",
            dir.join("server"),
        ));
        fs::write(&path, serde_json::to_string(&config).unwrap()).unwrap();
        assert_eq!(wait(&mut watch).servers.len(), 1);

        // No second copy without another write.
        std::thread::sleep(POLL_INTERVAL + Duration::from_millis(100));
        assert!(watch.poll().is_none());

        fs::write(&path, serde_json::to_string(&AppConfig::default()).unwrap()).unwrap();
        assert!(wait(&mut watch).servers.is_empty());
        let _ = fs::remove_dir_all(dir);
    }
}
