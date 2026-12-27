//! Minecraft player heads for the Players tab.
//!
//! A skin is fetched from Mojang by player name, cut down to the 8x8 front face
//! (base plus hat overlay), and stored as a tiny face PNG with the UUID in its
//! file. Network work always runs off the UI thread. The row shows initials
//! until a face arrives.

use std::collections::HashMap;
use std::fs;
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use image::RgbaImage;

use crate::version::USER_AGENT;

pub const FACE_SIZE: u32 = 8;
const FACE_PIXELS: usize = (FACE_SIZE * FACE_SIZE) as usize;
const FACE_BYTES: usize = FACE_PIXELS * 4;
/// A cropped face is tiny. This cap keeps a damaged cache file from being read
/// into memory in full.
const MAX_FACE_FILE: u64 = 16 * 1024;
/// Bounded on-disk cache. A busy server rarely has more players than this.
pub const MAX_CACHED_FACES: usize = 128;
const MAX_ACTIVE_FACES: usize = 128;
const CACHE_MAGIC: &[u8] = b"CRAFTHOST-PLAYER-FACE-1\n";
const PROFILE_API: &str = "https://api.mojang.com/users/profiles/minecraft/";
const SESSION_API: &str = "https://sessionserver.mojang.com/session/minecraft/profile/";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
const FETCH_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_PROFILE_BYTES: u64 = 64 * 1024;
const MAX_SKIN_BYTES: u64 = 2 * 1024 * 1024;

/// An 8x8 RGBA face. Each pixel is one texel of the Minecraft head front.
#[derive(Clone, PartialEq, Eq)]
pub struct Face {
    rgba: [u8; FACE_BYTES],
}

impl Face {
    pub fn from_pixels(pixels: [[u8; 4]; FACE_PIXELS]) -> Self {
        let mut rgba = [0u8; FACE_BYTES];
        for (index, pixel) in pixels.iter().enumerate() {
            rgba[index * 4..index * 4 + 4].copy_from_slice(pixel);
        }
        Self { rgba }
    }

    pub fn solid(color: [u8; 4]) -> Self {
        Self::from_pixels([color; FACE_PIXELS])
    }

    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let offset = ((y * FACE_SIZE + x) * 4) as usize;
        self.rgba
            .get(offset..offset + 4)
            .and_then(|pixel| pixel.try_into().ok())
            .unwrap_or([0, 0, 0, 0])
    }

    pub fn rgba(&self) -> &[u8; FACE_BYTES] {
        &self.rgba
    }

    pub fn is_visible(&self) -> bool {
        self.rgba
            .as_chunks::<4>()
            .0
            .iter()
            .any(|pixel| pixel[3] > 0)
    }

    fn texture(&self, ctx: &egui::Context, key: &str) -> egui::TextureHandle {
        let image = egui::ColorImage::from_rgba_unmultiplied(
            [FACE_SIZE as usize, FACE_SIZE as usize],
            &self.rgba,
        );
        ctx.load_texture(
            format!("crafthost-player-face-{key}"),
            image,
            egui::TextureOptions::NEAREST,
        )
    }
}

impl std::fmt::Debug for Face {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Face")
            .field("pixels", &FACE_PIXELS)
            .finish()
    }
}

/// One fetched skin face. The UUID is stored next to the face in the cache.
#[derive(Clone, Debug)]
pub struct FetchedFace {
    pub uuid: String,
    pub name: String,
    pub face: Face,
}

#[derive(Clone, Debug)]
pub struct CachedFace {
    pub uuid: String,
    pub name: String,
    pub face: Face,
}

/// Test seam: production uses [`fetch_face_by_name`]. The fetch runs on a
/// background thread, so this must be `Send + Sync`.
pub type SkinFetcher = Arc<dyn Fn(&str) -> Result<FetchedFace, String> + Send + Sync + 'static>;

fn normalize_uuid(raw: &str) -> Option<String> {
    let compact: String = raw.chars().filter(|c| *c != '-').collect();
    if compact.len() != 32 || !compact.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    Some(compact.to_ascii_lowercase())
}

/// The online UUID for a player name, used when a new server's whitelist
/// names its first player. The server resolves the same profile when online
/// mode is on. Callers fall back to the offline UUID when this fails.
pub fn fetch_uuid_by_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    if cache_key(name).is_none() {
        return Err("invalid player name".to_string());
    }
    let profile = get_json(
        &format!("{PROFILE_API}{}", encode_segment(name)),
        MAX_PROFILE_BYTES,
    )?;
    let compact = profile
        .get("id")
        .and_then(serde_json::Value::as_str)
        .and_then(normalize_uuid)
        .ok_or_else(|| "Mojang did not return a UUID".to_string())?;
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &compact[0..8],
        &compact[8..12],
        &compact[12..16],
        &compact[16..20],
        &compact[20..32]
    ))
}

/// A cache file name. Minecraft names are ASCII letters, digits and `_`; this
/// also accepts `-` so a fixture or an offline-mode name stays usable. Anything
/// else is not cached and cannot escape the cache folder.
pub fn cache_key(name: &str) -> Option<String> {
    let name = name.trim();
    if name.is_empty()
        || name.len() > 64
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
    {
        return None;
    }
    Some(name.to_ascii_lowercase())
}

pub(crate) fn encode_face_png(face: &Face) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, FACE_SIZE, FACE_SIZE);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().ok()?;
        writer.write_image_data(face.rgba()).ok()?;
        writer.finish().ok()?;
    }
    Some(bytes)
}

fn decode_face_png(bytes: &[u8]) -> Option<Face> {
    let decoder = png::Decoder::new(Cursor::new(bytes));
    let mut reader = decoder.read_info().ok()?;
    let mut buffer = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buffer).ok()?;
    if info.width != FACE_SIZE
        || info.height != FACE_SIZE
        || info.color_type != png::ColorType::Rgba
        || info.bit_depth != png::BitDepth::Eight
    {
        return None;
    }
    let rgba: [u8; FACE_BYTES] = buffer.get(..FACE_BYTES)?.try_into().ok()?;
    Some(Face { rgba })
}

fn encode_cache_entry(uuid: &str, name: &str, face: &Face) -> Option<Vec<u8>> {
    let png = encode_face_png(face)?;
    let mut bytes = CACHE_MAGIC.to_vec();
    bytes.extend_from_slice(uuid.as_bytes());
    bytes.push(b'\n');
    bytes.extend_from_slice(name.as_bytes());
    bytes.push(b'\n');
    bytes.extend_from_slice(&png);
    Some(bytes)
}

fn decode_cache_entry(bytes: &[u8]) -> Option<CachedFace> {
    let rest = bytes.strip_prefix(CACHE_MAGIC)?;
    let (uuid, rest) = split_line(rest)?;
    let (name, png) = split_line(rest)?;
    let uuid = normalize_uuid(uuid)?;
    let name = name.trim().to_string();
    if name.is_empty() {
        return None;
    }
    let face = decode_face_png(png)?;
    Some(CachedFace { uuid, name, face })
}

fn split_line(bytes: &[u8]) -> Option<(&str, &[u8])> {
    let end = bytes.iter().position(|byte| *byte == b'\n')?;
    let text = std::str::from_utf8(&bytes[..end]).ok()?;
    Some((text, &bytes[end + 1..]))
}

/// The bounded face cache on disk. A file is `<name>.face`; the file contains
/// the magic, the UUID, the name and the 8x8 PNG. The UUID is therefore stored
/// with the face, not only in its file name.
pub struct SkinCache {
    dir: PathBuf,
    limit: usize,
}

impl SkinCache {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self::with_limit(dir, MAX_CACHED_FACES)
    }

    pub fn with_limit(dir: impl Into<PathBuf>, limit: usize) -> Self {
        Self {
            dir: dir.into(),
            limit: limit.max(1),
        }
    }

    fn path(&self, key: &str) -> PathBuf {
        self.dir.join(format!("{key}.face"))
    }

    /// Returns a cached face for this name, or `None` on a miss or a damaged
    /// entry. This is a small read and a tiny PNG decode, so it can run on the
    /// frame that first shows a player.
    pub fn load(&self, name: &str) -> Option<CachedFace> {
        let key = cache_key(name)?;
        let path = self.path(&key);
        let metadata = fs::metadata(&path).ok()?;
        if metadata.len() > MAX_FACE_FILE {
            return None;
        }
        let bytes = fs::read(path).ok()?;
        let cached = decode_cache_entry(&bytes)?;
        if !cached.name.eq_ignore_ascii_case(name.trim()) || !cached.face.is_visible() {
            return None;
        }
        Some(cached)
    }

    /// Writes the face and its UUID, then trims the cache to the limit.
    pub fn store(&self, name: &str, uuid: &str, face: &Face) -> Result<(), String> {
        let key = cache_key(name).ok_or_else(|| "invalid player name".to_string())?;
        let uuid = normalize_uuid(uuid).ok_or_else(|| "invalid player UUID".to_string())?;
        if !face.is_visible() {
            return Err("the player face is empty".to_string());
        }
        let bytes = encode_cache_entry(&uuid, name.trim(), face)
            .ok_or_else(|| "could not encode the player face".to_string())?;
        fs::create_dir_all(&self.dir)
            .map_err(|error| format!("could not create the face cache: {error}"))?;
        let path = self.path(&key);
        let tmp = self.dir.join(format!(".{key}.tmp"));
        fs::write(&tmp, &bytes)
            .map_err(|error| format!("could not write the face cache: {error}"))?;
        if path.exists() {
            if let Err(error) = fs::remove_file(&path) {
                let _ = fs::remove_file(&tmp);
                return Err(format!("could not replace the face cache: {error}"));
            }
        }
        if let Err(error) = fs::rename(&tmp, &path) {
            let _ = fs::remove_file(&tmp);
            return Err(format!("could not finish the face cache: {error}"));
        }
        self.prune();
        Ok(())
    }

    fn prune(&self) {
        let Ok(read) = fs::read_dir(&self.dir) else {
            return;
        };
        let mut faces: Vec<(SystemTime, PathBuf)> = read
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .path()
                    .extension()
                    .is_some_and(|extension| extension == "face")
            })
            .map(|entry| {
                let path = entry.path();
                let modified = entry
                    .metadata()
                    .and_then(|metadata| metadata.modified())
                    .unwrap_or(UNIX_EPOCH);
                (modified, path)
            })
            .collect();
        if faces.len() <= self.limit {
            return;
        }
        faces.sort_by_key(|(modified, _)| *modified);
        for (_, path) in faces.iter().take(faces.len() - self.limit) {
            let _ = fs::remove_file(path);
        }
    }
}

/// Composites the hat overlay onto the 8x8 front face. The base face starts at
/// (8,8) and the hat overlay at (40,8) in the 64x64 layout. A 64x32 legacy skin
/// works the same way. Larger skins are sampled at their scale so the result is
/// still exactly 8x8.
pub fn crop_face(skin: &RgbaImage) -> Option<Face> {
    let (width, height) = skin.dimensions();
    if width < 64 || width % 64 != 0 {
        return None;
    }
    let scale = width / 64;
    if height < 32 * scale {
        return None;
    }
    let mut pixels = [[0u8; 4]; FACE_PIXELS];
    for y in 0..FACE_SIZE {
        for x in 0..FACE_SIZE {
            let base_x = 8 * scale + x * scale;
            let base_y = 8 * scale + y * scale;
            let base = skin.get_pixel(base_x, base_y).0;
            let overlay_x = 40 * scale + x * scale;
            let overlay_y = 8 * scale + y * scale;
            let overlay = if overlay_x < width && overlay_y < height {
                skin.get_pixel(overlay_x, overlay_y).0
            } else {
                [0, 0, 0, 0]
            };
            pixels[(y * FACE_SIZE + x) as usize] = blend(base, overlay);
        }
    }
    let face = Face::from_pixels(pixels);
    face.is_visible().then_some(face)
}

fn blend(base: [u8; 4], overlay: [u8; 4]) -> [u8; 4] {
    let over_alpha = overlay[3] as u32;
    if over_alpha == 255 {
        return overlay;
    }
    if over_alpha == 0 {
        return base;
    }
    let base_alpha = base[3] as u32;
    let inverse = 255 - over_alpha;
    let out_alpha = over_alpha + (base_alpha * inverse) / 255;
    if out_alpha == 0 {
        return [0, 0, 0, 0];
    }
    let channel = |over: u8, base: u8| {
        ((over as u32 * over_alpha) + (base as u32 * base_alpha * inverse) / 255) / out_alpha
    };
    [
        channel(overlay[0], base[0]) as u8,
        channel(overlay[1], base[1]) as u8,
        channel(overlay[2], base[2]) as u8,
        out_alpha as u8,
    ]
}

/// The initials shown when no cached or fetched face exists. A single-word name
/// uses its first letter; `Alex_99` becomes `A9`.
pub fn initials(name: &str) -> String {
    let mut result = String::new();
    for part in name.split(|character: char| !character.is_alphanumeric()) {
        if let Some(character) = part.chars().next() {
            result.extend(character.to_uppercase());
            if result.chars().count() >= 2 {
                break;
            }
        }
    }
    if result.is_empty() {
        "?".to_string()
    } else {
        result
    }
}

/// Fetches a face from Mojang by name:
/// name -> profile UUID -> session profile -> texture URL -> skin PNG -> face.
pub fn fetch_face_by_name(name: &str) -> Result<FetchedFace, String> {
    let name = name.trim();
    if cache_key(name).is_none() {
        return Err("invalid player name".to_string());
    }
    let profile_url = format!("{PROFILE_API}{}", encode_segment(name));
    let profile = get_json(&profile_url, MAX_PROFILE_BYTES)?;
    let uuid = profile
        .get("id")
        .and_then(serde_json::Value::as_str)
        .and_then(normalize_uuid)
        .ok_or_else(|| "Mojang did not return a UUID".to_string())?;
    let session_url = format!("{SESSION_API}{uuid}");
    let session = get_json(&session_url, MAX_PROFILE_BYTES)?;
    let skin_url =
        profile_skin_url(&session).ok_or_else(|| "the player has no skin texture".to_string())?;
    let skin_bytes = get_bytes(&skin_url, MAX_SKIN_BYTES)?;
    let skin = image::load_from_memory(&skin_bytes)
        .map_err(|error| format!("the skin is not a readable image: {error}"))?
        .to_rgba8();
    let face = crop_face(&skin).ok_or_else(|| "the skin has no usable face".to_string())?;
    let fetched_name = session
        .get("name")
        .and_then(serde_json::Value::as_str)
        .unwrap_or(name)
        .to_string();
    Ok(FetchedFace {
        uuid,
        name: fetched_name,
        face,
    })
}

fn profile_skin_url(profile: &serde_json::Value) -> Option<String> {
    let properties = profile.get("properties")?.as_array()?;
    let textures = properties.iter().find(|property| {
        property.get("name").and_then(serde_json::Value::as_str) == Some("textures")
    })?;
    let encoded = textures.get("value")?.as_str()?;
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .ok()?;
    let texture: serde_json::Value = serde_json::from_slice(&decoded).ok()?;
    texture
        .pointer("/textures/SKIN/url")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
}

fn encode_segment(name: &str) -> String {
    let mut encoded = String::new();
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-' {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

fn get_json(url: &str, limit: u64) -> Result<serde_json::Value, String> {
    let text = get_text(url, limit)?;
    serde_json::from_str(&text).map_err(|error| format!("unexpected Mojang response: {error}"))
}

fn get_text(url: &str, limit: u64) -> Result<String, String> {
    let mut response = ureq::get(url)
        .config()
        .timeout_connect(Some(CONNECT_TIMEOUT))
        .timeout_global(Some(FETCH_TIMEOUT))
        .build()
        .header("User-Agent", USER_AGENT)
        .call()
        .map_err(|error| format!("skin request failed: {error}"))?;
    response
        .body_mut()
        .with_config()
        .limit(limit)
        .read_to_string()
        .map_err(|error| format!("skin response failed: {error}"))
}

fn get_bytes(url: &str, limit: u64) -> Result<Vec<u8>, String> {
    let mut response = ureq::get(url)
        .config()
        .timeout_connect(Some(CONNECT_TIMEOUT))
        .timeout_global(Some(FETCH_TIMEOUT))
        .build()
        .header("User-Agent", USER_AGENT)
        .call()
        .map_err(|error| format!("skin image request failed: {error}"))?;
    response
        .body_mut()
        .with_config()
        .limit(limit)
        .read_to_vec()
        .map_err(|error| format!("skin image response failed: {error}"))
}

type FetchSlot = Arc<Mutex<Option<Result<FetchedFace, String>>>>;

enum FaceEntry {
    Loading(FetchSlot),
    Ready(egui::TextureHandle),
    Failed,
}

/// Per-frame texture cache. A miss first checks the disk cache; only a true
/// miss starts one background fetch. While the fetch runs, `texture` returns
/// `None` immediately so the row can draw its initials.
pub struct PlayerFaceCache {
    cache: SkinCache,
    fetcher: SkinFetcher,
    entries: HashMap<String, FaceEntry>,
}

impl PlayerFaceCache {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self::with_fetcher(dir, Arc::new(fetch_face_by_name))
    }

    pub fn with_fetcher(dir: impl Into<PathBuf>, fetcher: SkinFetcher) -> Self {
        Self {
            cache: SkinCache::new(dir),
            fetcher,
            entries: HashMap::new(),
        }
    }

    /// Replaces the network boundary. UI tests use this to stay offline.
    pub fn set_fetcher(&mut self, fetcher: SkinFetcher) {
        self.fetcher = fetcher;
    }

    /// Drops failed entries so the next frame tries those players again. The
    /// Players Refresh action calls this; a transient network failure must not
    /// leave the row on initials until the app restarts.
    pub fn retry_failed(&mut self) {
        self.entries
            .retain(|_, entry| !matches!(entry, FaceEntry::Failed));
    }

    /// Returns a ready nearest-neighbour texture. `None` means the caller must
    /// draw the initials square. This never waits for the network.
    pub fn texture(&mut self, ctx: &egui::Context, name: &str) -> Option<egui::TextureHandle> {
        let key = cache_key(name)?;
        if !self.entries.contains_key(&key) {
            if let Some(cached) = self.cache.load(name) {
                let texture = cached.face.texture(ctx, &key);
                self.entries
                    .insert(key.clone(), FaceEntry::Ready(texture.clone()));
                return Some(texture);
            }
            if self.entries.len() >= MAX_ACTIVE_FACES {
                self.entries.clear();
            }
            let slot: FetchSlot = Arc::new(Mutex::new(None));
            let worker = slot.clone();
            let fetcher = self.fetcher.clone();
            let requested = name.trim().to_string();
            let worker_ctx = ctx.clone();
            std::thread::spawn(move || {
                let result =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| fetcher(&requested)))
                        .unwrap_or_else(|_| {
                            Err("the skin request stopped unexpectedly".to_string())
                        });
                if let Ok(mut guard) = worker.lock() {
                    *guard = Some(result);
                }
                worker_ctx.request_repaint();
            });
            self.entries.insert(key.clone(), FaceEntry::Loading(slot));
        }

        let slot = match self.entries.get(&key) {
            Some(FaceEntry::Ready(texture)) => return Some(texture.clone()),
            Some(FaceEntry::Failed) => return None,
            Some(FaceEntry::Loading(slot)) => slot.clone(),
            None => return None,
        };
        let result = slot.lock().ok().and_then(|mut guard| guard.take());
        match result {
            Some(Ok(fetched)) if fetched.face.is_visible() => {
                let _ = self.cache.store(name, &fetched.uuid, &fetched.face);
                let texture = fetched.face.texture(ctx, &key);
                self.entries.insert(key, FaceEntry::Ready(texture.clone()));
                Some(texture)
            }
            Some(Err(_)) | Some(Ok(_)) => {
                self.entries.insert(key, FaceEntry::Failed);
                None
            }
            None => {
                ctx.request_repaint_after(Duration::from_millis(150));
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::sync::Barrier;

    fn temp_dir(tag: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let dir = std::env::temp_dir().join(format!(
            "crafthost-skin-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample_skin() -> RgbaImage {
        let mut skin = RgbaImage::from_pixel(64, 64, Rgba([0, 0, 0, 0]));
        // Sentinel: the crop must not use the texture origin.
        skin.put_pixel(0, 0, Rgba([255, 255, 0, 255]));
        skin.put_pixel(8, 8, Rgba([10, 20, 30, 255]));
        skin.put_pixel(9, 8, Rgba([40, 50, 60, 255]));
        skin.put_pixel(10, 8, Rgba([70, 80, 90, 255]));
        // Hat overlay: opaque red hides the base; transparent leaves it.
        skin.put_pixel(40, 8, Rgba([200, 10, 20, 255]));
        skin.put_pixel(41, 8, Rgba([0, 0, 0, 0]));
        skin
    }

    #[test]
    fn crop_uses_the_front_face_and_composites_the_hat_overlay() {
        let face = crop_face(&sample_skin()).expect("a 64x64 skin has a face");
        assert_eq!(face.pixel(0, 0), [200, 10, 20, 255]);
        assert_eq!(face.pixel(1, 0), [40, 50, 60, 255]);
        assert_eq!(face.pixel(2, 0), [70, 80, 90, 255]);
    }

    #[test]
    fn crop_supports_a_legacy_64x32_skin() {
        let mut skin = RgbaImage::from_pixel(64, 32, Rgba([1, 2, 3, 255]));
        skin.put_pixel(40, 8, Rgba([9, 8, 7, 255]));
        let face = crop_face(&skin).expect("legacy skins have a face");
        assert_eq!(face.pixel(0, 0), [9, 8, 7, 255]);
        assert_eq!(face.pixel(1, 0), [1, 2, 3, 255]);
    }

    #[test]
    fn crop_rejects_an_image_without_a_visible_face() {
        assert!(crop_face(&RgbaImage::new(32, 32)).is_none());
        assert!(crop_face(&RgbaImage::new(64, 8)).is_none());
        assert!(crop_face(&RgbaImage::new(64, 64)).is_none());
    }

    #[test]
    fn cache_round_trips_the_face_and_stores_the_uuid() {
        let dir = temp_dir("roundtrip");
        let cache = SkinCache::new(&dir);
        let uuid = "069a79f444e94726a5befca90e38aaf5";
        let face = Face::solid([12, 34, 56, 255]);
        cache.store("Steve", uuid, &face).unwrap();
        let bytes = fs::read(dir.join("steve.face")).unwrap();
        assert!(
            String::from_utf8_lossy(&bytes).contains(uuid),
            "the cached file must carry the UUID"
        );
        let cached = cache.load("steve").expect("cache hit");
        assert_eq!(cached.uuid, uuid);
        assert_eq!(cached.name, "Steve");
        assert_eq!(cached.face, face);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn cache_is_bounded() {
        let dir = temp_dir("bounded");
        let cache = SkinCache::with_limit(&dir, 2);
        for index in 0..3 {
            cache
                .store(
                    &format!("Player{index}"),
                    &format!("{index:032x}"),
                    &Face::solid([index as u8, 0, 0, 255]),
                )
                .unwrap();
        }
        let count = fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .path()
                    .extension()
                    .is_some_and(|extension| extension == "face")
            })
            .count();
        assert_eq!(count, 2);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_cache_hit_does_not_start_a_fetch() {
        let dir = temp_dir("hit");
        let uuid = "069a79f444e94726a5befca90e38aaf5";
        SkinCache::new(&dir)
            .store("Steve", uuid, &Face::solid([1, 2, 3, 255]))
            .unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = calls.clone();
        let fetcher: SkinFetcher = Arc::new(move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
            Err("must not fetch a cached face".to_string())
        });
        let mut faces = PlayerFaceCache::with_fetcher(&dir, fetcher);
        let ctx = egui::Context::default();
        assert!(faces.texture(&ctx, "Steve").is_some());
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_failed_fetch_leaves_the_fallback_available_once() {
        let dir = temp_dir("failed");
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = calls.clone();
        let fetcher: SkinFetcher = Arc::new(move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
            Err("offline".to_string())
        });
        let mut faces = PlayerFaceCache::with_fetcher(&dir, fetcher);
        let ctx = egui::Context::default();
        assert!(faces.texture(&ctx, "Alex").is_none());
        for _ in 0..100 {
            if calls.load(Ordering::SeqCst) == 1 {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(faces.texture(&ctx, "Alex").is_none());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_slow_fetch_does_not_block_the_row() {
        let dir = temp_dir("slow");
        let barrier = Arc::new(Barrier::new(2));
        let release = barrier.clone();
        let fetcher: SkinFetcher = Arc::new(move |_| {
            release.wait();
            Err("late".to_string())
        });
        let mut faces = PlayerFaceCache::with_fetcher(&dir, fetcher);
        let ctx = egui::Context::default();
        let started = std::time::Instant::now();
        assert!(faces.texture(&ctx, "Herobrine").is_none());
        assert!(
            started.elapsed() < Duration::from_millis(100),
            "the UI waited for the skin request"
        );
        barrier.wait();
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn texture_payload_is_read_from_the_session_property() {
        let texture = serde_json::json!({
            "textures": {
                "SKIN": { "url": "https://textures.minecraft.net/texture/abc" }
            }
        });
        let encoded = base64::engine::general_purpose::STANDARD.encode(texture.to_string());
        let profile = serde_json::json!({
            "properties": [{ "name": "textures", "value": encoded }]
        });
        assert_eq!(
            profile_skin_url(&profile).as_deref(),
            Some("https://textures.minecraft.net/texture/abc")
        );
        assert!(profile_skin_url(&serde_json::json!({ "properties": [] })).is_none());
    }

    #[test]
    fn initials_are_short_and_honest() {
        assert_eq!(initials("Steve"), "S");
        assert_eq!(initials("Alex_99"), "A9");
        assert_eq!(initials("Player One"), "PO");
        assert_eq!(initials(""), "?");
    }

    #[test]
    fn cache_rejects_paths_and_bad_uuids() {
        let dir = temp_dir("unsafe");
        let cache = SkinCache::new(&dir);
        assert!(cache
            .store(
                "../Steve",
                "069a79f444e94726a5befca90e38aaf5",
                &Face::solid([0; 4])
            )
            .is_err());
        assert!(cache
            .store("Steve", "not-a-uuid", &Face::solid([0; 4]))
            .is_err());
        assert!(!dir.join("steve.face").exists());
        let _ = fs::remove_dir_all(dir);
    }
}
