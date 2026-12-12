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
/// The resource monitor's requested amber accent (`#d9a441`).
pub const RESOURCE_AMBER: Color32 = Color32::from_rgb(217, 164, 65);
pub const RED: Color32 = Color32::from_rgb(226, 96, 96);
pub const BLUE: Color32 = Color32::from_rgb(108, 166, 232);
pub const SCROLL_TRACK: Color32 = PANEL;
pub const SCROLL_HANDLE: Color32 = Color32::from_rgb(66, 72, 79);
pub const SCROLL_HANDLE_HOVER: Color32 = AMBER;
pub const SCROLL_WIDTH: f32 = 6.0;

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
    style.spacing.scroll = scroll_style();

    ctx.set_style(style);
}

fn scroll_style() -> egui::style::ScrollStyle {
    let mut scroll = egui::style::ScrollStyle::solid();
    scroll.bar_width = SCROLL_WIDTH;
    scroll.bar_inner_margin = 0.0;
    scroll.bar_outer_margin = 0.0;
    scroll.handle_min_length = 24.0;
    scroll.foreground_color = false;
    scroll
}

/// Apply the scroll-bar-only visuals to a style. The caller must keep these
/// values away from normal widgets: use [`scroll_area`] or [`combo_box`], which
/// restore the content style before painting anything else.
fn apply_scroll_visuals(style: &mut egui::Style) {
    style.spacing.scroll = scroll_style();
    style.visuals.extreme_bg_color = SCROLL_TRACK;
    for widgets in [
        &mut style.visuals.widgets.noninteractive,
        &mut style.visuals.widgets.inactive,
        &mut style.visuals.widgets.hovered,
        &mut style.visuals.widgets.active,
        &mut style.visuals.widgets.open,
    ] {
        widgets.corner_radius = egui::CornerRadius::ZERO;
    }
    style.visuals.widgets.inactive.bg_fill = SCROLL_HANDLE;
    style.visuals.widgets.hovered.bg_fill = SCROLL_HANDLE_HOVER;
    style.visuals.widgets.active.bg_fill = SCROLL_HANDLE_HOVER;
}

/// Show a scroll area with the shared scroll-bar style. The content is painted
/// with the normal style, so text fields and buttons inside it do not inherit
/// the scroll track colour or the square scroll corners.
pub fn scroll_area<R>(
    ui: &mut egui::Ui,
    area: egui::ScrollArea,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::scroll_area::ScrollAreaOutput<R> {
    let normal = (**ui.style()).clone();
    apply_scroll_visuals(ui.style_mut());
    let output = area.show(ui, |content| {
        *content.style_mut() = normal.clone();
        add_contents(content)
    });
    *ui.style_mut() = normal;
    output
}

/// Show a combo box with the shared scroll-bar style in its popup. The popup
/// is an `Area`, and egui builds that area from the context style, so the
/// scroll style is applied there for the duration of the popup creation. The
/// combo button itself keeps the normal widget style.
pub fn combo_box<R>(
    ui: &mut egui::Ui,
    combo: egui::ComboBox,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::InnerResponse<Option<R>> {
    let ctx = ui.ctx().clone();
    let normal = ctx.style();
    let mut scroll = (*normal).clone();
    apply_scroll_visuals(&mut scroll);
    ctx.set_style(scroll);
    let response = combo.show_ui(ui, add_contents);
    ctx.set_style(normal);
    response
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scroll_style_is_square_and_quiet() {
        let scroll = scroll_style();
        assert!(!scroll.floating);
        assert!(!scroll.foreground_color);
        assert_eq!(scroll.bar_width, 6.0);
        assert_eq!(scroll.bar_inner_margin, 0.0);
        assert_eq!(scroll.bar_outer_margin, 0.0);
        assert_eq!(scroll.handle_min_length, 24.0);

        let mut style = egui::Style::default();
        apply_scroll_visuals(&mut style);
        assert_eq!(style.visuals.extreme_bg_color, SCROLL_TRACK);
        assert_eq!(style.visuals.widgets.inactive.bg_fill, SCROLL_HANDLE);
        assert_eq!(style.visuals.widgets.hovered.bg_fill, SCROLL_HANDLE_HOVER);
        assert_eq!(style.visuals.widgets.active.bg_fill, SCROLL_HANDLE_HOVER);
        for widgets in [
            &style.visuals.widgets.noninteractive,
            &style.visuals.widgets.inactive,
            &style.visuals.widgets.hovered,
            &style.visuals.widgets.active,
        ] {
            assert_eq!(widgets.corner_radius, egui::CornerRadius::ZERO);
        }
    }

    #[test]
    fn both_axes_paint_the_shared_scroll_style() {
        fn collect_fill_rects(shape: &egui::Shape, fill: egui::Color32, out: &mut Vec<egui::Rect>) {
            match shape {
                egui::Shape::Rect(rect) if rect.fill == fill => out.push(rect.rect),
                egui::Shape::Vec(shapes) => {
                    for shape in shapes {
                        collect_fill_rects(shape, fill, out);
                    }
                }
                _ => {}
            }
        }

        let ctx = egui::Context::default();
        install(&ctx);
        let mut last = None;
        for _ in 0..4 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(160.0, 160.0),
                )),
                ..Default::default()
            };
            last = Some(ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    scroll_area(ui, egui::ScrollArea::both(), |ui| {
                        ui.allocate_space(egui::vec2(500.0, 500.0));
                    });
                });
            }));
        }
        let output = last.expect("rendered frame");
        let mut handles = Vec::new();
        let mut tracks = Vec::new();
        for clipped in &output.shapes {
            collect_fill_rects(&clipped.shape, SCROLL_HANDLE, &mut handles);
            collect_fill_rects(&clipped.shape, SCROLL_TRACK, &mut tracks);
        }
        assert!(
            handles.len() >= 2,
            "both axes must draw a shared handle: {handles:?}"
        );
        assert!(
            tracks.len() >= 2,
            "both axes must draw a shared track: {tracks:?}"
        );
        assert!(
            handles
                .iter()
                .any(|rect| (rect.width() - SCROLL_WIDTH).abs() < 0.1),
            "a vertical six-pixel handle must exist: {handles:?}"
        );
        assert!(
            handles
                .iter()
                .any(|rect| (rect.height() - SCROLL_WIDTH).abs() < 0.1),
            "a horizontal six-pixel handle must exist: {handles:?}"
        );
    }
}
