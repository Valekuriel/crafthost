use egui::{Align, Layout, RichText};

use crate::theme;

pub(super) fn card_header(
    ui: &mut egui::Ui,
    title: &str,
    note: &str,
    buttons: impl FnOnce(&mut egui::Ui),
) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(title).size(15.0).strong());
        // The note is decorative: drop it before the buttons can overlap it.
        if !note.is_empty() && ui.available_width() > 300.0 {
            ui.label(RichText::new(note).size(11.5).color(theme::muted()));
        }
        ui.with_layout(Layout::right_to_left(Align::Center), buttons);
    });
    ui.add_space(6.0);
}

/// One compact muted line that explains what an option does and how its on and
/// off states differ. Kept short so the settings screens stay easy to scan.
pub(super) fn help_text(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).size(10.0).color(theme::muted()));
}
