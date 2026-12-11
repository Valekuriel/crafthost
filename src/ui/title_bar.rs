//! The app-owned window strip: brand, window controls, drag and resize edges.
//!
//! The native window is undecorated, so this module is the only place that
//! talks to the viewport about moving, minimizing, maximizing or closing. The
//! app header's server/Java widgets are rendered by the caller inside the same
//! strip, to the left of the window controls.

use egui::viewport::ResizeDirection;
use egui::{
    Align, Color32, CornerRadius, CursorIcon, Layout, PointerButton, Pos2, Rect, RichText, Sense,
    Stroke, StrokeKind, Ui, Vec2, ViewportCommand, WidgetInfo, WidgetType,
};

use crate::theme;

pub const HEIGHT: f32 = 58.0;
/// Every title-bar item is laid out inside this fixed row, so a taller label
/// or button cannot change the strip height or push the row off centre.
pub const ITEM_HEIGHT: f32 = 34.0;
/// One gap for every pair of title-bar items, left to right.
pub const ITEM_GAP: f32 = 8.0;
const SIDE_PADDING: i8 = 18;
const WINDOW_BUTTON_WIDTH: f32 = 46.0;
const RESIZE_EDGE: f32 = 5.0;
const SUBTITLE_MIN_WIDTH: f32 = 1080.0;

pub fn show(ctx: &egui::Context, content: impl FnOnce(&mut Ui)) {
    let maximized = ctx
        .input(|input| input.viewport().maximized)
        .unwrap_or(false);
    handle_resize_edges(ctx, maximized);

    egui::TopBottomPanel::top("topbar")
        .exact_height(HEIGHT)
        .frame(
            egui::Frame::new()
                .fill(theme::PANEL)
                .inner_margin(egui::Margin::symmetric(SIDE_PADDING, 0)),
        )
        .show(ctx, |ui| {
            let rect = ui.max_rect();
            // Leave the top few pixels to the resize edge. On a maximized
            // window there is no resize edge, so the whole strip can drag.
            let drag_rect = if maximized {
                rect
            } else {
                Rect::from_min_max(rect.min + Vec2::new(0.0, RESIZE_EDGE), rect.max)
            };
            let drag = ui.interact(
                drag_rect,
                ui.id().with("titlebar-drag"),
                Sense::click_and_drag(),
            );

            let row_rect = Rect::from_min_size(
                Pos2::new(rect.left(), rect.top() + (HEIGHT - ITEM_HEIGHT) / 2.0),
                Vec2::new(rect.width(), ITEM_HEIGHT),
            );
            let mut row = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(row_rect)
                    .layout(Layout::left_to_right(Align::Center)),
            );
            row.spacing_mut().item_spacing = Vec2::new(ITEM_GAP, 0.0);
            logo(&mut row);
            row.label(
                RichText::new(crate::window::BRAND)
                    .size(19.0)
                    .strong()
                    .color(theme::ACCENT),
            );
            // At the minimum window width the status toast and Java chip
            // need the room the subtitle would occupy.
            if row.available_width() >= SUBTITLE_MIN_WIDTH {
                row.label(
                    RichText::new("Minecraft server manager")
                        .size(12.0)
                        .color(theme::MUTED),
                );
            }

            row.with_layout(Layout::right_to_left(Align::Center), |ui| {
                window_controls(ui, maximized);
                content(ui);
            });

            if drag.double_clicked() {
                ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
            } else if drag.drag_started() {
                // Windows treats a caption drag on a maximized window as
                // restore-and-move; winit forwards that same message.
                ctx.send_viewport_cmd(ViewportCommand::StartDrag);
            }
        });
}

fn logo(ui: &mut Ui) {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(24.0), Sense::hover());
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Image, true, "Crafthost logo"));
    paint_logo(ui, rect);
}

/// Draws the branded mark into an existing rectangle. The empty state uses it
/// inside a rounded tile without allocating a second row.
pub(crate) fn paint_logo(ui: &Ui, rect: Rect) {
    let texture = logo_texture(ui.ctx());
    ui.painter().image(
        texture.id(),
        rect,
        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
        Color32::WHITE,
    );
}

/// The title-bar mark is the same embedded PNG as the window icon. Keeping the
/// texture in context memory means the 256px image is decoded and uploaded once.
fn logo_texture(ctx: &egui::Context) -> egui::TextureHandle {
    let id = egui::Id::new("crafthost-title-logo");
    if let Some(texture) = ctx.data(|data| data.get_temp::<egui::TextureHandle>(id)) {
        return texture;
    }
    let icon = crate::window::icon();
    let image = egui::ColorImage::from_rgba_unmultiplied(
        [icon.width as usize, icon.height as usize],
        &icon.rgba,
    );
    let texture = ctx.load_texture("crafthost-title-logo", image, egui::TextureOptions::LINEAR);
    ctx.data_mut(|data| data.insert_temp(id, texture.clone()));
    texture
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
    let close = matches!(kind, Control::Close);
    let fill = if close && hovered {
        theme::RED
    } else if hovered {
        theme::CARD_HOVER
    } else {
        Color32::TRANSPARENT
    };
    let icon_color = if close && hovered {
        Color32::WHITE
    } else if hovered {
        theme::TEXT
    } else {
        theme::MUTED
    };

    let painter = ui.painter();
    if fill != Color32::TRANSPARENT {
        painter.rect_filled(
            rect.shrink2(Vec2::new(2.0, 3.0)),
            CornerRadius::same(5),
            fill,
        );
    }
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
                CornerRadius::same(1),
                stroke,
                StrokeKind::Inside,
            );
        }
        Control::Restore => {
            painter.rect_stroke(
                Rect::from_center_size(center + Vec2::new(2.0, -2.0), Vec2::splat(8.0)),
                CornerRadius::same(1),
                stroke,
                StrokeKind::Inside,
            );
            painter.rect_stroke(
                Rect::from_center_size(center + Vec2::new(-2.0, 2.0), Vec2::splat(8.0)),
                CornerRadius::same(1),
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
