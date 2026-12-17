//! The app-owned window strip: brand, window controls, drag and resize edges.
//!
//! The native window is undecorated, so this module is the only place that
//! talks to the viewport about moving, minimizing, maximizing or closing. The
//! app header's server/Java widgets are rendered by the caller inside the same
//! strip, to the left of the window controls.

use egui::viewport::ResizeDirection;
use egui::{
    Align, CornerRadius, CursorIcon, Layout, PointerButton, Pos2, Rect, RichText, Sense, Stroke,
    StrokeKind, Ui, Vec2, ViewportCommand, WidgetInfo, WidgetType,
};

use crate::theme;

pub const HEIGHT: f32 = 44.0;
/// Every title-bar item is laid out inside this fixed row, so a taller label
/// or button cannot change the strip height or push the row off centre.
pub const ITEM_HEIGHT: f32 = 30.0;
/// One gap for every pair of title-bar items, left to right.
pub const ITEM_GAP: f32 = 6.0;
const SIDE_PADDING: i8 = 12;
const WINDOW_BUTTON_WIDTH: f32 = 40.0;
const RESIZE_EDGE: f32 = 5.0;
const SUBTITLE_MIN_WIDTH: f32 = 980.0;

pub fn show(ctx: &egui::Context, content: impl FnOnce(&mut Ui)) {
    show_with_action(ctx, |_| {}, content);
}

/// Same title bar with one quiet action after the brand on the left side. The
/// desktop app uses it for the persistent Hub entry, keeping the right-hand
/// settings/CLI/runtime row unchanged.
pub fn show_with_action(
    ctx: &egui::Context,
    action: impl FnOnce(&mut Ui),
    content: impl FnOnce(&mut Ui),
) {
    let maximized = ctx
        .input(|input| input.viewport().maximized)
        .unwrap_or(false);
    let mobile = theme::is_mobile(ctx);
    // Android draws edge-to-edge behind the status bar. The title bar owns the
    // safe top inset so its buttons are below the system icons and clickable.
    let safe_top = ctx
        .data(|data| data.get_temp::<f32>(egui::Id::new("ch-safe-top-points")))
        .unwrap_or(0.0);
    if !mobile {
        handle_resize_edges(ctx, maximized);
    }

    egui::TopBottomPanel::top("topbar")
        .exact_height(HEIGHT + safe_top)
        .show_separator_line(false)
        .frame(
            egui::Frame::new()
                .fill(theme::sidebar())
                .inner_margin(egui::Margin::symmetric(
                    if mobile { 8 } else { SIDE_PADDING },
                    0,
                )),
        )
        .show(ctx, |ui| {
            let rect = ui.max_rect();
            ui.painter().hline(
                rect.x_range(),
                rect.bottom() - 0.5,
                Stroke::new(1.0_f32, theme::line()),
            );
            // Leave the top few pixels to the resize edge. On a maximized
            // window there is no resize edge, so the whole strip can drag.
            let drag_rect = if maximized {
                rect
            } else {
                Rect::from_min_max(rect.min + Vec2::new(0.0, RESIZE_EDGE), rect.max)
            };
            let drag = if mobile {
                None
            } else {
                Some(ui.interact(
                    drag_rect,
                    ui.id().with("titlebar-drag"),
                    Sense::click_and_drag(),
                ))
            };

            let row_rect = Rect::from_min_size(
                Pos2::new(
                    rect.left(),
                    rect.top() + safe_top + (HEIGHT - ITEM_HEIGHT) / 2.0,
                ),
                Vec2::new(rect.width(), ITEM_HEIGHT),
            );
            let mut row = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(row_rect)
                    .layout(Layout::left_to_right(Align::Center)),
            );
            row.spacing_mut().item_spacing = Vec2::new(ITEM_GAP, 0.0);
            logo(&mut row);
            // The wordmark is the amber anchor of the row; primary text stays
            // cream elsewhere, so the accent does not spread into content.
            row.label(
                RichText::new(crate::window::BRAND)
                    .size(16.5)
                    .strong()
                    .color(theme::accent()),
            );
            // At the minimum window width the status toast and Java chip
            // need the room the subtitle would occupy.
            if row.available_width() >= SUBTITLE_MIN_WIDTH {
                row.label(
                    RichText::new("Minecraft server manager")
                        .size(10.5)
                        .color(theme::muted()),
                );
            }
            action(&mut row);

            row.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if !mobile {
                    window_controls(ui, maximized);
                }
                content(ui);
            });

            if let Some(drag) = drag {
                if drag.double_clicked() {
                    ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
                } else if drag.drag_started() {
                    // Windows treats a caption drag on a maximized window as
                    // restore-and-move; winit forwards that same message.
                    ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                }
            }
        });
}

fn logo(ui: &mut Ui) {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(20.0), Sense::hover());
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Image, true, "Crafthost logo"));
    paint_logo(ui, rect);
}

/// A flat server rack: three amber rails with a status square on each.
/// No enclosing box, so the mark cannot read as a checkbox.
pub(crate) fn paint_logo(ui: &Ui, rect: Rect) {
    let painter = ui.painter();
    let unit = rect.height() / 20.0;
    for row in 0..3 {
        let y = rect.top() + (4.0 + row as f32 * 5.5) * unit;
        painter.rect_filled(
            Rect::from_min_size(
                egui::pos2(rect.left() + 2.0 * unit, y - 2.0 * unit),
                Vec2::splat(2.0 * unit),
            ),
            0,
            theme::accent(),
        );
        painter.rect_filled(
            Rect::from_min_size(
                egui::pos2(rect.left() + 6.0 * unit, y - 0.75 * unit),
                egui::vec2(12.0 * unit, 1.5 * unit),
            ),
            0,
            theme::accent().gamma_multiply(0.72),
        );
    }
}

#[derive(Clone, Copy)]
enum Control {
    Minimize,
    Maximize,
    Restore,
    Close,
}

fn window_controls(ui: &mut Ui, maximized: bool) {
    if control(ui, Control::Close, "Close window").clicked() {
        ui.ctx().send_viewport_cmd(ViewportCommand::Close);
    }
    let (kind, label) = if maximized {
        (Control::Restore, "Restore window")
    } else {
        (Control::Maximize, "Maximize window")
    };
    if control(ui, kind, label).clicked() {
        ui.ctx()
            .send_viewport_cmd(ViewportCommand::Maximized(!maximized));
    }
    if control(ui, Control::Minimize, "Minimize window").clicked() {
        ui.ctx().send_viewport_cmd(ViewportCommand::Minimized(true));
    }
}

fn control(ui: &mut Ui, kind: Control, label: &str) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(WINDOW_BUTTON_WIDTH, ITEM_HEIGHT), Sense::click());
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, label));

    let hovered = response.hovered();
    let pressed = response.is_pointer_button_down_on();
    let close = matches!(kind, Control::Close);
    let icon_color = if close && (hovered || pressed) {
        theme::red()
    } else if hovered {
        theme::text_strong()
    } else {
        theme::muted()
    };

    let painter = ui.painter();
    let background = if pressed {
        theme::accent_dim()
    } else if hovered {
        theme::card_hover()
    } else {
        theme::sidebar()
    };
    painter.rect_filled(rect, CornerRadius::ZERO, background);
    let center = rect.center();
    let stroke = Stroke::new(1.5_f32, icon_color);
    match kind {
        Control::Minimize => {
            painter.line_segment(
                [
                    Pos2::new(center.x - 5.0, center.y + 1.0),
                    Pos2::new(center.x + 5.0, center.y + 1.0),
                ],
                stroke,
            );
        }
        Control::Maximize => {
            painter.rect_stroke(
                Rect::from_center_size(center, Vec2::splat(10.0)),
                CornerRadius::ZERO,
                stroke,
                StrokeKind::Inside,
            );
        }
        Control::Restore => {
            painter.rect_stroke(
                Rect::from_center_size(center + Vec2::new(2.0, -2.0), Vec2::splat(8.0)),
                CornerRadius::ZERO,
                stroke,
                StrokeKind::Inside,
            );
            painter.rect_stroke(
                Rect::from_center_size(center + Vec2::new(-2.0, 2.0), Vec2::splat(8.0)),
                CornerRadius::ZERO,
                stroke,
                StrokeKind::Inside,
            );
        }
        Control::Close => {
            painter.line_segment(
                [
                    Pos2::new(center.x - 4.5, center.y - 4.5),
                    Pos2::new(center.x + 4.5, center.y + 4.5),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    Pos2::new(center.x + 4.5, center.y - 4.5),
                    Pos2::new(center.x - 4.5, center.y + 4.5),
                ],
                stroke,
            );
        }
    }

    response.on_hover_text(label)
}

fn handle_resize_edges(ctx: &egui::Context, maximized: bool) {
    if maximized {
        return;
    }
    let Some(pointer) = ctx.input(|input| input.pointer.hover_pos()) else {
        return;
    };
    let Some(direction) = resize_direction(ctx.screen_rect(), pointer, RESIZE_EDGE) else {
        return;
    };
    ctx.set_cursor_icon(resize_cursor(direction));
    if ctx.input(|input| input.pointer.button_pressed(PointerButton::Primary)) {
        ctx.send_viewport_cmd(ViewportCommand::BeginResize(direction));
    }
}

fn resize_direction(rect: Rect, pointer: Pos2, edge: f32) -> Option<ResizeDirection> {
    if !rect.contains(pointer) {
        return None;
    }
    let left = pointer.x - rect.left() <= edge;
    let right = rect.right() - pointer.x <= edge;
    let top = pointer.y - rect.top() <= edge;
    let bottom = rect.bottom() - pointer.y <= edge;
    match (left, right, top, bottom) {
        (true, _, true, _) => Some(ResizeDirection::NorthWest),
        (_, true, true, _) => Some(ResizeDirection::NorthEast),
        (true, _, _, true) => Some(ResizeDirection::SouthWest),
        (_, true, _, true) => Some(ResizeDirection::SouthEast),
        (true, _, _, _) => Some(ResizeDirection::West),
        (_, true, _, _) => Some(ResizeDirection::East),
        (_, _, true, _) => Some(ResizeDirection::North),
        (_, _, _, true) => Some(ResizeDirection::South),
        _ => None,
    }
}

fn resize_cursor(direction: ResizeDirection) -> CursorIcon {
    match direction {
        ResizeDirection::North | ResizeDirection::South => CursorIcon::ResizeVertical,
        ResizeDirection::East | ResizeDirection::West => CursorIcon::ResizeHorizontal,
        ResizeDirection::NorthEast | ResizeDirection::SouthWest => CursorIcon::ResizeNeSw,
        ResizeDirection::NorthWest | ResizeDirection::SouthEast => CursorIcon::ResizeNwSe,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resize_edges_only_claim_the_border_and_corners() {
        let rect = Rect::from_min_size(Pos2::new(10.0, 20.0), Vec2::new(800.0, 600.0));
        assert_eq!(
            resize_direction(rect, Pos2::new(10.0, 20.0), RESIZE_EDGE),
            Some(ResizeDirection::NorthWest)
        );
        assert_eq!(
            resize_direction(rect, Pos2::new(810.0, 20.0), RESIZE_EDGE),
            Some(ResizeDirection::NorthEast)
        );
        assert_eq!(
            resize_direction(rect, Pos2::new(10.0, 620.0), RESIZE_EDGE),
            Some(ResizeDirection::SouthWest)
        );
        assert_eq!(
            resize_direction(rect, Pos2::new(810.0, 620.0), RESIZE_EDGE),
            Some(ResizeDirection::SouthEast)
        );
        assert_eq!(
            resize_direction(rect, Pos2::new(400.0, 20.0), RESIZE_EDGE),
            Some(ResizeDirection::North)
        );
        assert_eq!(
            resize_direction(rect, Pos2::new(400.0, 620.0), RESIZE_EDGE),
            Some(ResizeDirection::South)
        );
        assert_eq!(
            resize_direction(rect, Pos2::new(10.0, 300.0), RESIZE_EDGE),
            Some(ResizeDirection::West)
        );
        assert_eq!(
            resize_direction(rect, Pos2::new(810.0, 300.0), RESIZE_EDGE),
            Some(ResizeDirection::East)
        );
        assert_eq!(
            resize_direction(rect, Pos2::new(400.0, 300.0), RESIZE_EDGE),
            None
        );
        assert_eq!(
            resize_direction(rect, Pos2::new(5.0, 300.0), RESIZE_EDGE),
            None
        );
    }
}
