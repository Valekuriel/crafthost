//! The server-list icon (`server-icon.png`).
//!
//! Minecraft wants exactly 64×64 pixels and PNG. A picked PNG, JPEG or WebP is
//! centre-cropped to a square, scaled to 64×64 and encoded as PNG. Other formats
//! are refused with a clear message. No new image dependency is used: the image
//! crate already backs project icons and player faces.

use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use image::{ImageFormat, RgbaImage};

/// The size Minecraft requires.
pub const ICON_SIZE: u32 = 64;
/// Refuse huge input before it can occupy a lot of memory.
pub const MAX_SOURCE_BYTES: u64 = 25 * 1024 * 1024;

const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedIcon {
    /// A complete 64×64 PNG file.
    pub png: Vec<u8>,
    /// The same pixels as RGBA bytes, for the live preview texture.
    pub rgba: Vec<u8>,
}

pub fn icon_path(dir: &Path) -> PathBuf {
    dir.join("server-icon.png")
}

/// Read any supported image, centre-crop the largest square, resize it to
/// 64×64 and encode a fresh PNG. The source file is never modified.
pub fn prepare(path: &Path) -> Result<PreparedIcon, String> {
    let size = fs::metadata(path)
        .map_err(|error| format!("Could not read that image: {error}"))?
        .len();
    if size > MAX_SOURCE_BYTES {
        return Err(format!(
            "That image is larger than {} MB. Pick a smaller file.",
            MAX_SOURCE_BYTES / (1024 * 1024)
        ));
    }
    let bytes = fs::read(path).map_err(|error| format!("Could not read that image: {error}"))?;
    prepare_bytes(&bytes)
}

/// The same conversion for an image the web panel already received in memory.
/// Size and format rules match [`prepare`].
pub fn prepare_bytes(bytes: &[u8]) -> Result<PreparedIcon, String> {
    if bytes.len() as u64 > MAX_SOURCE_BYTES {
        return Err(format!(
            "That image is larger than {} MB. Pick a smaller file.",
            MAX_SOURCE_BYTES / (1024 * 1024)
        ));
    }
    let image = image::load_from_memory(bytes).map_err(|_| {
        "That file is not a PNG, JPEG or WebP image. Choose one of those formats; \
         Crafthost writes server-icon.png as PNG."
            .to_string()
    })?;
    let (width, height) = (image.width(), image.height());
    if width == 0 || height == 0 {
        return Err("That image has no pixels.".to_string());
    }
    let side = width.min(height);
    let x = (width - side) / 2;
    let y = (height - side) / 2;
    let icon: RgbaImage = image
        .crop_imm(x, y, side, side)
        .resize_exact(ICON_SIZE, ICON_SIZE, image::imageops::FilterType::Lanczos3)
        .to_rgba8();
    let mut png = Vec::new();
    image::DynamicImage::ImageRgba8(icon.clone())
        .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
        .map_err(|error| format!("Could not convert that image to PNG: {error}"))?;
    if !png.starts_with(PNG_SIGNATURE) {
        return Err("The converted icon is not a PNG file.".to_string());
    }
    Ok(PreparedIcon {
        png,
        rgba: icon.into_raw(),
    })
}

/// Write `server-icon.png` atomically. Only a real PNG can reach the server.
pub fn write(dir: &Path, png: &[u8]) -> Result<PathBuf, String> {
    if !png.starts_with(PNG_SIGNATURE) {
        return Err("The server icon must be a PNG file.".to_string());
    }
    let path = icon_path(dir);
    let tmp = dir.join("server-icon.png.tmp");
    fs::write(&tmp, png).map_err(|error| format!("Could not write server-icon.png: {error}"))?;
    fs::rename(&tmp, &path)
        .map_err(|error| format!("Could not replace server-icon.png: {error}"))?;
    Ok(path)
}

/// Remove the icon. A missing file is not an error; `Ok(false)` says there was
/// nothing to remove.
pub fn remove(dir: &Path) -> Result<bool, String> {
    match fs::remove_file(icon_path(dir)) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("Could not remove server-icon.png: {error}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn scratch(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "crafthost-icon-{name}-{}-{nanos}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    fn write_wide_test_png(path: &Path) {
        let mut image = RgbaImage::new(128, 64);
        for (x, _, pixel) in image.enumerate_pixels_mut() {
            *pixel = if x < 32 {
                image::Rgba([255, 0, 0, 255])
            } else if x < 96 {
                image::Rgba([0, 255, 0, 255])
            } else {
                image::Rgba([0, 0, 255, 255])
            };
        }
        image::DynamicImage::ImageRgba8(image)
            .save_with_format(path, ImageFormat::Png)
            .unwrap();
    }

    #[test]
    fn a_wide_image_is_centre_cropped_and_scaled_to_sixty_four() {
        let dir = scratch("crop");
        let source = dir.join("wide.png");
        write_wide_test_png(&source);
        let prepared = prepare(&source).unwrap();
        assert!(prepared.png.starts_with(PNG_SIGNATURE));
        let decoded = image::load_from_memory(&prepared.png).unwrap().to_rgba8();
        assert_eq!(decoded.dimensions(), (ICON_SIZE, ICON_SIZE));
        // The centre crop is all green; the red and blue sides must be gone.
        assert_eq!(decoded.get_pixel(0, 0).0, [0, 255, 0, 255]);
        assert_eq!(decoded.get_pixel(63, 63).0, [0, 255, 0, 255]);
        assert_eq!(prepared.rgba.len(), (ICON_SIZE * ICON_SIZE * 4) as usize);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_non_image_is_refused_with_a_clear_message() {
        let dir = scratch("refuse");
        let source = dir.join("notes.txt");
        fs::write(&source, "not an image").unwrap();
        let error = prepare(&source).unwrap_err();
        assert!(error.contains("PNG, JPEG or WebP"), "{error}");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn writing_and_removing_the_icon_is_atomic_and_idempotent() {
        let dir = scratch("write");
        let source = dir.join("source.png");
        write_wide_test_png(&source);
        let prepared = prepare(&source).unwrap();

        let path = write(&dir, &prepared.png).unwrap();
        assert!(path.is_file());
        assert!(fs::read(&path).unwrap().starts_with(PNG_SIGNATURE));
        assert!(!dir.join("server-icon.png.tmp").exists());

        let error = write(&dir, b"not a png").unwrap_err();
        assert!(error.contains("PNG"));
        assert!(path.is_file(), "a refused write leaves the old icon alone");

        assert!(remove(&dir).unwrap());
        assert!(!path.exists());
        assert!(!remove(&dir).unwrap());
        let _ = fs::remove_dir_all(dir);
    }
}
