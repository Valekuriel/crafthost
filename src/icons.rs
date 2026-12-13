//! Small remote icons for the Mods & Plugins tab.
//!
//! Downloads run on their own thread, have a size and time limit, and are
//! decoded once into an egui texture. The UI thread only polls a slot, so a slow
//! CDN can never freeze a frame.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::version::MODRINTH_USER_AGENT as USER_AGENT;

const MAX_ICON_BYTES: u64 = 2 * 1024 * 1024;
const ICON_TIMEOUT: Duration = Duration::from_secs(6);
const MAX_CACHED_ICONS: usize = 96;
static NEXT_ICON: AtomicU64 = AtomicU64::new(1);

type IconBytes = Arc<Mutex<Option<Result<Vec<u8>, String>>>>;

enum Entry {
    Loading(IconBytes),
    Ready(egui::TextureHandle),
    Failed,
}

#[derive(Default)]
pub struct IconCache {
    entries: HashMap<String, Entry>,
}

impl IconCache {
    /// Returns the decoded texture, or starts/finishes a background load.
    /// `None` means there is no icon to show (empty URL, an error, or a format
    /// the small decoder does not handle).
    pub fn texture(&mut self, ctx: &egui::Context, url: &str) -> Option<egui::TextureHandle> {
        let url = url.trim();
        if url.is_empty() {
            return None;
        }
        if !self.entries.contains_key(url) {
            if self.entries.len() >= MAX_CACHED_ICONS {
                self.entries.clear();
            }
            self.entries
                .insert(url.to_string(), Entry::Loading(spawn_download(url)));
        }

        let pending = match self.entries.get(url) {
            Some(Entry::Ready(texture)) => return Some(texture.clone()),
            Some(Entry::Failed) => return None,
            Some(Entry::Loading(slot)) => slot.clone(),
            None => return None,
        };
        let bytes = pending.lock().ok().and_then(|mut guard| guard.take());
        match bytes {
            Some(Ok(bytes)) => match decode(ctx, &bytes) {
                Some(texture) => {
                    self.entries
                        .insert(url.to_string(), Entry::Ready(texture.clone()));
                    Some(texture)
                }
                None => {
                    self.entries.insert(url.to_string(), Entry::Failed);
                    None
                }
            },
            Some(Err(_)) => {
                self.entries.insert(url.to_string(), Entry::Failed);
                None
            }
            None => {
                // Poll again soon. This is one request per icon, not a loop.
                ctx.request_repaint_after(Duration::from_millis(150));
                None
            }
        }
    }
}

impl IconCache {
    /// Drop a cached local file after it changed or was removed. The next
    /// `local_texture` reads the new bytes instead of showing the old icon.
    pub fn forget_local(&mut self, path: &std::path::Path) {
        self.entries.remove(&format!("file:{}", path.display()));
    }

    /// Loads an icon that ships with an installed client. The file is local
    /// and small, so it is decoded once on the UI thread and cached like a
    /// remote icon. Unsupported formats show no icon rather than a guess.
    pub fn local_texture(
        &mut self,
        ctx: &egui::Context,
        path: &std::path::Path,
    ) -> Option<egui::TextureHandle> {
        let key = format!("file:{}", path.display());
        if let Some(entry) = self.entries.get(&key) {
            return match entry {
                Entry::Ready(texture) => Some(texture.clone()),
                Entry::Failed | Entry::Loading(_) => None,
            };
        }
        let texture = std::fs::read(path)
            .ok()
            .and_then(|bytes| decode(ctx, &bytes));
        match texture {
            Some(texture) => {
                self.entries.insert(key, Entry::Ready(texture.clone()));
                Some(texture)
            }
            None => {
                self.entries.insert(key, Entry::Failed);
                None
            }
        }
    }
}

fn spawn_download(url: &str) -> IconBytes {
    let slot: IconBytes = Arc::new(Mutex::new(None));
    let worker = slot.clone();
    let url = url.to_string();
    std::thread::spawn(move || {
        let result = (|| -> Result<Vec<u8>, String> {
            let mut response = ureq::get(&url)
                .config()
                .timeout_connect(Some(Duration::from_secs(4)))
                .timeout_global(Some(ICON_TIMEOUT))
                .build()
                .header("User-Agent", USER_AGENT)
                .call()
                .map_err(|error| format!("icon request failed: {error}"))?;
            response
                .body_mut()
                .with_config()
                .limit(MAX_ICON_BYTES)
                .read_to_vec()
                .map_err(|error| format!("icon body failed: {error}"))
        })();
        if let Ok(mut guard) = worker.lock() {
            *guard = Some(result);
        }
    });
    slot
}

fn decode(ctx: &egui::Context, bytes: &[u8]) -> Option<egui::TextureHandle> {
    let image = image::load_from_memory(bytes).ok()?.to_rgba8();
    let size = [image.width() as usize, image.height() as usize];
    if size[0] == 0 || size[1] == 0 {
        return None;
    }
    let pixels = egui::ColorImage::from_rgba_unmultiplied(size, image.as_raw());
    let id = NEXT_ICON.fetch_add(1, Ordering::Relaxed);
    Some(ctx.load_texture(
        format!("crafthost-project-icon-{id}"),
        pixels,
        egui::TextureOptions::LINEAR,
    ))
}
