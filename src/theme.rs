use egui::{Color32, FontFamily, FontId, Stroke, TextStyle};

pub const BG: Color32 = Color32::from_rgb(16, 18, 21);
pub const PANEL: Color32 = Color32::from_rgb(22, 25, 29);
pub const CARD: Color32 = Color32::from_rgb(30, 34, 39);
pub const CARD_MARGIN: i8 = 14;
pub const CARD_HOVER: Color32 = Color32::from_rgb(37, 42, 48);
pub const CARD_SELECTED: Color32 = Color32::from_rgb(40, 54, 44);
pub const INPUT: Color32 = Color32::from_rgb(20, 23, 27);
pub const LINE: Color32 = Color32::from_rgb(52, 59, 67);
pub const TEXT: Color32 = Color32::from_rgb(226, 231, 236);
pub const MUTED: Color32 = Color32::from_rgb(140, 150, 161);
/// Quiet label colour for an installed mod that is present but not loaded.
pub const LABEL_MUTED: Color32 = Color32::from_rgb(169, 164, 156);
pub const ACCENT: Color32 = Color32::from_rgb(104, 196, 92);
pub const ACCENT_DIM: Color32 = Color32::from_rgb(45, 78, 44);
pub const AMBER: Color32 = Color32::from_rgb(235, 173, 76);
pub const RED: Color32 = Color32::from_rgb(226, 96, 96);
pub const BLUE: Color32 = Color32::from_rgb(108, 166, 232);

pub fn install(ctx: &egui::Context) {
    let mut style = (*ctx.style()).clone();

    style.text_styles = [
        (
            TextStyle::Heading,
            FontId::new(21.0, FontFamily::Proportional),
        ),
        (TextStyle::Body, FontId::new(14.0, FontFamily::Proportional)),
        (
            TextStyle::Small,
            FontId::new(11.5, FontFamily::Proportional),
        ),
        (
            TextStyle::Button,
            FontId::new(13.5, FontFamily::Proportional),
        ),
        (
            TextStyle::Monospace,
            FontId::new(12.5, FontFamily::Monospace),
        ),
    ]
    .into();

    let mut v = egui::Visuals::dark();
    v.panel_fill = BG;
    v.window_fill = CARD;
    v.window_stroke = Stroke::new(1.0_f32, LINE);
    v.extreme_bg_color = INPUT;
    v.faint_bg_color = Color32::from_rgb(26, 30, 35);
    v.override_text_color = Some(TEXT);
    v.selection.bg_fill = ACCENT_DIM;
    v.selection.stroke = Stroke::new(1.0_f32, ACCENT);
    v.hyperlink_color = ACCENT;

    for w in [
        &mut v.widgets.noninteractive,
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
    ] {
        w.corner_radius = egui::CornerRadius::same(6);
    }
    v.widgets.noninteractive.bg_fill = CARD;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, LINE);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT);
    v.widgets.inactive.bg_fill = Color32::from_rgb(44, 50, 57);
    v.widgets.inactive.weak_bg_fill = Color32::from_rgb(44, 50, 57);
    v.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT);
    v.widgets.hovered.bg_fill = Color32::from_rgb(56, 64, 72);
    v.widgets.hovered.weak_bg_fill = Color32::from_rgb(56, 64, 72);
    v.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
    v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, ACCENT);
    v.widgets.active.bg_fill = Color32::from_rgb(66, 76, 86);
    v.widgets.active.weak_bg_fill = Color32::from_rgb(66, 76, 86);
    v.widgets.active.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);

    style.visuals = v;
    style.spacing.item_spacing = egui::vec2(8.0, 8.0);
    style.spacing.button_padding = egui::vec2(12.0, 6.0);
    style.spacing.interact_size.y = 26.0;
    style.spacing.scroll = egui::style::ScrollStyle::thin();

    ctx.set_style(style);
}

pub fn card() -> egui::Frame {
    egui::Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(1.0_f32, LINE))
        .corner_radius(10)
        .inner_margin(egui::Margin::same(CARD_MARGIN))
}

pub fn inset() -> egui::Frame {
    egui::Frame::new()
        .fill(INPUT)
        .stroke(Stroke::new(1.0_f32, LINE))
        .corner_radius(8)
        .inner_margin(egui::Margin::same(10))
}

pub fn field(ui: &mut egui::Ui, label: &str, hint: &str, value: &mut String) -> egui::Response {
    let label = ui.label(egui::RichText::new(label).size(12.0).color(MUTED));
    ui.add(
        egui::TextEdit::singleline(value)
            .hint_text(hint)
            .desired_width(f32::INFINITY),
    )
    .labelled_by(label.id)
}

pub fn chip(ui: &mut egui::Ui, text: &str, color: Color32) -> egui::Response {
    egui::Frame::new()
        .fill(color.gamma_multiply(0.16))
        .stroke(Stroke::new(1.0_f32, color.gamma_multiply(0.5)))
        .corner_radius(20)
        .inner_margin(egui::Margin::symmetric(9, 3))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).size(11.5).color(color).strong());
        })
        .response
}

pub fn primary_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    primary_button_enabled(ui, text, true)
}

pub fn primary_button_enabled(ui: &mut egui::Ui, text: &str, enabled: bool) -> egui::Response {
    ui.add_enabled(
        enabled,
        egui::Button::new(
            egui::RichText::new(text)
                .color(Color32::from_rgb(12, 22, 12))
                .strong(),
        )
        .fill(ACCENT)
        .corner_radius(7)
        .min_size(egui::vec2(0.0, 32.0)),
    )
}

pub fn danger_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(
        egui::Button::new(egui::RichText::new(text).color(RED).strong())
            .fill(Color32::from_rgb(52, 30, 32))
            .stroke(Stroke::new(1.0_f32, RED.gamma_multiply(0.55)))
            .corner_radius(7)
            .min_size(egui::vec2(0.0, 30.0)),
    )
}

pub fn ghost_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(
        egui::Button::new(egui::RichText::new(text).color(TEXT))
            .fill(Color32::from_rgb(42, 48, 55))
            .corner_radius(7)
            .min_size(egui::vec2(0.0, 30.0)),
    )
}

/// A small, pill-shaped label that also acts as a button. Used by the top bar
/// for the "N runtimes" count, which opens the Java runtimes panel.
pub fn chip_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(
        egui::Button::new(egui::RichText::new(text).size(10.5).color(MUTED))
            .fill(Color32::from_rgb(32, 37, 43))
            .stroke(Stroke::new(1.0_f32, LINE))
            .corner_radius(255)
            .min_size(egui::vec2(0.0, 22.0)),
    )
}

pub fn section_title(ui: &mut egui::Ui, text: &str, note: &str) {
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(text).size(15.0).strong());
        if !note.is_empty() {
            ui.label(egui::RichText::new(note).size(11.5).color(MUTED));
        }
    });
    ui.add_space(4.0);
}
