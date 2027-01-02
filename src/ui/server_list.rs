//! Server library overview. Every server is a large card with a hero banner,
//! status badge, loader/version/port tags, stats and its actions.

use std::sync::OnceLock;

use egui::{Align, Color32, FontId, Layout, RichText, Sense, Stroke, Vec2, WidgetInfo, WidgetType};

use crate::app::{format_duration, App};
use crate::minecraft::{JavaInstall, Properties};
use crate::model::ServerConfig;
use crate::runtime::Status;
use crate::theme;

enum ListAction {
    Open,
    Start,
    Stop,
}

const CARD_GAP: f32 = 14.0;
const HERO_HEIGHT: f32 = 150.0;
const HEADER_HEIGHT: f32 = 88.0;
const SUMMARY_MAX_WIDTH: f32 = 580.0;
const TWO_COLUMN_MIN_WIDTH: f32 = 900.0;
const HERO_BYTES: &[u8] = include_bytes!("../../assets/server-hero.jpg");

fn hero_source() -> Option<&'static image::RgbaImage> {
    static SOURCE: OnceLock<Option<image::RgbaImage>> = OnceLock::new();
    SOURCE
        .get_or_init(|| {
            image::load_from_memory(HERO_BYTES)
                .ok()
                .map(|image| image.to_rgba8())
        })
        .as_ref()
}

fn hero_image(offline: bool) -> Option<&'static egui::ColorImage> {
    static ONLINE: OnceLock<Option<egui::ColorImage>> = OnceLock::new();
    static OFFLINE: OnceLock<Option<egui::ColorImage>> = OnceLock::new();
    if offline {
        OFFLINE
            .get_or_init(|| {
                let source = hero_source()?;
                let (width, height) = source.dimensions();
                let mut pixels = Vec::with_capacity((width * height) as usize);
                for pixel in source.pixels() {
                    let [red, green, blue, alpha] = pixel.0;
                    let luminance =
                        (0.2126 * red as f32 + 0.7152 * green as f32 + 0.0722 * blue as f32) * 0.58;
                    let value = luminance.round().clamp(0.0, 255.0) as u8;
                    pixels.push(Color32::from_rgba_unmultiplied(value, value, value, alpha));
                }
                Some(egui::ColorImage {
                    size: [width as usize, height as usize],
                    pixels,
                })
            })
            .as_ref()
    } else {
        ONLINE
            .get_or_init(|| {
                let source = hero_source()?;
                let (width, height) = source.dimensions();
                Some(egui::ColorImage::from_rgba_unmultiplied(
                    [width as usize, height as usize],
                    source.as_raw(),
                ))
            })
            .as_ref()
    }
}

fn hero_texture(ctx: &egui::Context, offline: bool) -> Option<egui::TextureHandle> {
    let id = egui::Id::new(("crafthost-server-hero", offline));
    if let Some(texture) = ctx.data(|data| data.get_temp::<egui::TextureHandle>(id)) {
        return Some(texture);
    }
    let image = hero_image(offline)?.clone();
    let name = if offline {
        "crafthost-server-hero-offline"
    } else {
        "crafthost-server-hero-online"
    };
    let texture = ctx.load_texture(name, image, egui::TextureOptions::LINEAR);
    ctx.data_mut(|data| data.insert_temp(id, texture.clone()));
    Some(texture)
}

fn with_alpha(color: Color32, alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha)
}

fn paint_vertical_gradient(
    painter: &egui::Painter,
    rect: egui::Rect,
    top: Color32,
    bottom: Color32,
) {
    if rect.width() <= 0.0 || rect.height() <= 0.0 {
        return;
    }
    let mut mesh = egui::epaint::Mesh::default();
    mesh.vertices.push(egui::epaint::Vertex {
        pos: rect.left_top(),
        uv: egui::epaint::WHITE_UV,
        color: top,
    });
    mesh.vertices.push(egui::epaint::Vertex {
        pos: rect.right_top(),
        uv: egui::epaint::WHITE_UV,
        color: top,
    });
    mesh.vertices.push(egui::epaint::Vertex {
        pos: rect.left_bottom(),
        uv: egui::epaint::WHITE_UV,
        color: bottom,
    });
    mesh.vertices.push(egui::epaint::Vertex {
        pos: rect.right_bottom(),
        uv: egui::epaint::WHITE_UV,
        color: bottom,
    });
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(2, 1, 3);
    painter.add(egui::Shape::mesh(mesh));
}

/// Paint the shared aurora hero art cropped to cover the card banner.
fn paint_hero(ui: &mut egui::Ui, rect: egui::Rect, dimmed: bool) {
    let painter = ui.painter_at(rect);
    if let Some(texture) = hero_texture(ui.ctx(), dimmed) {
        let [texture_width, texture_height] = texture.size();
        let image_aspect = texture_width.max(1) as f32 / texture_height.max(1) as f32;
        let rect_aspect = (rect.width() / rect.height().max(1.0)).max(0.01);
        let uv = if rect_aspect > image_aspect {
            let visible = (image_aspect / rect_aspect).clamp(0.01, 1.0);
            let center = 0.46;
            let min_y = (center - visible / 2.0).clamp(0.0, 1.0 - visible);
            egui::Rect::from_min_max(egui::pos2(0.0, min_y), egui::pos2(1.0, min_y + visible))
        } else {
            let visible = (rect_aspect / image_aspect).clamp(0.01, 1.0);
            let min_x = (1.0 - visible) / 2.0;
            egui::Rect::from_min_max(egui::pos2(min_x, 0.0), egui::pos2(min_x + visible, 1.0))
        };
        painter.image(texture.id(), rect, uv, Color32::WHITE);
    } else {
        painter.rect_filled(rect, 0, theme::input());
    }

    let shade = theme::sidebar();
    let top = egui::Rect::from_min_max(
        rect.left_top(),
        egui::pos2(rect.right(), rect.top() + rect.height() * 0.34),
    );
    paint_vertical_gradient(&painter, top, with_alpha(shade, 115), with_alpha(shade, 0));

    let body = theme::panel();
    let bottom = egui::Rect::from_min_max(
        egui::pos2(rect.left(), rect.top() + rect.height() * 0.50),
        rect.right_bottom(),
    );
    paint_vertical_gradient(&painter, bottom, with_alpha(body, 0), with_alpha(body, 255));
}

fn status_badge(
    ui: &mut egui::Ui,
    hero_rect: egui::Rect,
    server_id: &str,
    label: &str,
    color: Color32,
) {
    let font = FontId::proportional(10.5);
    let galley = ui.painter().layout_no_wrap(label.to_string(), font, color);
    let width = 10.0 + 7.0 + 6.0 + galley.size().x + 10.0;
    let badge_rect = egui::Rect::from_min_size(
        hero_rect.min + Vec2::new(14.0, 14.0),
        Vec2::new(width, 24.0),
    );
    let painter = ui.painter();
    painter.rect_filled(badge_rect, 0, with_alpha(theme::input(), 235));
    painter.rect_stroke(
        badge_rect,
        0,
        Stroke::new(1.0_f32, color.gamma_multiply(0.55)),
        egui::StrokeKind::Inside,
    );
    let dot = egui::pos2(badge_rect.left() + 10.0 + 3.5, badge_rect.center().y);
    painter.circle_filled(dot, 3.0, color);
    painter.galley(
        egui::pos2(
            badge_rect.left() + 10.0 + 7.0 + 6.0,
            badge_rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        color,
    );
    let response = ui.interact(
        badge_rect,
        ui.id().with(("server-status", server_id)),
        Sense::hover(),
    );
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Label, true, label));
}

fn stat(ui: &mut egui::Ui, label: &str, value: &str) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        ui.label(
            RichText::new(label)
                .size(9.5)
                .strong()
                .color(theme::muted()),
        );
        ui.label(
            RichText::new(value)
                .size(13.5)
                .strong()
                .color(theme::text_strong()),
        );
    });
}

fn server_card(
    ui: &mut egui::Ui,
    app: &App,
    cfg: &ServerConfig,
    width: f32,
    action: &mut Option<(String, ListAction)>,
) {
    let mobile = theme::is_mobile(ui.ctx());
    let status = app.status_of(&cfg.id);
    let node_offline = app.server_node_offline(&cfg.id);
    let players = app.runtimes.get(&cfg.id).and_then(|runtime| {
        runtime.cache.online_count.or_else(|| {
            (!runtime.cache.players.is_empty()).then_some(runtime.cache.players.len() as u32)
        })
    });
    let uptime = app
        .runtimes
        .get(&cfg.id)
        .and_then(|runtime| runtime.uptime_secs());
    let cached = app.card_cache.get(&cfg.id);
    let props = cached
        .map(|entry| entry.props.clone())
        .unwrap_or_else(|| Properties::from_text(""));
    let port = props.port();
    let max_players = props.get_u32("max-players", 20);
    let java = cached
        .and_then(|entry| entry.runtime.as_ref())
        .map(|info| info.manifest.major)
        .or_else(|| app.java_list.first().and_then(JavaInstall::major));

    let badge_label = if node_offline {
        "Node offline"
    } else {
        status.label()
    };
    let badge_color = if node_offline {
        theme::red()
    } else {
        status.color()
    };
    let dimmed = node_offline || !status.is_active();
    let border = if !node_offline && status.is_active() {
        theme::line_strong()
    } else {
        theme::line()
    };
    let players_value = match players {
        Some(players) => format!("{players} / {max_players}"),
        None if status.is_active() && !node_offline => "—".to_string(),
        None => format!("0 / {max_players}"),
    };
    let uptime_value = if node_offline {
        "—".to_string()
    } else {
        uptime
            .map(format_duration)
            .unwrap_or_else(|| "—".to_string())
    };
    let memory_value = format!("{} MB", cfg.memory_max_mb);
    let java_value = java
        .map(|major| major.to_string())
        .unwrap_or_else(|| "—".to_string());

    egui::Frame::new()
        .fill(theme::panel())
        .stroke(Stroke::new(1.0_f32, border))
        .corner_radius(egui::CornerRadius::ZERO)
        .show(ui, |ui| {
            ui.set_width(width);
            ui.set_max_width(width);
            let hero_height = if mobile { 100.0 } else { HERO_HEIGHT };
            let (hero_rect, _) =
                ui.allocate_exact_size(Vec2::new(width, hero_height), Sense::hover());
            paint_hero(ui, hero_rect, dimmed);
            status_badge(ui, hero_rect, &cfg.id, badge_label, badge_color);

            egui::Frame::new()
                .inner_margin(if mobile {
                    egui::Margin { left: 12, right: 12, top: 10, bottom: 12 }
                } else {
                    egui::Margin { left: 18, right: 18, top: 15, bottom: 16 }
                })
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = if mobile {
                            Vec2::new(4.0, 4.0)
                        } else {
                            Vec2::new(6.0, 5.0)
                        };
                        if !cfg.software.is_empty() {
                            theme::chip(ui, &cfg.software, theme::accent());
                        }
                        if !cfg.version.is_empty() {
                            theme::chip(
                                ui,
                                &format!("Minecraft {}", cfg.version),
                                theme::label_muted(),
                            );
                        }
                        theme::chip(ui, &format!("port {port}"), theme::muted());
                        if !cfg.is_local_node(&app.node_identity.id) {
                            let node_label = app
                                .nodes
                                .find(cfg.node_id.trim())
                                .map(|node| node.name.clone())
                                .filter(|name| !name.trim().is_empty())
                                .unwrap_or_else(|| cfg.node_id.trim().to_string());
                            if !node_label.is_empty() {
                                theme::chip(
                                    ui,
                                    &format!("node {node_label}"),
                                    theme::muted(),
                                );
                            }
                        }
                    });
                    ui.add_space(if mobile { 6.0 } else { 8.0 });
                    ui.add(
                        egui::Label::new(
                            RichText::new(&cfg.name)
                                .size(if mobile { 18.0 } else { 22.0 })
                                .strong()
                                .color(theme::text_strong()),
                        )
                        .truncate(),
                    );
                    ui.add_space(2.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(cfg.dir.to_string_lossy().into_owned())
                                .monospace()
                                .size(10.2)
                                .color(theme::muted()),
                        )
                        .truncate(),
                    );
                    ui.add_space(if mobile { 8.0 } else { 13.0 });
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = if mobile { 14.0 } else { 22.0 };
                        stat(ui, "PLAYERS", &players_value);
                        stat(ui, "UPTIME", &uptime_value);
                        stat(ui, "MEMORY", &memory_value);
                        stat(ui, "JAVA", &java_value);
                    });
                    if let Some(peak) = app.saved_player_peak(&cfg.id) {
                        ui.add_space(if mobile { 4.0 } else { 6.0 });
                        ui.add(
                            egui::Label::new(
                                RichText::new(format!(
                                    "Most players online: {}",
                                    crate::player_peaks::format_peak(peak.players, peak.at)
                                ))
                                .size(10.0)
                                .color(theme::muted()),
                            )
                            .wrap(),
                        );
                    }
                    ui.add_space(if mobile { 8.0 } else { 14.0 });
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = if mobile {
                            Vec2::new(6.0, 4.0)
                        } else {
                            Vec2::new(8.0, 5.0)
                        };
                        if node_offline {
                            if theme::ghost_button(ui, "Open console").clicked() {
                                *action = Some((cfg.id.clone(), ListAction::Open));
                            }
                            ui.label(
                                RichText::new(format!(
                                    "Last contact {} · last state {}",
                                    app.server_last_contact_label(&cfg.id),
                                    status.label()
                                ))
                                .size(10.5)
                                .color(theme::muted()),
                            );
                        } else if status.is_active() {
                            if theme::primary_button(ui, "Play").clicked() {
                                *action = Some((cfg.id.clone(), ListAction::Open));
                            }
                            if theme::ghost_button(ui, "Open console").clicked() {
                                *action = Some((cfg.id.clone(), ListAction::Open));
                            }
                            if theme::text_button(ui, "Stop").clicked() {
                                *action = Some((cfg.id.clone(), ListAction::Stop));
                            }
                        } else {
                            if theme::primary_button(ui, "Start").clicked() {
                                *action = Some((cfg.id.clone(), ListAction::Start));
                            }
                            if theme::ghost_button(ui, "Open console").clicked() {
                                *action = Some((cfg.id.clone(), ListAction::Open));
                            }
                            let note = if status == Status::StoppedUnexpectedly {
                                "Stopped unexpectedly · the server exited while Crafthost was attached."
                            } else {
                                "Stopped · no Java process is running."
                            };
                            ui.label(RichText::new(note).size(10.5).color(theme::muted()));
                        }
                    });
                });
        });
}

fn number_word(count: usize) -> String {
    match count {
        0 => "No",
        1 => "One",
        2 => "Two",
        3 => "Three",
        4 => "Four",
        5 => "Five",
        6 => "Six",
        7 => "Seven",
        8 => "Eight",
        9 => "Nine",
        10 => "Ten",
        other => return other.to_string(),
    }
    .to_string()
}

fn join_names(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [only] => (*only).to_string(),
        [first, second] => format!("{first} and {second}"),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

fn library_summary(app: &App, servers: &[ServerConfig]) -> String {
    if servers.is_empty() {
        return "No servers on this computer yet.".to_string();
    }
    let count = servers.len();
    let mut online: Vec<&str> = Vec::new();
    let mut stopped: Vec<&str> = Vec::new();
    let mut offline_nodes: Vec<&str> = Vec::new();
    for server in servers {
        if app.server_node_offline(&server.id) {
            offline_nodes.push(server.name.as_str());
        } else if app.status_of(&server.id).is_active() {
            online.push(server.name.as_str());
        } else {
            stopped.push(server.name.as_str());
        }
    }
    let mut parts = Vec::new();
    if !online.is_empty() {
        let verb = if online.len() == 1 { "is" } else { "are" };
        parts.push(format!("{} {verb} online", join_names(&online)));
    }
    if !stopped.is_empty() {
        let verb = if stopped.len() == 1 { "is" } else { "are" };
        parts.push(format!("{} {verb} stopped", join_names(&stopped)));
    }
    if !offline_nodes.is_empty() {
        let verb = if offline_nodes.len() == 1 {
            "is"
        } else {
            "are"
        };
        let place = if offline_nodes.len() == 1 {
            "an offline node"
        } else {
            "offline nodes"
        };
        parts.push(format!("{} {verb} on {place}", join_names(&offline_nodes)));
    }
    let open_name = online.first().copied().unwrap_or(servers[0].name.as_str());
    let place = if servers
        .iter()
        .all(|server| server.is_local_node(&app.node_identity.id))
    {
        "on this computer"
    } else {
        "in this library"
    };
    format!(
        "{} server{} {place}. {}. Open {open_name} to see the console, players, files and backups.",
        number_word(count),
        if count == 1 { "" } else { "s" },
        parts.join("; "),
    )
}

fn new_server_tile(ui: &mut egui::Ui) -> bool {
    let mobile = theme::is_mobile(ui.ctx());
    let response = egui::Frame::new()
        .fill(theme::panel())
        .stroke(Stroke::new(1.0_f32, theme::line()))
        .corner_radius(egui::CornerRadius::ZERO)
        .inner_margin(egui::Margin::symmetric(
            if mobile { 12 } else { 18 },
            if mobile { 10 } else { 14 },
        ))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (orb, _) = ui.allocate_exact_size(
                    Vec2::splat(if mobile { 30.0 } else { 38.0 }),
                    Sense::hover(),
                );
                ui.painter().rect_filled(orb, 0, theme::accent_dim());
                ui.painter().rect_stroke(
                    orb,
                    0,
                    Stroke::new(1.0_f32, theme::accent().gamma_multiply(0.45)),
                    egui::StrokeKind::Inside,
                );
                let center = orb.center();
                let plus = Stroke::new(2.0_f32, theme::accent());
                ui.painter().line_segment(
                    [
                        egui::pos2(center.x - 7.0, center.y),
                        egui::pos2(center.x + 7.0, center.y),
                    ],
                    plus,
                );
                ui.painter().line_segment(
                    [
                        egui::pos2(center.x, center.y - 7.0),
                        egui::pos2(center.x, center.y + 7.0),
                    ],
                    plus,
                );
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.label(
                        RichText::new("New server")
                            .size(if mobile { 12.5 } else { 13.0 })
                            .strong()
                            .color(theme::text_strong()),
                    );
                    ui.label(
                        RichText::new(
                            "Vanilla, Paper, Fabric, Forge and more. Crafthost downloads and verifies the jar.",
                        )
                        .size(if mobile { 10.0 } else { 10.5 })
                        .color(theme::muted()),
                    );
                });
                if !mobile {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new("Open").size(10.5).color(theme::muted()));
                    });
                }
            });
        })
        .response
        .interact(Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    if response.hovered() {
        ui.painter().rect_stroke(
            response.rect,
            0,
            Stroke::new(1.0_f32, theme::accent().gamma_multiply(0.55)),
            egui::StrokeKind::Inside,
        );
    }
    response.clicked()
}

impl App {
    pub fn server_list(&mut self, ui: &mut egui::Ui) {
        crate::ui::winter::paint_background(ui);
        let mut open_new = false;
        let mut open_assistant = false;
        let servers: Vec<ServerConfig> = self
            .cfg
            .servers
            .iter()
            .filter(|server| self.can_view_server(&server.id))
            .cloned()
            .collect();
        self.refresh_card_cache(&servers);
        let summary = library_summary(self, &servers);

        let mobile = theme::is_mobile(ui.ctx());
        if mobile {
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.label(
                RichText::new("YOUR LIBRARY")
                    .size(9.0)
                    .strong()
                    .color(theme::accent()),
            );
            ui.label(
                RichText::new("Servers")
                    .size(24.0)
                    .strong()
                    .color(theme::text_strong()),
            );
            ui.add(
                egui::Label::new(RichText::new(summary).size(11.0).color(theme::muted())).wrap(),
            );
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
                if theme::primary_button(ui, "+ New server").clicked() {
                    open_new = true;
                }
                if theme::ghost_button(ui, "Server Assistant").clicked() {
                    open_assistant = true;
                }
            });
            ui.add_space(10.0);
        } else {
            let available = ui.available_width();
            let actions_width = 286.0;
            let text_width = (available - actions_width).clamp(260.0, SUMMARY_MAX_WIDTH);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 16.0;
                ui.allocate_ui_with_layout(
                    Vec2::new(text_width, HEADER_HEIGHT),
                    Layout::top_down(Align::Min),
                    |ui| {
                        ui.set_width(text_width);
                        ui.set_min_height(HEADER_HEIGHT);
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.label(
                            RichText::new("YOUR LIBRARY")
                                .size(9.5)
                                .strong()
                                .color(theme::accent()),
                        );
                        ui.add_space(1.0);
                        ui.label(
                            RichText::new("Servers")
                                .size(32.0)
                                .strong()
                                .color(theme::text_strong()),
                        );
                        ui.add_space(2.0);
                        ui.add(
                            egui::Label::new(
                                RichText::new(summary).size(12.0).color(theme::muted()),
                            )
                            .wrap(),
                        );
                    },
                );
                let right_width = (available - text_width - 16.0).max(180.0);
                ui.allocate_ui_with_layout(
                    Vec2::new(right_width, HEADER_HEIGHT),
                    Layout::right_to_left(Align::Max),
                    |ui| {
                        ui.set_min_height(HEADER_HEIGHT);
                        if theme::primary_button(ui, "+ New server").clicked() {
                            open_new = true;
                        }
                        if theme::ghost_button(ui, "Server Assistant").clicked() {
                            open_assistant = true;
                        }
                    },
                );
            });
            ui.add_space(16.0);
        }

        let mut action: Option<(String, ListAction)> = None;
        theme::scroll_area_viewport(
            ui,
            egui::ScrollArea::vertical().auto_shrink([false, false]),
            |ui, viewport| {
                let available = ui.available_width();
                let gap = if mobile { 8.0 } else { CARD_GAP };
                let two_column_min = if mobile { 640.0 } else { TWO_COLUMN_MIN_WIDTH };
                let columns = if available >= two_column_min { 2 } else { 1 };
                let card_width =
                    ((available - gap * (columns - 1) as f32) / columns as f32).max(260.0);
                // Cards have a stable height per layout (fixed hero plus one
                // content block). Use it to skip rows outside the viewport and
                // reserve their space instead of building every card.
                let row_height = if mobile { 290.0 } else { 350.0 };
                let row_count = servers.len().div_ceil(columns);
                let first = ((viewport.min.y.max(0.0) / row_height).floor() as usize)
                    .saturating_sub(1)
                    .min(row_count);
                let last =
                    ((viewport.max.y.max(0.0) / row_height).ceil() as usize + 1).min(row_count);
                if first > 0 {
                    ui.add_space(row_height * first as f32);
                }
                for row_index in first..last {
                    let start = row_index * columns;
                    let end = (start + columns).min(servers.len());
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        for cfg in &servers[start..end] {
                            ui.allocate_ui_with_layout(
                                Vec2::new(card_width, 0.0),
                                Layout::top_down(Align::Min),
                                |ui| {
                                    ui.set_width(card_width);
                                    server_card(ui, self, cfg, card_width, &mut action);
                                },
                            );
                        }
                    });
                    ui.add_space(gap);
                }
                if last < row_count {
                    ui.add_space(row_height * (row_count - last) as f32);
                }
                if new_server_tile(ui) {
                    open_new = true;
                }
                ui.add_space(4.0);
                self.partner_promo(ui);
            },
        );

        if open_new {
            self.open_new_server();
        }
        if open_assistant {
            self.open_server_assistant();
        }
        if let Some((id, action)) = action {
            match action {
                ListAction::Open => self.open_server(&id),
                ListAction::Start => self.start_server(&id),
                ListAction::Stop => self.stop_server(&id),
            }
        }
    }
}
