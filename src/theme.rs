//! One flat, warm-dark visual language for the whole app.
//!
//! Every colour comes from the two small [`Palette`] tables below. Screens ask
//! [`accent`] and its siblings at paint time, so switching the scheme changes
//! only colours and never the layout. The same table feeds the terminal UI.

use std::cell::Cell;

use egui::{Color32, FontFamily, FontId, Stroke, TextStyle};
use serde::{Deserialize, Serialize};

/// A complete colour scheme. Keep this a plain table: no per-screen branches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Palette {
    /// Sidebar and title bar.
    pub sidebar: Color32,
    /// Main page and dialog surface.
    pub bg: Color32,
    /// Section surface. One step above the page, still flat.
    pub panel: Color32,
    /// A quiet row or control surface.
    pub card: Color32,
    pub card_hover: Color32,
    pub card_selected: Color32,
    /// Input and console surface.
    pub input: Color32,
    /// Quiet borders. These replace boxes and shadows.
    pub line: Color32,
    pub line_strong: Color32,
    pub text: Color32,
    pub text_strong: Color32,
    pub muted: Color32,
    pub label_muted: Color32,
    pub accent: Color32,
    pub accent_hover: Color32,
    pub accent_dim: Color32,
    pub on_accent: Color32,
    pub red: Color32,
    pub red_dim: Color32,
    pub blue: Color32,
    pub scroll_track: Color32,
    pub scroll_handle: Color32,
    pub scroll_handle_hover: Color32,
}

/// The default warm-dark scheme with the amber accent.
pub const AMBER: Palette = Palette {
    sidebar: Color32::from_rgb(28, 27, 25),
    bg: Color32::from_rgb(32, 31, 29),
    panel: Color32::from_rgb(37, 35, 32),
    card: Color32::from_rgb(41, 39, 35),
    card_hover: Color32::from_rgb(48, 45, 40),
    card_selected: Color32::from_rgb(55, 47, 33),
    input: Color32::from_rgb(24, 23, 21),
    line: Color32::from_rgb(57, 53, 46),
    line_strong: Color32::from_rgb(82, 73, 58),
    text: Color32::from_rgb(231, 225, 214),
    text_strong: Color32::from_rgb(245, 239, 228),
    muted: Color32::from_rgb(160, 151, 136),
    label_muted: Color32::from_rgb(186, 174, 154),
    accent: Color32::from_rgb(217, 164, 65),
    accent_hover: Color32::from_rgb(232, 181, 83),
    accent_dim: Color32::from_rgb(59, 48, 30),
    on_accent: Color32::from_rgb(24, 21, 16),
    red: Color32::from_rgb(207, 123, 104),
    red_dim: Color32::from_rgb(58, 38, 34),
    blue: Color32::from_rgb(154, 171, 173),
    scroll_track: Color32::from_rgb(32, 31, 29),
    scroll_handle: Color32::from_rgb(82, 76, 65),
    scroll_handle_hover: Color32::from_rgb(217, 164, 65),
};

/// The old neutral-dark scheme with the green accent. Same layout as Amber.
pub const CLASSIC: Palette = Palette {
    sidebar: Color32::from_rgb(13, 15, 18),
    bg: Color32::from_rgb(16, 18, 21),
    panel: Color32::from_rgb(22, 25, 29),
    card: Color32::from_rgb(30, 34, 39),
    card_hover: Color32::from_rgb(38, 43, 49),
    card_selected: Color32::from_rgb(36, 48, 38),
    input: Color32::from_rgb(12, 14, 16),
    line: Color32::from_rgb(42, 48, 54),
    line_strong: Color32::from_rgb(59, 68, 76),
    text: Color32::from_rgb(216, 222, 228),
    text_strong: Color32::from_rgb(242, 245, 247),
    muted: Color32::from_rgb(127, 138, 147),
    label_muted: Color32::from_rgb(169, 179, 188),
    accent: Color32::from_rgb(104, 196, 92),
    accent_hover: Color32::from_rgb(125, 213, 111),
    accent_dim: Color32::from_rgb(45, 74, 44),
    on_accent: Color32::from_rgb(11, 18, 10),
    red: Color32::from_rgb(207, 123, 104),
    red_dim: Color32::from_rgb(58, 38, 34),
    blue: Color32::from_rgb(154, 171, 173),
    scroll_track: Color32::from_rgb(16, 18, 21),
    scroll_handle: Color32::from_rgb(74, 85, 94),
    scroll_handle_hover: Color32::from_rgb(104, 196, 92),
};

/// Forced winter scheme from 24 December 2026 through 5 January 2027: warm
/// dark grey surfaces with a frost-blue and ice-white accent. No amber.
pub const WINTER: Palette = Palette {
    sidebar: Color32::from_rgb(28, 27, 25),
    bg: Color32::from_rgb(35, 33, 32),
    panel: Color32::from_rgb(40, 39, 38),
    card: Color32::from_rgb(45, 44, 43),
    card_hover: Color32::from_rgb(53, 52, 51),
    card_selected: Color32::from_rgb(42, 55, 72),
    input: Color32::from_rgb(25, 24, 23),
    line: Color32::from_rgb(66, 70, 78),
    line_strong: Color32::from_rgb(92, 103, 118),
    text: Color32::from_rgb(226, 232, 238),
    text_strong: Color32::from_rgb(232, 242, 251),
    muted: Color32::from_rgb(154, 164, 174),
    label_muted: Color32::from_rgb(183, 193, 203),
    accent: Color32::from_rgb(159, 199, 232),
    accent_hover: Color32::from_rgb(185, 216, 242),
    accent_dim: Color32::from_rgb(47, 69, 90),
    on_accent: Color32::from_rgb(16, 24, 32),
    red: Color32::from_rgb(217, 139, 122),
    red_dim: Color32::from_rgb(61, 47, 44),
    blue: Color32::from_rgb(168, 198, 221),
    scroll_track: Color32::from_rgb(35, 33, 32),
    scroll_handle: Color32::from_rgb(98, 108, 120),
    scroll_handle_hover: Color32::from_rgb(159, 199, 232),
};

/// The persisted appearance choice. Amber is the default for old configs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ColorScheme {
    #[default]
    Amber,
    Classic,
    /// Forced seasonal winter look. Never offered in the settings picker; it
    /// is active only inside the winter window and is never saved to config.
    Winter,
}

impl ColorScheme {
    pub const ALL: [Self; 2] = [Self::Amber, Self::Classic];

    pub fn label(self) -> &'static str {
        match self {
            Self::Amber => "Amber",
            Self::Classic => "Classic",
            Self::Winter => "Winter",
        }
    }

    pub fn palette(self) -> &'static Palette {
        match self {
            Self::Amber => &AMBER,
            Self::Classic => &CLASSIC,
            Self::Winter => &WINTER,
        }
    }
}

thread_local! {
    static ACTIVE: Cell<ColorScheme> = const { Cell::new(ColorScheme::Amber) };
    static WINTER_OVERRIDE: Cell<Option<bool>> = const { Cell::new(None) };
}

/// First and last day of the forced winter theme, local time, inclusive.
pub const WINTER_FIRST: (i32, u32, u32) = (2026, 12, 24);
pub const WINTER_LAST: (i32, u32, u32) = (2027, 1, 5);

/// True on a calendar date inside the winter window.
pub fn winter_active_on(date: chrono::NaiveDate) -> bool {
    use chrono::NaiveDate;
    let (Some(first), Some(last)) = (
        NaiveDate::from_ymd_opt(WINTER_FIRST.0, WINTER_FIRST.1, WINTER_FIRST.2),
        NaiveDate::from_ymd_opt(WINTER_LAST.0, WINTER_LAST.1, WINTER_LAST.2),
    ) else {
        return false;
    };
    date >= first && date <= last
}

/// Test and preview seam: `Some(true)` forces the winter theme, `Some(false)`
/// disables it, `None` uses the real local date. Production never calls this.
pub fn set_winter_override(value: Option<bool>) {
    WINTER_OVERRIDE.with(|cell| cell.set(value));
}

/// True from 24 December 2026 through 5 January 2027 (inclusive, local time).
pub fn winter_active() -> bool {
    WINTER_OVERRIDE
        .with(Cell::get)
        .unwrap_or_else(|| winter_active_on(chrono::Local::now().date_naive()))
}

/// The scheme the app should show: Winter while the seasonal window is active,
/// otherwise the user's stored choice. A stored Winter value outside the window
/// falls back to Amber so the app never keeps the seasonal look by accident.
pub fn effective_scheme(configured: ColorScheme) -> ColorScheme {
    if winter_active() {
        ColorScheme::Winter
    } else if configured == ColorScheme::Winter {
        ColorScheme::Amber
    } else {
        configured
    }
}

/// True when the system asks for reduced motion or the device is low on
/// resources. The start-area snow stays off then; the theme itself stays.
pub fn reduced_motion() -> bool {
    if let Ok(value) = std::env::var("CRAFTHOST_REDUCE_MOTION") {
        let value = value.trim().to_ascii_lowercase();
        if matches!(value.as_str(), "1" | "true" | "yes" | "on") {
            return true;
        }
    }
    platform_reduced_motion()
}

#[cfg(windows)]
fn platform_reduced_motion() -> bool {
    // SPI_GETCLIENTAREAANIMATION: the Windows "Show animations" setting.
    const SPI_GETCLIENTAREAANIMATION: u32 = 0x1042;
    let mut animations_enabled: i32 = 1;
    let ok = unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            &mut animations_enabled as *mut i32 as *mut std::ffi::c_void,
            0,
        )
    };
    ok != 0 && animations_enabled == 0
}

#[cfg(target_os = "android")]
fn platform_reduced_motion() -> bool {
    crate::android::prefers_reduced_motion().unwrap_or(false)
}

#[cfg(not(any(windows, target_os = "android")))]
fn platform_reduced_motion() -> bool {
    false
}

/// The start-area snow runs only inside the winter window and only when the
/// system does not ask for reduced motion.
pub fn winter_snow_enabled() -> bool {
    winter_active() && !reduced_motion()
}

pub fn set_scheme(scheme: ColorScheme) {
    ACTIVE.with(|active| active.set(scheme));
}

pub fn scheme() -> ColorScheme {
    ACTIVE.with(Cell::get)
}

pub fn palette() -> &'static Palette {
    scheme().palette()
}

pub fn sidebar() -> Color32 {
    palette().sidebar
}
pub fn bg() -> Color32 {
    palette().bg
}
pub fn panel() -> Color32 {
    palette().panel
}
pub fn card_color() -> Color32 {
    palette().card
}
pub fn card_hover() -> Color32 {
    palette().card_hover
}
pub fn card_selected() -> Color32 {
    palette().card_selected
}
pub fn input() -> Color32 {
    palette().input
}
pub fn line() -> Color32 {
    palette().line
}
pub fn line_strong() -> Color32 {
    palette().line_strong
}
pub fn text() -> Color32 {
    palette().text
}
pub fn text_strong() -> Color32 {
    palette().text_strong
}
pub fn muted() -> Color32 {
    palette().muted
}
pub fn label_muted() -> Color32 {
    palette().label_muted
}
pub fn accent() -> Color32 {
    palette().accent
}
pub fn accent_hover() -> Color32 {
    palette().accent_hover
}
pub fn accent_dim() -> Color32 {
    palette().accent_dim
}
pub fn on_accent() -> Color32 {
    palette().on_accent
}
pub fn red() -> Color32 {
    palette().red
}
pub fn red_dim() -> Color32 {
    palette().red_dim
}
pub fn blue() -> Color32 {
    palette().blue
}
pub fn scroll_track() -> Color32 {
    palette().scroll_track
}
pub fn scroll_handle() -> Color32 {
    palette().scroll_handle
}
pub fn scroll_handle_hover() -> Color32 {
    palette().scroll_handle_hover
}

/// ANSI colours for the terminal UI, selected from the same scheme table.
#[derive(Clone, Copy)]
pub struct TuiPalette {
    pub accent: &'static str,
    pub accent_dim: &'static str,
    pub text: &'static str,
    pub strong: &'static str,
    pub muted: &'static str,
    pub red: &'static str,
    pub selected: &'static str,
}

const TUI_AMBER: TuiPalette = TuiPalette {
    accent: "\x1b[38;2;217;164;65m",
    accent_dim: "\x1b[38;2;160;125;55m",
    text: "\x1b[38;2;231;225;214m",
    strong: "\x1b[38;2;245;239;228m",
    muted: "\x1b[38;2;160;151;136m",
    red: "\x1b[38;2;207;123;104m",
    selected: "\x1b[48;2;55;47;33m",
};

const TUI_WINTER: TuiPalette = TuiPalette {
    accent: "\x1b[38;2;159;199;232m",
    accent_dim: "\x1b[38;2;47;69;90m",
    text: "\x1b[38;2;226;232;238m",
    strong: "\x1b[38;2;232;242;251m",
    muted: "\x1b[38;2;154;164;174m",
    red: "\x1b[38;2;217;139;122m",
    selected: "\x1b[48;2;42;55;72m",
};

const TUI_CLASSIC: TuiPalette = TuiPalette {
    accent: "\x1b[38;2;104;196;92m",
    accent_dim: "\x1b[38;2;45;74;44m",
    text: "\x1b[38;2;216;222;228m",
    strong: "\x1b[38;2;242;245;247m",
    muted: "\x1b[38;2;127;138;147m",
    red: "\x1b[38;2;207;123;104m",
    selected: "\x1b[48;2;45;74;44m",
};

pub fn tui() -> TuiPalette {
    match scheme() {
        ColorScheme::Amber => TUI_AMBER,
        ColorScheme::Classic => TUI_CLASSIC,
        ColorScheme::Winter => TUI_WINTER,
    }
}

/// The few sizes the dense layout uses. Keep new screens on this scale.
pub const CARD_MARGIN: i8 = SECTION_MARGIN;
pub const PAGE_MARGIN_X: i8 = 18;
pub const PAGE_MARGIN_Y: i8 = 14;
pub const SECTION_MARGIN: i8 = 12;
pub const ROW_HEIGHT: f32 = 30.0;
pub const COMPACT_ROW_HEIGHT: f32 = 26.0;
pub const BUTTON_HEIGHT: f32 = 26.0;
/// No mouse target may be smaller than this in either direction.
pub const MIN_HIT_SIZE: f32 = 24.0;
pub const TAB_HEIGHT: f32 = 30.0;
pub const TITLE_HEIGHT: f32 = 40.0;
pub const SIDEBAR_WIDTH: f32 = 238.0;
pub const ITEM_GAP: f32 = 6.0;
pub const GROUP_GAP: f32 = 12.0;

/// Narrow phone layout. The desktop window minimum is 1020 points; Android
/// phones report roughly 360 to 430 points.
pub fn is_mobile(ctx: &egui::Context) -> bool {
    ctx.screen_rect().width() < 760.0
}

/// Dialog width that never exceeds the visible screen.
pub fn dialog_width(ctx: &egui::Context, desired: f32) -> f32 {
    desired.min((ctx.screen_rect().width() - 24.0).max(240.0))
}

/// Content width inside a dialog, leaving room for the window frame.
pub fn dialog_content_width(ui: &egui::Ui, desired: f32) -> f32 {
    desired.min((ui.ctx().screen_rect().width() - 56.0).max(200.0))
}

pub fn install(ctx: &egui::Context) {
    let mut style = (*ctx.style()).clone();
    let colors = palette();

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
    v.panel_fill = colors.bg;
    v.window_fill = colors.panel;
    v.window_stroke = Stroke::new(1.0_f32, colors.line_strong);
    v.window_corner_radius = egui::CornerRadius::ZERO;
    v.menu_corner_radius = egui::CornerRadius::ZERO;
    v.window_shadow = egui::epaint::Shadow::NONE;
    v.popup_shadow = egui::epaint::Shadow::NONE;
    v.extreme_bg_color = colors.input;
    v.faint_bg_color = colors.sidebar;
    v.override_text_color = Some(colors.text);
    v.selection.bg_fill = colors.accent_dim;
    v.selection.stroke = Stroke::new(1.0_f32, colors.accent);
    v.hyperlink_color = colors.accent;
    v.warn_fg_color = colors.accent;
    v.error_fg_color = colors.red;
    v.text_cursor.stroke = Stroke::new(1.0_f32, colors.accent);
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
    v.widgets.noninteractive.bg_fill = colors.panel;
    v.widgets.noninteractive.weak_bg_fill = colors.panel;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, colors.line);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, colors.text);
    v.widgets.inactive.bg_fill = colors.card;
    v.widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
    v.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, colors.line);
    v.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, colors.text);
    v.widgets.hovered.bg_fill = colors.card_hover;
    v.widgets.hovered.weak_bg_fill = colors.card_hover;
    v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, colors.line_strong);
    v.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, colors.text_strong);
    v.widgets.active.bg_fill = colors.accent_dim;
    v.widgets.active.weak_bg_fill = colors.accent_dim;
    v.widgets.active.bg_stroke = Stroke::new(1.0_f32, colors.accent);
    v.widgets.active.fg_stroke = Stroke::new(1.0_f32, colors.text_strong);
    v.widgets.open.bg_fill = colors.panel;
    v.widgets.open.weak_bg_fill = colors.panel;
    v.widgets.open.bg_stroke = Stroke::new(1.0_f32, colors.line_strong);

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
    let colors = palette();
    style.spacing.scroll = scroll_style();
    style.visuals.extreme_bg_color = colors.scroll_track;
    for widgets in [
        &mut style.visuals.widgets.noninteractive,
        &mut style.visuals.widgets.inactive,
        &mut style.visuals.widgets.hovered,
        &mut style.visuals.widgets.active,
        &mut style.visuals.widgets.open,
    ] {
        widgets.corner_radius = egui::CornerRadius::ZERO;
    }
    style.visuals.widgets.inactive.bg_fill = colors.scroll_handle;
    style.visuals.widgets.hovered.bg_fill = colors.scroll_handle_hover;
    style.visuals.widgets.active.bg_fill = colors.scroll_handle_hover;
}

pub const SCROLL_WIDTH: f32 = 8.0;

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

/// Virtualized scroll area for long uniform rows such as console lines. Only
/// the rows inside the viewport are added to the layout.
pub fn scroll_area_rows<R>(
    ui: &mut egui::Ui,
    area: egui::ScrollArea,
    row_height: f32,
    total_rows: usize,
    add_contents: impl FnOnce(&mut egui::Ui, std::ops::Range<usize>) -> R,
) -> egui::scroll_area::ScrollAreaOutput<R> {
    let normal = (**ui.style()).clone();
    apply_scroll_visuals(ui.style_mut());
    let output = area.show_rows(ui, row_height, total_rows, |content, row_range| {
        *content.style_mut() = normal.clone();
        add_contents(content, row_range)
    });
    *ui.style_mut() = normal;
    output
}

/// Virtualized scroll area with variable-height content. Only the part of the
/// content that intersects the viewport is drawn; the content closure receives
/// the visible viewport in scroll coordinates and reserves the full height.
pub fn scroll_area_viewport<R>(
    ui: &mut egui::Ui,
    area: egui::ScrollArea,
    add_contents: impl FnOnce(&mut egui::Ui, egui::Rect) -> R,
) -> egui::scroll_area::ScrollAreaOutput<R> {
    let normal = (**ui.style()).clone();
    apply_scroll_visuals(ui.style_mut());
    let output = area.show_viewport(ui, |content, viewport| {
        *content.style_mut() = normal.clone();
        add_contents(content, viewport)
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
        .fill(panel())
        .stroke(Stroke::new(1.0_f32, line()))
        .corner_radius(egui::CornerRadius::ZERO)
        .inner_margin(egui::Margin::same(SECTION_MARGIN))
}

/// A recessed control well, used for tables, editors and stats.
pub fn inset() -> egui::Frame {
    egui::Frame::new()
        .fill(input())
        .stroke(Stroke::new(1.0_f32, line()))
        .corner_radius(egui::CornerRadius::ZERO)
        .inner_margin(egui::Margin::same(10))
}

pub fn field(ui: &mut egui::Ui, label: &str, hint: &str, value: &mut String) -> egui::Response {
    let label = ui.label(egui::RichText::new(label).size(10.5).color(muted()));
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
    let response = ui.add_enabled(
        enabled,
        egui::Button::new(egui::RichText::new(text).color(on_accent()).strong())
            .fill(accent())
            .stroke(Stroke::new(1.0_f32, accent()))
            .corner_radius(egui::CornerRadius::ZERO)
            .min_size(egui::vec2(0.0, BUTTON_HEIGHT)),
    );
    button_feedback(ui, &response);
    response
}

pub fn danger_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    let response = ui.add(
        egui::Button::new(egui::RichText::new(text).color(red()))
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::new(1.0_f32, red().gamma_multiply(0.55)))
            .corner_radius(egui::CornerRadius::ZERO)
            .min_size(egui::vec2(0.0, BUTTON_HEIGHT)),
    );
    button_feedback(ui, &response);
    response
}

pub fn ghost_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ghost_button_enabled(ui, text, true)
}

pub fn ghost_button_enabled(ui: &mut egui::Ui, text: &str, enabled: bool) -> egui::Response {
    let color = if enabled { palette().text } else { muted() };
    let response = ui.add_enabled(
        enabled,
        egui::Button::new(egui::RichText::new(text).color(color))
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::new(1.0_f32, line()))
            .corner_radius(egui::CornerRadius::ZERO)
            .min_size(egui::vec2(0.0, BUTTON_HEIGHT)),
    );
    button_feedback(ui, &response);
    response
}

/// A quiet text action with no box, for dense toolbars.
pub fn text_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    let response = ui.add(
        egui::Button::new(egui::RichText::new(text).size(11.0).color(palette().text))
            .frame(false)
            .min_size(egui::vec2(0.0, COMPACT_ROW_HEIGHT)),
    );
    button_feedback(ui, &response);
    response
}

pub fn chip_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    let response = ui.add(
        egui::Button::new(egui::RichText::new(text).size(10.0).color(muted()))
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::new(1.0_f32, line()))
            .corner_radius(egui::CornerRadius::ZERO)
            .min_size(egui::vec2(0.0, MIN_HIT_SIZE)),
    );
    button_feedback(ui, &response);
    response
}

/// Explicit fill/stroke values bypass egui's hover, focus and active widget
/// colours. Paint a translucent state layer over the finished button instead,
/// so the whole visible rectangle gives the same hover, focus and pressed
/// feedback.
fn button_feedback(ui: &egui::Ui, response: &egui::Response) {
    let pressed = response.is_pointer_button_down_on();
    let hovered = response.hovered();
    let focused = response.has_focus();
    let (color, alpha) = if pressed {
        (accent(), 70)
    } else if hovered {
        (text_strong(), 18)
    } else if focused {
        (accent(), 28)
    } else {
        (Color32::TRANSPARENT, 0)
    };
    let (stroke_color, width) = if pressed || focused {
        (accent(), 2.0_f32)
    } else if hovered {
        (accent(), 1.0)
    } else {
        (Color32::TRANSPARENT, 0.0_f32)
    };
    if alpha == 0 && width == 0.0 {
        return;
    }
    let painter = ui.painter();
    if alpha > 0 {
        let overlay = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha);
        painter.rect_filled(response.rect, egui::CornerRadius::ZERO, overlay);
    }
    if width > 0.0 {
        painter.rect_stroke(
            response.rect,
            egui::CornerRadius::ZERO,
            Stroke::new(width, stroke_color),
            egui::StrokeKind::Inside,
        );
    }
}

/// Slider rail and handle in the active accent. The generic egui style uses
/// the same colour for both, which makes a lone square read as a checkbox.
pub fn slider_scope<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    ui.scope(|ui| {
        let visuals = &mut ui.style_mut().visuals;
        visuals.slider_trailing_fill = true;
        visuals.widgets.inactive.bg_fill = accent_dim();
        visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, accent());
        visuals.widgets.hovered.bg_fill = accent_dim();
        visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, accent_hover());
        visuals.widgets.active.bg_fill = accent_dim();
        visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, accent_hover());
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
                .color(label_muted()),
        );
        if !note.is_empty() {
            ui.label(egui::RichText::new(note).size(10.0).color(muted()));
        }
    });
    ui.add_space(2.0);
}

pub fn heading(ui: &mut egui::Ui, text: &str) {
    ui.label(
        egui::RichText::new(text)
            .size(20.0)
            .strong()
            .color(text_strong()),
    );
}

pub fn separator(ui: &mut egui::Ui) {
    let rect = ui.available_rect_before_wrap();
    let y = rect.top() + ui.spacing().item_spacing.y * 0.5;
    ui.painter()
        .hline(rect.x_range(), y, Stroke::new(1.0_f32, line()));
    ui.add_space(ui.spacing().item_spacing.y);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};

    #[test]
    fn palette_is_flat_sharp_and_has_two_real_schemes() {
        assert_eq!(AMBER.sidebar, Color32::from_rgb(28, 27, 25));
        assert_eq!(AMBER.accent, Color32::from_rgb(217, 164, 65));
        assert_eq!(CLASSIC.accent, Color32::from_rgb(104, 196, 92));
        assert_eq!(CLASSIC.bg, Color32::from_rgb(16, 18, 21));
        assert_ne!(AMBER.accent, CLASSIC.accent);
        assert_eq!(card().corner_radius, egui::CornerRadius::ZERO);
        assert_eq!(inset().corner_radius, egui::CornerRadius::ZERO);
    }

    #[test]
    fn switching_scheme_changes_colours_but_not_sizes() {
        set_scheme(ColorScheme::Amber);
        let amber = accent();
        let row = ROW_HEIGHT;
        set_scheme(ColorScheme::Classic);
        assert_eq!(scheme(), ColorScheme::Classic);
        assert_eq!(accent(), CLASSIC.accent);
        assert_ne!(accent(), amber);
        assert_eq!(ROW_HEIGHT, row);
        assert_eq!(tui().accent, TUI_CLASSIC.accent);
        set_scheme(ColorScheme::Amber);
        assert_eq!(accent(), AMBER.accent);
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
    fn every_source_character_has_a_bundled_glyph() {
        fn source_files(dir: &Path, out: &mut Vec<PathBuf>) {
            for entry in std::fs::read_dir(dir).expect("src is readable") {
                let path = entry.expect("source entry").path();
                if path.is_dir() {
                    source_files(&path, out);
                } else if path.extension().is_some_and(|ext| ext == "rs") {
                    out.push(path);
                }
            }
        }

        let ctx = egui::Context::default();
        install(&ctx);
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.label("glyph probe");
            });
        });

        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        source_files(&root, &mut files);
        let mut found = BTreeSet::new();
        for path in files {
            let text = std::fs::read_to_string(&path).expect("source is UTF-8");
            for ch in text.chars().filter(|ch| !ch.is_ascii()) {
                found.insert((path.clone(), ch));
            }
        }
        let font = FontId::proportional(13.0);
        for (path, ch) in found {
            assert!(
                ctx.fonts(|fonts| fonts.has_glyph(&font, ch)),
                "{} contains {ch:?}, which the bundled font cannot draw",
                path.display()
            );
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
        let colors = palette();
        assert_eq!(style.visuals.extreme_bg_color, colors.scroll_track);
        assert_eq!(style.visuals.widgets.inactive.bg_fill, colors.scroll_handle);
        assert_eq!(
            style.visuals.widgets.hovered.bg_fill,
            colors.scroll_handle_hover
        );
        assert_eq!(
            style.visuals.widgets.active.bg_fill,
            colors.scroll_handle_hover
        );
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
        let colors = palette();
        for clipped in &output.shapes {
            collect_fill_rects(&clipped.shape, colors.scroll_handle, &mut handles);
            collect_fill_rects(&clipped.shape, colors.scroll_track, &mut tracks);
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
    #[test]
    fn winter_window_covers_24_december_through_5_january_only() {
        use chrono::NaiveDate;
        let day = |y, m, d| NaiveDate::from_ymd_opt(y, m, d).unwrap();
        assert!(!winter_active_on(day(2026, 12, 23)));
        assert!(winter_active_on(day(2026, 12, 24)));
        assert!(winter_active_on(day(2026, 12, 31)));
        assert!(winter_active_on(day(2027, 1, 1)));
        assert!(winter_active_on(day(2027, 1, 5)));
        assert!(!winter_active_on(day(2027, 1, 6)));
        assert!(!winter_active_on(day(2027, 12, 24)));
    }

    #[test]
    fn winter_palette_is_frost_blue_without_amber() {
        assert_eq!(WINTER.accent, Color32::from_rgb(159, 199, 232));
        assert_eq!(WINTER.text_strong, Color32::from_rgb(232, 242, 251));
        let amber = AMBER.accent;
        for colour in [
            WINTER.sidebar,
            WINTER.bg,
            WINTER.panel,
            WINTER.card,
            WINTER.card_hover,
            WINTER.card_selected,
            WINTER.input,
            WINTER.line,
            WINTER.line_strong,
            WINTER.text,
            WINTER.text_strong,
            WINTER.muted,
            WINTER.label_muted,
            WINTER.accent,
            WINTER.accent_hover,
            WINTER.accent_dim,
            WINTER.on_accent,
            WINTER.red,
            WINTER.red_dim,
            WINTER.blue,
            WINTER.scroll_track,
            WINTER.scroll_handle,
            WINTER.scroll_handle_hover,
        ] {
            assert_ne!(colour, amber);
            assert_ne!(colour, AMBER.accent_hover);
            assert_ne!(colour, AMBER.scroll_handle_hover);
            assert_ne!(colour, AMBER.accent_dim);
        }
    }

    #[test]
    fn effective_scheme_forces_winter_and_returns_to_the_saved_choice() {
        set_winter_override(Some(true));
        assert_eq!(effective_scheme(ColorScheme::Amber), ColorScheme::Winter);
        assert_eq!(effective_scheme(ColorScheme::Classic), ColorScheme::Winter);
        set_winter_override(Some(false));
        assert_eq!(effective_scheme(ColorScheme::Amber), ColorScheme::Amber);
        assert_eq!(effective_scheme(ColorScheme::Classic), ColorScheme::Classic);
        assert_eq!(effective_scheme(ColorScheme::Winter), ColorScheme::Amber);
        set_winter_override(None);
    }

    #[test]
    fn winter_palette_meets_text_contrast() {
        fn luminance(colour: Color32) -> f64 {
            let channel = |value: u8| {
                let value = value as f64 / 255.0;
                if value <= 0.04045 {
                    value / 12.92
                } else {
                    ((value + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * channel(colour.r())
                + 0.7152 * channel(colour.g())
                + 0.0722 * channel(colour.b())
        }
        fn contrast(a: Color32, b: Color32) -> f64 {
            let (la, lb) = (luminance(a), luminance(b));
            (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
        }
        for surface in [WINTER.bg, WINTER.panel, WINTER.card] {
            for text in [
                WINTER.text,
                WINTER.text_strong,
                WINTER.muted,
                WINTER.label_muted,
                WINTER.accent,
            ] {
                assert!(
                    contrast(text, surface) >= 4.5,
                    "contrast {text:?} on {surface:?}"
                );
            }
        }
        assert!(contrast(WINTER.on_accent, WINTER.accent) >= 4.5);
        assert!(contrast(WINTER.text, WINTER.accent_dim) >= 4.5);
        assert!(contrast(WINTER.text, WINTER.card_selected) >= 4.5);
    }
}
