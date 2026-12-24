//! Quiet snow for the start areas during the winter window.
//!
//! The flakes are a few deterministic points painted behind the page content:
//! no images, no external files and no allocation. The effect stays off when
//! the system asks for reduced motion or on low-RAM Android devices.

use std::time::Duration;

use egui::{Color32, Pos2};

use crate::theme;

const FLAKE_COUNT: usize = 24;
const FRAME_INTERVAL: Duration = Duration::from_millis(80);

/// Paints the snow behind the current panel if the winter effect is enabled.
pub fn paint_background(ui: &egui::Ui) {
    if !theme::winter_snow_enabled() {
        return;
    }
    paint(ui, ui.max_rect());
}

fn paint(ui: &egui::Ui, rect: egui::Rect) {
    if !theme::winter_snow_enabled() || rect.width() <= 1.0 || rect.height() <= 1.0 {
        return;
    }
    let time = ui.input(|input| input.time) as f32;
    let flake = theme::text_strong();
    let painter = ui.painter_at(rect);
    let span = rect.height() + 12.0;
    for index in 0..FLAKE_COUNT {
        let seed = index as f32;
        // Deterministic scatter from the index, so no frame needs randomness.
        let spread_x = (seed * 0.618_034 + 0.137).fract();
        let spread_y = (seed * 0.381_966 + 0.271).fract();
        let speed = 5.0 + (seed * 1.7).sin().abs() * 7.0;
        let sway = (time * 0.35 + seed * 1.9).sin() * 7.0;
        let x = rect.left() + (spread_x * rect.width() + sway).rem_euclid(rect.width());
        let y = rect.top() + (spread_y * span + time * speed).rem_euclid(span) - 6.0;
        let radius = 0.7 + (index % 3) as f32 * 0.45;
        let alpha = 34 + (index % 4) as u8 * 13;
        painter.circle_filled(
            Pos2::new(x, y),
            radius,
            Color32::from_rgba_unmultiplied(flake.r(), flake.g(), flake.b(), alpha),
        );
    }
    ui.ctx().request_repaint_after(FRAME_INTERVAL);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snow_is_off_outside_the_winter_window_and_when_motion_is_reduced() {
        use chrono::NaiveDate;
        let day = |month, day| NaiveDate::from_ymd_opt(2026, month, day).unwrap();
        theme::set_theme_date_override(Some(day(3, 1)));
        assert!(!theme::winter_snow_enabled());
        theme::set_theme_date_override(Some(day(12, 24)));
        std::env::set_var("CRAFTHOST_REDUCE_MOTION", "1");
        assert!(!theme::winter_snow_enabled());
        std::env::remove_var("CRAFTHOST_REDUCE_MOTION");
        assert!(theme::winter_snow_enabled());
        theme::set_theme_date_override(None);
    }
}
