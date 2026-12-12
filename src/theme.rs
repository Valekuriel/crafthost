//! One flat, warm-dark visual language for the whole app.
//!
//! The colours and sizes here are the only style source. Screens use these
//! constants and the small shared widgets below instead of local colour values.

use egui::{Color32, FontFamily, FontId, Stroke, TextStyle};

/// Sidebar and title bar. Warm near-black.
pub const SIDEBAR: Color32 = Color32::from_rgb(28, 27, 25);
/// Main page and dialog surface.
pub const BG: Color32 = Color32::from_rgb(32, 31, 29);
/// Section surface. One step above the page, still flat.
pub const PANEL: Color32 = Color32::from_rgb(37, 35, 32);
/// A quiet row or control surface.
pub const CARD: Color32 = Color32::from_rgb(41, 39, 35);
pub const CARD_HOVER: Color32 = Color32::from_rgb(48, 45, 40);
pub const CARD_SELECTED: Color32 = Color32::from_rgb(55, 47, 33);
/// Input and console surface.
pub const INPUT: Color32 = Color32::from_rgb(24, 23, 21);
/// Quiet borders. These replace boxes and shadows.
pub const LINE: Color32 = Color32::from_rgb(57, 53, 46);
pub const LINE_STRONG: Color32 = Color32::from_rgb(82, 73, 58);
pub const TEXT: Color32 = Color32::from_rgb(231, 225, 214);
pub const TEXT_STRONG: Color32 = Color32::from_rgb(245, 239, 228);
pub const MUTED: Color32 = Color32::from_rgb(160, 151, 136);
pub const LABEL_MUTED: Color32 = Color32::from_rgb(186, 174, 154);
pub const ACCENT: Color32 = Color32::from_rgb(217, 164, 65);
pub const ACCENT_HOVER: Color32 = Color32::from_rgb(232, 181, 83);
pub const ACCENT_DIM: Color32 = Color32::from_rgb(59, 48, 30);
pub const ON_ACCENT: Color32 = Color32::from_rgb(24, 21, 16);
pub const AMBER: Color32 = ACCENT;
pub const RESOURCE_AMBER: Color32 = ACCENT;
pub const RED: Color32 = Color32::from_rgb(207, 123, 104);
pub const RED_DIM: Color32 = Color32::from_rgb(58, 38, 34);
pub const BLUE: Color32 = Color32::from_rgb(154, 171, 173);
pub const SCROLL_TRACK: Color32 = BG;
pub const SCROLL_HANDLE: Color32 = Color32::from_rgb(82, 76, 65);
pub const SCROLL_HANDLE_HOVER: Color32 = ACCENT;
pub const SCROLL_WIDTH: f32 = 8.0;

/// The few sizes the dense layout uses. Keep new screens on this scale.
pub const CARD_MARGIN: i8 = SECTION_MARGIN;
pub const PAGE_MARGIN_X: i8 = 18;
pub const PAGE_MARGIN_Y: i8 = 14;
pub const SECTION_MARGIN: i8 = 12;
pub const ROW_HEIGHT: f32 = 30.0;
pub const COMPACT_ROW_HEIGHT: f32 = 26.0;
pub const BUTTON_HEIGHT: f32 = 26.0;
pub const TAB_HEIGHT: f32 = 30.0;
pub const TITLE_HEIGHT: f32 = 40.0;
pub const SIDEBAR_WIDTH: f32 = 238.0;
pub const ITEM_GAP: f32 = 6.0;
pub const GROUP_GAP: f32 = 12.0;

pub fn install(ctx: &egui::Context) {
    let mut style = (*ctx.style()).clone();

    style.text_styles = [
        (
            TextStyle::Heading,
            FontId::new(20.0, FontFamily::Proportional),
        ),
        (TextStyle::Body, FontId::new(13.0, FontFamily::Proportional)),
        (
            TextStyle::Small,
            FontId::new(10.5, FontFamily::Proportional),
        ),
        (
            TextStyle::Button,
            FontId::new(12.0, FontFamily::Proportional),
        ),
        (
            TextStyle::Monospace,
            FontId::new(11.5, FontFamily::Monospace),
        ),
    ]
    .into();

    let mut v = egui::Visuals::dark();
    v.panel_fill = BG;
    v.window_fill = PANEL;
    v.window_stroke = Stroke::new(1.0_f32, LINE_STRONG);
    v.window_corner_radius = egui::CornerRadius::ZERO;
    v.menu_corner_radius = egui::CornerRadius::ZERO;
    v.window_shadow = egui::epaint::Shadow::NONE;
    v.popup_shadow = egui::epaint::Shadow::NONE;
    v.extreme_bg_color = INPUT;
    v.faint_bg_color = SIDEBAR;
    v.override_text_color = Some(TEXT);
    v.selection.bg_fill = ACCENT_DIM;
    v.selection.stroke = Stroke::new(1.0_f32, ACCENT);
    v.hyperlink_color = ACCENT;
    v.warn_fg_color = AMBER;
    v.error_fg_color = RED;
    v.text_cursor.stroke = Stroke::new(1.0_f32, ACCENT);
    v.handle_shape = egui::style::HandleShape::Rect { aspect_ratio: 1.0 };
    v.striped = false;

    for w in [
        &mut v.widgets.noninteractive,
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
    ] {
        w.corner_radius = egui::CornerRadius::ZERO;
        w.expansion = 0.0;
    }
    v.widgets.noninteractive.bg_fill = PANEL;
    v.widgets.noninteractive.weak_bg_fill = PANEL;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, LINE);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT);
    v.widgets.inactive.bg_fill = CARD;
    v.widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
    v.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, LINE);
    v.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT);
    v.widgets.hovered.bg_fill = CARD_HOVER;
    v.widgets.hovered.weak_bg_fill = CARD_HOVER;
    v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, LINE_STRONG);
    v.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, TEXT_STRONG);
    v.widgets.active.bg_fill = ACCENT_DIM;
    v.widgets.active.weak_bg_fill = ACCENT_DIM;
    v.widgets.active.bg_stroke = Stroke::new(1.0_f32, ACCENT);
    v.widgets.active.fg_stroke = Stroke::new(1.0_f32, TEXT_STRONG);
    v.widgets.open.bg_fill = PANEL;
    v.widgets.open.weak_bg_fill = PANEL;
    v.widgets.open.bg_stroke = Stroke::new(1.0_f32, LINE_STRONG);

    style.visuals = v;
    style.spacing.item_spacing = egui::vec2(6.0, 5.0);
    style.spacing.button_padding = egui::vec2(9.0, 4.0);
    style.spacing.interact_size.y = COMPACT_ROW_HEIGHT;
    style.spacing.window_margin = egui::Margin::same(SECTION_MARGIN);
    style.spacing.menu_margin = egui::Margin::same(8);
    style.spacing.indent = 12.0;
    style.spacing.slider_width = 150.0;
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

/// A flat section surface. A hairline border is the only separation.
pub fn card() -> egui::Frame {
    egui::Frame::new()
        .fill(PANEL)
        .stroke(Stroke::new(1.0_f32, LINE))
        .corner_radius(egui::CornerRadius::ZERO)
        .inner_margin(egui::Margin::same(SECTION_MARGIN))
}

/// A recessed control well, used for tables, editors and stats.
pub fn inset() -> egui::Frame {
    egui::Frame::new()
        .fill(INPUT)
        .stroke(Stroke::new(1.0_f32, LINE))
        .corner_radius(egui::CornerRadius::ZERO)
        .inner_margin(egui::Margin::same(10))
}

pub fn field(ui: &mut egui::Ui, label: &str, hint: &str, value: &mut String) -> egui::Response {
    let label = ui.label(egui::RichText::new(label).size(10.5).color(MUTED));
    ui.add(
        egui::TextEdit::singleline(value)
            .hint_text(hint)
            .desired_width(f32::INFINITY)
            .margin(egui::Margin::symmetric(7, 5)),
    )
    .labelled_by(label.id)
}

/// A small rectangular state label. No pills.
pub fn chip(ui: &mut egui::Ui, text: &str, color: Color32) -> egui::Response {
    egui::Frame::new()
        .fill(color.gamma_multiply(0.12))
        .stroke(Stroke::new(1.0_f32, color.gamma_multiply(0.38)))
        .corner_radius(egui::CornerRadius::ZERO)
        .inner_margin(egui::Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).size(10.0).color(color).strong());
        })
        .response
}

pub fn primary_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    primary_button_enabled(ui, text, true)
}

pub fn primary_button_enabled(ui: &mut egui::Ui, text: &str, enabled: bool) -> egui::Response {
    ui.add_enabled(
        enabled,
        egui::Button::new(egui::RichText::new(text).color(ON_ACCENT).strong())
            .fill(ACCENT)
            .stroke(Stroke::new(1.0_f32, ACCENT))
            .corner_radius(egui::CornerRadius::ZERO)
            .min_size(egui::vec2(0.0, BUTTON_HEIGHT)),
    )
}

pub fn danger_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(
        egui::Button::new(egui::RichText::new(text).color(RED))
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::new(1.0_f32, RED.gamma_multiply(0.55)))
            .corner_radius(egui::CornerRadius::ZERO)
            .min_size(egui::vec2(0.0, BUTTON_HEIGHT)),
    )
}

pub fn ghost_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(
        egui::Button::new(egui::RichText::new(text).color(TEXT))
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::new(1.0_f32, LINE))
            .corner_radius(egui::CornerRadius::ZERO)
            .min_size(egui::vec2(0.0, BUTTON_HEIGHT)),
    )
}

/// A quiet text action with no box, for dense toolbars.
pub fn text_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(
        egui::Button::new(egui::RichText::new(text).size(11.0).color(TEXT))
            .frame(false)
            .min_size(egui::vec2(0.0, COMPACT_ROW_HEIGHT)),
    )
}

pub fn chip_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(
        egui::Button::new(egui::RichText::new(text).size(10.0).color(MUTED))
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::new(1.0_f32, LINE))
            .corner_radius(egui::CornerRadius::ZERO)
            .min_size(egui::vec2(0.0, 20.0)),
    )
}

/// Slider rail and handle in amber. The generic egui style uses the same
/// colour for both, which makes a lone square read as a checkbox.
pub fn slider_scope<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    ui.scope(|ui| {
        let visuals = &mut ui.style_mut().visuals;
        visuals.slider_trailing_fill = true;
        visuals.widgets.inactive.bg_fill = ACCENT_DIM;
        visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, ACCENT);
        visuals.widgets.hovered.bg_fill = ACCENT_DIM;
        visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, ACCENT_HOVER);
        visuals.widgets.active.bg_fill = ACCENT_DIM;
        visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, ACCENT_HOVER);
        add(ui)
    })
    .inner
}

pub fn section_title(ui: &mut egui::Ui, text: &str, note: &str) {
    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new(text)
                .size(10.0)
                .strong()
                .color(LABEL_MUTED),
        );
        if !note.is_empty() {
            ui.label(egui::RichText::new(note).size(10.0).color(MUTED));
        }
    });
    ui.add_space(2.0);
}

pub fn heading(ui: &mut egui::Ui, text: &str) {
    ui.label(
        egui::RichText::new(text)
            .size(20.0)
            .strong()
            .color(TEXT_STRONG),
    );
}

pub fn separator(ui: &mut egui::Ui) {
    let rect = ui.available_rect_before_wrap();
    let y = rect.top() + ui.spacing().item_spacing.y * 0.5;
    ui.painter()
        .hline(rect.x_range(), y, Stroke::new(1.0_f32, LINE));
    ui.add_space(ui.spacing().item_spacing.y);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_is_warm_flat_and_sharp() {
        assert_eq!(SIDEBAR, Color32::from_rgb(28, 27, 25));
        assert_eq!(BG, Color32::from_rgb(32, 31, 29));
        assert_eq!(ACCENT, Color32::from_rgb(217, 164, 65));
        assert_eq!(AMBER, ACCENT);
        assert_eq!(card().corner_radius, egui::CornerRadius::ZERO);
        assert_eq!(inset().corner_radius, egui::CornerRadius::ZERO);
    }

    #[test]
    fn installed_style_has_no_round_widgets_or_shadows() {
        let ctx = egui::Context::default();
        install(&ctx);
        let style = ctx.style();
        assert_eq!(style.visuals.window_corner_radius, egui::CornerRadius::ZERO);
        assert_eq!(style.visuals.menu_corner_radius, egui::CornerRadius::ZERO);
        assert_eq!(style.visuals.window_shadow, egui::epaint::Shadow::NONE);
        assert_eq!(style.visuals.popup_shadow, egui::epaint::Shadow::NONE);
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
    fn scroll_style_is_square_and_quiet() {
        let scroll = scroll_style();
        assert!(!scroll.floating);
        assert!(!scroll.foreground_color);
        assert_eq!(scroll.bar_width, SCROLL_WIDTH);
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
        assert!(handles.len() >= 2);
        assert!(tracks.len() >= 2);
        assert!(handles
            .iter()
            .any(|rect| (rect.width() - SCROLL_WIDTH).abs() < 0.1));
        assert!(handles
            .iter()
            .any(|rect| (rect.height() - SCROLL_WIDTH).abs() < 0.1));
    }
}
