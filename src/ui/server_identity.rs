//! The "Server list" settings card: MOTD editor with a Minecraft-style preview
//! and the 64×64 server icon.
//!
//! The card never opens a socket, never starts a server and never changes the
//! window stack. The only dialog is the file picker the owner clicks.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use egui::text::{LayoutJob, LayoutSection, TextFormat};
use egui::{Color32, FontId, RichText, Stroke};

use super::common::{card_header, help_text};
use crate::app::{App, ServerIconDraft};
use crate::minecraft::Properties;
use crate::{motd, server_icon, theme};

static NEXT_DRAFT_TEXTURE: AtomicU64 = AtomicU64::new(1);

impl App {
    /// Turn a picked image into the pending 64×64 icon draft. Used directly on
    /// desktop and from the async Android picker result on a later frame.
    pub(crate) fn apply_picked_server_icon(&mut self, id: &str, path: &Path) {
        match server_icon::prepare(path) {
            Ok(prepared) => {
                let image = egui::ColorImage::from_rgba_unmultiplied(
                    [
                        server_icon::ICON_SIZE as usize,
                        server_icon::ICON_SIZE as usize,
                    ],
                    &prepared.rgba,
                );
                let number = NEXT_DRAFT_TEXTURE.fetch_add(1, Ordering::Relaxed);
                let texture = self.ctx.load_texture(
                    format!("crafthost-server-icon-draft-{number}"),
                    image,
                    egui::TextureOptions::NEAREST,
                );
                self.icon_draft = Some(ServerIconDraft {
                    server_id: id.to_string(),
                    png: prepared.png,
                    texture,
                });
                self.toast(
                    "Image cropped to 64×64. Check the preview, then press Save icon.",
                    false,
                );
            }
            Err(error) => self.toast(error, true),
        }
    }

    pub(crate) fn server_identity_card(
        &mut self,
        ui: &mut egui::Ui,
        id: &str,
        dir: &Path,
        props: &mut Properties,
    ) {
        if self.server_is_remote(id) {
            theme::card().show(ui, |ui| {
                ui.set_width(ui.available_width());
                card_header(
                    ui,
                    "Server list",
                    "MOTD and icon players see before they join",
                    |_ui| {},
                );
                ui.label(
                    RichText::new(
                        "MOTD and server icon for a server on another node are not edited here. Use the web panel or the Files tab on that server.",
                    )
                    .size(11.0)
                    .color(theme::muted()),
                );
            });
            return;
        }
        let can_control = self.can_control_server(id);
        let mut value = motd::decode(&props.get_or("motd", "A Minecraft server"));
        let mut save_motd = false;
        let mut pick_icon = false;
        let mut save_icon = false;
        let mut cancel_icon = false;
        let mut remove_icon = false;

        let icon_path = server_icon::icon_path(dir);
        let current_exists = icon_path.is_file();
        let current_texture = current_exists
            .then(|| self.icons.local_texture(ui.ctx(), &icon_path))
            .flatten();
        let draft_present = self
            .icon_draft
            .as_ref()
            .is_some_and(|draft| draft.server_id == id);
        let preview_texture = self
            .icon_draft
            .as_ref()
            .filter(|draft| draft.server_id == id)
            .map(|draft| draft.texture.clone())
            .or_else(|| current_texture.clone());
        // Use the same fallback as the sidebar and server list: a fresh count
        // wins, then the known player list, then the offline preview's zero.
        let online = self
            .runtimes
            .get(id)
            .map(|runtime| {
                runtime
                    .cache
                    .online_count
                    .or_else(|| {
                        (!runtime.cache.players.is_empty())
                            .then_some(runtime.cache.players.len() as u32)
                    })
                    .unwrap_or(0)
            })
            .unwrap_or(0);
        let running = self.status_of(id).is_active();

        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            card_header(
                ui,
                "Server list",
                "MOTD and icon players see before they join",
                |ui| {
                    let save = ui.add_enabled_ui(can_control, |ui| {
                        theme::primary_button(ui, "Save MOTD")
                    });
                    if save.inner.clicked() {
                        save_motd = true;
                    }
                    save.inner.on_disabled_hover_text(
                        "View only: ask the server owner for control to save the MOTD.",
                    );
                },
            );
            help_text(
                ui,
                "MOTD is the text under the server name in Minecraft's server list. The preview below shows both lines.",
            );
            ui.label(
                RichText::new(
                    "The MOTD is stored in server.properties as one line with \\n escapes. \
                     A running server rereads it only on restart; /reload does not reread \
                     server.properties.",
                )
                .size(10.5)
                .color(theme::muted()),
            );
            ui.add_space(6.0);

            let single = theme::is_mobile(ui.ctx());
            let right_col = if single { 0 } else { 1 };
            ui.columns(if single { 1 } else { 2 }, |cols| {
                // ------------------------------------------------------- MOTD
                let label = cols[0].label(RichText::new("MOTD").size(12.0).color(theme::muted()));
                let output = egui::TextEdit::multiline(&mut value)
                    .id_salt("motd_editor")
                    .interactive(can_control)
                    .desired_rows(3)
                    .desired_width(f32::INFINITY)
                    .hint_text("Two lines, e.g. §6Welcome to §fMy Server")
                    .show(&mut cols[0]);
                let changed = output.response.changed();
                let focused = output.response.has_focus();
                let cursor = output
                    .cursor_range
                    .map(|range| range.primary.ccursor.index)
                    .unwrap_or_else(|| value.chars().count());
                let _ = output.response.labelled_by(label.id);
                if changed {
                    props.set("motd", motd::encode(&value));
                }
                if focused {
                    self.motd_cursor = Some((id.to_string(), cursor));
                }

                cols[0].add_space(4.0);
                for warning in motd::warnings(&value) {
                    cols[0].label(RichText::new(warning).size(10.5).color(theme::accent()));
                }
                cols[0].label(
                    RichText::new(format!(
                        "Line 1: {} / {}   Line 2: {} / {}",
                        motd::visible_len(&motd::first_two_lines(&value).0),
                        motd::LINE_LIMIT,
                        motd::visible_len(&motd::first_two_lines(&value).1),
                        motd::LINE_LIMIT
                    ))
                    .size(10.0)
                    .color(theme::muted()),
                );

                cols[0].add_space(2.0);
                cols[0].label(
                    RichText::new("Insert a code at the cursor")
                        .size(10.5)
                        .color(theme::muted()),
                );
                cols[0].add_enabled_ui(can_control, |ui| {
                ui.horizontal_wrapped(|ui| {
                    for code in [
                        '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', 'a', 'b', 'c', 'd', 'e',
                        'f', 'k', 'l', 'm', 'n', 'o', 'r',
                    ] {
                        // Colour chips carry their own colour, so even §0 and
                        // §f stay readable on the dark card. Format codes stay
                        // flat amber text.
                        let (fill, text_colour) = if let Some([r, g, b]) = motd::color(code) {
                            let brightness =
                                0.299 * f32::from(r) + 0.587 * f32::from(g) + 0.114 * f32::from(b);
                            (
                                Color32::from_rgb(r, g, b),
                                if brightness > 140.0 {
                                    Color32::BLACK
                                } else {
                                    Color32::WHITE
                                },
                            )
                        } else {
                            (theme::card_color(), theme::accent())
                        };
                        let button = egui::Button::new(
                            RichText::new(format!("§{code}"))
                                .size(10.5)
                                .monospace()
                                .color(text_colour),
                        )
                        .fill(fill)
                        .stroke(Stroke::new(1.0_f32, theme::line()))
                        .min_size(egui::vec2(26.0, 21.0));
                        if ui.add(button).on_hover_text(code_name(code)).clicked() {
                            let cursor = self
                                .motd_cursor
                                .as_ref()
                                .filter(|(server, _)| server == id)
                                .map(|(_, cursor)| *cursor);
                            let cursor = motd::insert_code(&mut value, code, cursor);
                            self.motd_cursor = Some((id.to_string(), cursor));
                            props.set("motd", motd::encode(&value));
                        }
                    }
                });
                });

                cols[0].add_space(4.0);
                cols[0].label(RichText::new("Examples").size(10.5).color(theme::muted()));
                cols[0].add_enabled_ui(can_control, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        for (name, example) in motd::EXAMPLES {
                            if theme::ghost_button(ui, name).clicked() {
                                value = (*example).to_string();
                                props.set("motd", motd::encode(&value));
                            }
                        }
                    });
                });

                cols[0].add_space(4.0);
                cols[0].label(
                    RichText::new(if running {
                        "The server is running. Save, then restart it to show the new MOTD. \
                         /reload does not reread server.properties."
                    } else {
                        "Save MOTD writes this server's server.properties now. Players see it \
                         the next time the server starts."
                    })
                    .size(10.5)
                    .color(theme::muted()),
                );

                // -------------------------------------------------- preview/icon
                let (line1, line2) = motd::first_two_lines(&value);
                let max_players = props.get_u32("max-players", 20);
                cols[right_col].label(
                    RichText::new("Minecraft server list preview")
                        .size(10.5)
                        .color(theme::muted()),
                );
                list_preview(
                    &mut cols[right_col],
                    preview_texture.as_ref(),
                    &line1,
                    &line2,
                    online,
                    max_players,
                );

                cols[right_col].add_space(8.0);
                cols[right_col].horizontal(|ui| {
                    icon_box(ui, preview_texture.as_ref());
                    ui.vertical(|ui| {
                        if draft_present {
                            ui.label(
                                RichText::new("New icon - not saved yet")
                                    .size(11.5)
                                    .color(theme::accent()),
                            );
                            ui.horizontal(|ui| {
                                let save = ui.add_enabled_ui(can_control, |ui| {
                                    theme::primary_button(ui, "Save icon")
                                });
                                if save.inner.clicked() {
                                    save_icon = true;
                                }
                                save.inner.on_disabled_hover_text(
                                    "View only: ask the server owner for control to save the icon.",
                                );
                                if theme::ghost_button(ui, "Cancel").clicked() {
                                    cancel_icon = true;
                                }
                            });
                        } else if current_exists {
                            ui.label(
                                RichText::new("Current icon")
                                    .size(11.5)
                                    .color(theme::text()),
                            );
                        } else {
                            ui.label(
                                RichText::new("No server icon yet")
                                    .size(11.5)
                                    .color(theme::muted()),
                            );
                        }
                        ui.horizontal(|ui| {
                            let pick = ui.add_enabled_ui(can_control, |ui| {
                                theme::ghost_button(ui, "Choose image...")
                            });
                            if pick.inner.clicked() {
                                pick_icon = true;
                            }
                            pick.inner.on_disabled_hover_text(
                                "View only: ask the server owner for control to change the icon.",
                            );
                            if current_exists {
                                let remove = ui.add_enabled_ui(can_control, |ui| {
                                    theme::danger_button(ui, "Remove icon")
                                });
                                if remove.inner.clicked() {
                                    remove_icon = true;
                                }
                                remove.inner.on_disabled_hover_text(
                                    "View only: ask the server owner for control to remove the icon.",
                                );
                            }
                        });
                    });
                });
                cols[right_col].label(
                    RichText::new(
                        "Choose image picks a file. Save icon writes server-icon.png; Remove icon deletes it.",
                    )
                    .size(10.0)
                    .color(theme::muted()),
                );
                cols[right_col].label(
                    RichText::new(
                        "PNG, JPEG and WebP are accepted. Crafthost centre-crops a square, scales \
                         it to 64×64 and writes server-icon.png as PNG. Other formats are refused.",
                    )
                    .size(10.0)
                    .color(theme::muted()),
                );
                cols[right_col].label(
                    RichText::new(if running {
                        "Players see a new icon after the server restarts."
                    } else {
                        "The icon is used the next time the server starts."
                    })
                    .size(10.0)
                    .color(theme::muted()),
                );
            });
        });

        if save_motd {
            if !can_control {
                self.toast("You have view-only access to this server.", true);
            } else if self.job_in_flight(id) {
                self.toast(
                    "Wait for the background job to finish before saving the MOTD.",
                    true,
                );
            } else {
                match motd::save_to(dir, &value) {
                    Ok(()) => {
                        props.set("motd", motd::encode(&value));
                        self.toast(
                            if running {
                                "MOTD saved. Restart the server to show it; /reload does not \
                                 reread server.properties."
                            } else {
                                "MOTD saved. It shows the next time the server starts."
                            },
                            false,
                        );
                    }
                    Err(error) => self.toast(error, true),
                }
            }
        }

        if pick_icon && !can_control {
            self.toast("You have view-only access to this server.", true);
        }
        if pick_icon && can_control {
            if let Some(path) = self.pick_file_for(
                crate::rfd::FileDialog::new()
                    .set_title("Choose a server icon")
                    .add_filter("Images", &["png", "jpg", "jpeg", "webp"]),
                crate::rfd::PickAction::ServerIcon(id.to_string()),
            ) {
                self.apply_picked_server_icon(id, &path);
            }
        }

        let draft_belongs_to_server = self
            .icon_draft
            .as_ref()
            .is_some_and(|draft| draft.server_id == id);
        if cancel_icon && draft_belongs_to_server {
            self.icon_draft = None;
        }

        if save_icon {
            if !can_control {
                self.toast("You have view-only access to this server.", true);
            } else if self.job_in_flight(id) {
                self.toast(
                    "Wait for the background job to finish before saving the server icon.",
                    true,
                );
            } else if let Some(draft) = self
                .icon_draft
                .as_ref()
                .filter(|draft| draft.server_id == id)
            {
                match server_icon::write(dir, &draft.png) {
                    Ok(_) => {
                        self.icon_draft = None;
                        self.icons.forget_local(&icon_path);
                        self.toast(
                            if running {
                                "server-icon.png saved. Restart the server so players see it."
                            } else {
                                "server-icon.png saved. It shows the next time the server starts."
                            },
                            false,
                        );
                    }
                    Err(error) => self.toast(error, true),
                }
            }
        }

        if remove_icon {
            if !can_control {
                self.toast("You have view-only access to this server.", true);
            } else if self.job_in_flight(id) {
                self.toast(
                    "Wait for the background job to finish before removing the server icon.",
                    true,
                );
            } else {
                match server_icon::remove(dir) {
                    Ok(true) => {
                        self.icons.forget_local(&icon_path);
                        self.toast(
                            if running {
                                "server-icon.png removed. Restart the server so players stop \
                                 seeing it."
                            } else {
                                "server-icon.png removed."
                            },
                            false,
                        );
                    }
                    Ok(false) => {
                        self.icons.forget_local(&icon_path);
                        self.toast("There was no server icon to remove.", false);
                    }
                    Err(error) => self.toast(error, true),
                }
            }
        }
    }
}

fn code_name(code: char) -> &'static str {
    match code.to_ascii_lowercase() {
        '0' => "Black",
        '1' => "Dark blue",
        '2' => "Dark green",
        '3' => "Dark aqua",
        '4' => "Dark red",
        '5' => "Dark purple",
        '6' => "Gold",
        '7' => "Gray",
        '8' => "Dark gray",
        '9' => "Blue",
        'a' => "Green",
        'b' => "Aqua",
        'c' => "Red",
        'd' => "Light purple",
        'e' => "Yellow",
        'f' => "White",
        'k' => "Obfuscated",
        'l' => "Bold",
        'm' => "Strikethrough",
        'n' => "Underline",
        'o' => "Italic",
        'r' => "Reset",
        _ => "Formatting code",
    }
}

/// A small copy of the server-list row: dark surface, 64×64 icon, two MOTD
/// lines and the player count. It is painted, not built from widgets, so the
/// preview cannot take clicks or focus away from the editor.
fn list_preview(
    ui: &mut egui::Ui,
    icon: Option<&egui::TextureHandle>,
    line1: &str,
    line2: &str,
    online: u32,
    max_players: u32,
) {
    let width = ui.available_width().max(220.0);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 76.0), egui::Sense::hover());
    let painter = ui.painter();
    let bg = Color32::from_rgb(16, 15, 14);
    painter.rect_filled(rect, 0.0, bg);
    painter.rect_stroke(
        rect,
        0.0,
        Stroke::new(1.0_f32, theme::line_strong()),
        egui::StrokeKind::Inside,
    );

    let icon_rect =
        egui::Rect::from_min_size(rect.min + egui::vec2(6.0, 6.0), egui::vec2(64.0, 64.0));
    if let Some(texture) = icon {
        painter.image(
            texture.id(),
            icon_rect,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            Color32::WHITE,
        );
    } else {
        painter.rect_filled(icon_rect, 0.0, Color32::from_rgb(27, 26, 24));
        painter.rect_stroke(
            icon_rect,
            0.0,
            Stroke::new(1.0_f32, theme::line()),
            egui::StrokeKind::Inside,
        );
        painter.text(
            icon_rect.center(),
            egui::Align2::CENTER_CENTER,
            "64×64",
            FontId::proportional(9.0),
            theme::muted(),
        );
    }

    let count_text = format!("{online}/{max_players}");
    painter.text(
        egui::pos2(rect.right() - 8.0, rect.top() + 7.0),
        egui::Align2::RIGHT_TOP,
        &count_text,
        FontId::proportional(11.0),
        theme::text(),
    );
    for index in 0..5 {
        let height = 3.0 + index as f32 * 2.0;
        let bar = egui::Rect::from_min_size(
            egui::pos2(
                rect.right() - 8.0 - (4 - index) as f32 * 7.0,
                rect.top() + 44.0 - height,
            ),
            egui::vec2(4.0, height),
        );
        painter.rect_filled(
            bar,
            0.0,
            if index < 4 {
                theme::accent()
            } else {
                theme::accent_dim()
            },
        );
    }

    let text_left = icon_rect.right() + 8.0;
    let text_width = (rect.right() - 72.0 - text_left).max(80.0);
    let first = preview_galley(ui, line1, text_width);
    painter.galley(
        egui::pos2(text_left, rect.top() + 10.0),
        first,
        Color32::WHITE,
    );
    let second = preview_galley(ui, line2, text_width);
    painter.galley(
        egui::pos2(text_left, rect.top() + 29.0),
        second,
        Color32::WHITE,
    );
}

fn preview_galley(ui: &egui::Ui, line: &str, width: f32) -> std::sync::Arc<egui::Galley> {
    let mut job = LayoutJob {
        wrap: egui::text::TextWrapping {
            max_width: width,
            // One row per MOTD line: a line over the limit gets the warning
            // instead of pushing the second line out of the preview.
            max_rows: 1,
            break_anywhere: true,
            overflow_character: Some('…'),
        },
        ..Default::default()
    };
    for span in motd::spans(line) {
        let text = if span.obfuscated {
            motd::obfuscated(&span.text)
        } else {
            span.text
        };
        let color = Color32::from_rgb(span.color[0], span.color[1], span.color[2]);
        let start = job.text.len();
        job.text.push_str(&text);
        let end = job.text.len();
        job.sections.push(LayoutSection {
            leading_space: 0.0,
            byte_range: start..end,
            format: TextFormat {
                font_id: FontId::proportional(10.5),
                color,
                italics: span.italic,
                underline: if span.underline {
                    Stroke::new(1.0_f32, color)
                } else {
                    Stroke::NONE
                },
                strikethrough: if span.strike {
                    Stroke::new(1.0_f32, color)
                } else {
                    Stroke::NONE
                },
                extra_letter_spacing: if span.bold { 0.45 } else { 0.0 },
                ..Default::default()
            },
        });
    }
    ui.fonts(|fonts| fonts.layout_job(job))
}

fn icon_box(ui: &mut egui::Ui, icon: Option<&egui::TextureHandle>) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(64.0, 64.0), egui::Sense::hover());
    let painter = ui.painter();
    if let Some(texture) = icon {
        painter.image(
            texture.id(),
            rect,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            Color32::WHITE,
        );
    } else {
        painter.rect_filled(rect, 0.0, theme::input());
        painter.rect_stroke(
            rect,
            0.0,
            Stroke::new(1.0_f32, theme::line()),
            egui::StrokeKind::Inside,
        );
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            "no icon",
            FontId::proportional(9.5),
            theme::muted(),
        );
    }
}
