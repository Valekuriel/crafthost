//! Native window setup shared by the executable and its icon resource.
//!
//! The app owns its title bar, so the native window is deliberately
//! undecorated. The window icon and the ICO that `build.rs` embeds into the
//! executable use the same flat amber rack mark. Each size is drawn at its
//! own pixel size, so Windows never stretches one bitmap.
//!
//! On Linux the window also reports an app ID. A Wayland compositor and an X11
//! window manager use it to match the window with `crafthost.desktop`, which is
//! where the dock and the taskbar take the Crafthost icon from.

use egui::{IconData, ViewportBuilder};

pub const APP_NAME: &str = "Crafthost";
pub const BRAND: &str = "CRAFTHOST";
/// Must match the packaged `crafthost.desktop` file name, its `Icon=` value and
/// its `StartupWMClass=`. All three are `crafthost`, lowercase.
pub const APP_ID: &str = "crafthost";
pub const INITIAL_SIZE: [f32; 2] = [1300.0, 840.0];
pub const MINIMUM_SIZE: [f32; 2] = [1020.0, 640.0];

const ICON_PNG: &[u8] = include_bytes!("../assets/crafthost-256.png");
#[cfg(test)]
const ICON_16_PNG: &[u8] = include_bytes!("../assets/crafthost-16.png");
#[cfg(test)]
const ICON_32_PNG: &[u8] = include_bytes!("../assets/crafthost-32.png");
#[cfg(test)]
const ICON_48_PNG: &[u8] = include_bytes!("../assets/crafthost-48.png");
#[cfg(test)]
const ICON_ICO: &[u8] = include_bytes!("../assets/crafthost.ico");

/// Native window title. It names the exact package version, so the taskbar
/// and Alt-Tab entry match About and the update check.
pub fn window_title() -> String {
    format!("{APP_NAME} {}", crate::version::VERSION)
}

pub fn native_options() -> eframe::NativeOptions {
    eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_title(window_title())
            .with_app_id(APP_ID)
            .with_inner_size(INITIAL_SIZE)
            .with_min_inner_size(MINIMUM_SIZE)
            .with_decorations(false)
            .with_icon(icon()),
        ..Default::default()
    }
}

/// The window icon. `with_icon` is what winit gives the HWND, while the ICO
/// in the executable resource covers Explorer, the taskbar and Alt-Tab even
/// before the window exists.
pub fn icon() -> IconData {
    let mut icon = decode_png(ICON_PNG);
    if crate::theme::winter_active() {
        recolor_amber_to_frost(&mut icon.rgba);
    }
    icon
}

/// Swaps the warm amber tile pixels of the window icon for the winter frost
/// blue while the winter theme is active. Dark rails and transparency stay.
fn recolor_amber_to_frost(rgba: &mut [u8]) {
    for pixel in rgba.as_chunks_mut::<4>().0 {
        if pixel[3] == 0 {
            continue;
        }
        let red = pixel[0] as u32;
        let blue = pixel[2] as u32;
        if red > blue + 20 && red > 60 {
            pixel[0] = ((red * 159) / 217).min(255) as u8;
            pixel[1] = ((red * 199) / 217).min(255) as u8;
            pixel[2] = ((red * 232) / 217).min(255) as u8;
        }
    }
}

fn decode_png(bytes: &[u8]) -> IconData {
    let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    let Ok(mut reader) = decoder.read_info() else {
        return IconData::default();
    };
    let Some(size) = reader.output_buffer_size() else {
        return IconData::default();
    };
    let mut rgba = vec![0; size];
    let Ok(info) = reader.next_frame(&mut rgba) else {
        return IconData::default();
    };
    if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
        return IconData::default();
    }
    rgba.truncate(info.buffer_size());
    IconData {
        rgba,
        width: info.width,
        height: info.height,
    }
}

#[cfg(test)]
fn ico_entry(bytes: &[u8], size: u32) -> &[u8] {
    let count = u16::from_le_bytes([bytes[4], bytes[5]]) as usize;
    for index in 0..count {
        let entry = 6 + index * 16;
        let width = bytes[entry];
        let entry_size = if width == 0 { 256 } else { width as u32 };
        if entry_size == size {
            let length = u32::from_le_bytes(bytes[entry + 8..entry + 12].try_into().unwrap());
            let offset = u32::from_le_bytes(bytes[entry + 12..entry + 16].try_into().unwrap());
            return &bytes[offset as usize..(offset + length) as usize];
        }
    }
    panic!("ICO has no {size}px entry");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_title_names_the_package_version() {
        assert_eq!(
            window_title(),
            format!("Crafthost {}", crate::version::VERSION)
        );
    }

    #[test]
    fn the_window_icon_is_a_full_size_rgba_image() {
        crate::theme::set_theme_date_override(Some(
            chrono::NaiveDate::from_ymd_opt(2026, 3, 1).unwrap(),
        ));
        let icon = icon();
        assert_eq!(icon.width, 256);
        assert_eq!(icon.height, 256);
        assert_eq!(icon.rgba.len(), 256 * 256 * 4);
        // The amber body must be opaque and the outside corners transparent.
        assert_eq!(&icon.rgba[..4], &[0, 0, 0, 0]);
        let center = (128 * 256 + 128) * 4;
        assert!(icon.rgba[center + 3] > 0);
        // A point on the amber tile away from the dark rack rails. The red
        // channel must dominate: a green icon would put G above R here.
        let amber = (128 * 256 + 235) * 4;
        assert!(icon.rgba[amber + 3] > 0, "the icon tile must be opaque");
        assert!(
            icon.rgba[amber] > icon.rgba[amber + 1] && icon.rgba[amber + 1] > icon.rgba[amber + 2],
            "the icon must be amber, not green: {:?}",
            &icon.rgba[amber..amber + 4]
        );
        for index in (0..icon.rgba.len()).step_by(4) {
            let pixel = &icon.rgba[index..index + 4];
            if pixel[3] == 0 {
                continue;
            }
            assert!(
                pixel[0] >= pixel[1],
                "no opaque icon pixel may be green-dominant: {pixel:?}"
            );
        }
    }

    #[test]
    fn the_native_window_is_undecorated_and_has_a_minimum_size() {
        let viewport = native_options().viewport;
        assert_eq!(viewport.decorations, Some(false));
        assert_eq!(viewport.inner_size, Some(INITIAL_SIZE.into()));
        assert_eq!(viewport.min_inner_size, Some(MINIMUM_SIZE.into()));
    }

    #[test]
    fn the_window_reports_the_packaged_app_id() {
        // The desktop file, its Icon= and the dock lookup all use this name.
        assert_eq!(APP_ID, "crafthost");
        assert_eq!(native_options().viewport.app_id.as_deref(), Some(APP_ID));
        assert!(
            APP_ID
                .chars()
                .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-'),
            "a Linux app ID must be lowercase and match the .desktop file name"
        );
    }

    #[test]
    fn the_windows_icon_resource_has_small_and_large_entries() {
        assert_eq!(&ICON_ICO[0..4], &[0, 0, 1, 0]);
        let count = u16::from_le_bytes([ICON_ICO[4], ICON_ICO[5]]) as usize;
        let sizes: Vec<u32> = (0..count)
            .map(|index| {
                let width = ICON_ICO[6 + index * 16];
                if width == 0 {
                    256
                } else {
                    width as u32
                }
            })
            .collect();
        assert_eq!(sizes, vec![16, 20, 24, 32, 40, 48, 64, 128, 256]);
    }

    #[test]
    fn the_window_icon_matches_the_256px_executable_entry() {
        crate::theme::set_theme_date_override(Some(
            chrono::NaiveDate::from_ymd_opt(2026, 3, 1).unwrap(),
        ));
        let window_icon = icon();
        let executable_icon = decode_png(ico_entry(ICON_ICO, 256));
        assert_eq!(window_icon.width, executable_icon.width);
        assert_eq!(window_icon.height, executable_icon.height);
        assert_eq!(window_icon.rgba, executable_icon.rgba);
    }

    #[test]
    fn every_reported_icon_size_is_its_own_bitmap_of_the_same_mark() {
        // A stretched bitmap would fail one of these checks: the PNG must be
        // exactly its size, and the ICO entry for that size must be identical.
        for (bytes, size) in [(ICON_16_PNG, 16), (ICON_32_PNG, 32), (ICON_48_PNG, 48)] {
            let png = decode_png(bytes);
            assert_eq!((png.width, png.height), (size, size));
            let ico = decode_png(ico_entry(ICON_ICO, size));
            assert_eq!((ico.width, ico.height), (size, size));
            assert_eq!(
                png.rgba, ico.rgba,
                "the {size}px PNG and the {size}px ICO entry must be the same mark"
            );
        }
    }
}
