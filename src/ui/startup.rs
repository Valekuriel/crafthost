//! The windows an update owes the user.
//!
//! Terms/Privacy comes first and blocks the server UI. The release notes are a
//! panel inside the app window, armed once when the stored version differs from
//! the running one. The panel never takes focus from another program, never
//! opens a second operating-system window and never moves the pointer.

use egui::{Align2, RichText};

use crate::app::App;
use crate::changelog;
use crate::legal;
use crate::theme;
use crate::ui::common::dialog_auto_focus;
use crate::version::VERSION;

impl App {
    /// Draws the Terms window. The frame catches a build panic around this
    /// call, so a broken window cannot take the app down.
    pub fn startup_dialogs(&mut self, ctx: &egui::Context) {
        #[cfg(debug_assertions)]
        if self.startup.fail_build {
            self.startup.fail_build = false;
            panic!("startup window build failed");
        }
        if self.startup.terms_open {
            self.terms_dialog(ctx);
        }
    }

    /// Draws the release notes when this run owes them and no update download
    /// or server start is running. The frame calls this after the normal UI, so
    /// the panel sits inside the same window, above the page.
    pub(crate) fn whats_new_panel_shown(&self) -> bool {
        self.startup.whats_new_open && !self.startup.terms_open && self.startup_panel_ready()
    }

    pub fn whats_new_panel(&mut self, ctx: &egui::Context) {
        if !self.whats_new_panel_shown() {
            return;
        }
        let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            #[cfg(debug_assertions)]
            if self.startup.fail_build {
                self.startup.fail_build = false;
                panic!("startup window build failed");
            }
            self.whats_new_dialog(ctx);
        }))
        .is_err();
        if failed {
            self.startup.whats_new_open = false;
            self.action_error = Some(
                "The What's new panel could not be shown. You can continue with the app."
                    .to_string(),
            );
            self.ctx.request_repaint();
        }
    }

    fn terms_dialog(&mut self, ctx: &egui::Context) {
        let escape = ctx.input(|input| input.key_pressed(egui::Key::Escape));
        let mut accept = false;
        let mut not_now = false;

        egui::Window::new("Terms of Use and Privacy Policy")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .default_width(theme::dialog_width(ctx, 780.0))
            .show(ctx, |ui| {
                ui.set_width(theme::dialog_content_width(ui, 750.0));
                ui.label(
                    RichText::new(format!("Crafthost {VERSION}"))
                        .size(11.5)
                        .color(theme::muted()),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new("Please read and accept these terms before you use Crafthost.")
                        .size(12.5)
                        .color(theme::text()),
                );
                ui.add_space(8.0);

                theme::scroll_area(
                    ui,
                    egui::ScrollArea::vertical()
                        .max_height(240.0)
                        .auto_shrink([false, false]),
                    |ui| {
                        ui.label(
                            RichText::new("Terms of Use")
                                .size(13.0)
                                .strong()
                                .color(theme::text()),
                        );
                        ui.add_space(4.0);
                        ui.label(RichText::new(legal::TERMS).size(11.0).color(theme::text()));
                        ui.add_space(12.0);
                        ui.label(
                            RichText::new("Privacy Policy")
                                .size(13.0)
                                .strong()
                                .color(theme::text()),
                        );
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(legal::PRIVACY)
                                .size(11.0)
                                .color(theme::text()),
                        );
                    },
                );

                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    let response = theme::primary_button(ui, "Accept");
                    dialog_auto_focus(ctx, "terms-accept", &response);
                    if response.clicked() {
                        accept = true;
                    }
                    if theme::ghost_button(ui, "Not now").clicked() {
                        not_now = true;
                    }
                });
            });

        if accept || not_now || escape {
            if let Some(id) = ctx.memory(|memory| memory.focused()) {
                ctx.memory_mut(|memory| memory.surrender_focus(id));
            }
        }
        if accept {
            self.accept_terms();
        } else if not_now || escape {
            self.dismiss_terms();
        }
    }

    fn whats_new_dialog(&mut self, ctx: &egui::Context) {
        let escape = ctx.input(|input| input.key_pressed(egui::Key::Escape));
        let mut close = false;

        egui::Window::new("What's new")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .default_width(theme::dialog_width(ctx, 600.0))
            .show(ctx, |ui| {
                ui.set_width(theme::dialog_content_width(ui, 570.0));
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("Crafthost {VERSION}"))
                            .size(18.0)
                            .strong()
                            .color(theme::text()),
                    );
                    theme::chip(ui, "updated", theme::accent());
                });
                ui.add_space(6.0);

                theme::scroll_area(
                    ui,
                    egui::ScrollArea::vertical()
                        .max_height(340.0)
                        .auto_shrink([false, true]),
                    |ui| {
                        if let Some(note) = changelog::notes_for(VERSION) {
                            for item in note.items {
                                ui.label(
                                    RichText::new(format!("- {item}"))
                                        .size(12.0)
                                        .color(theme::text()),
                                );
                            }
                        } else {
                            ui.label(
                                RichText::new("This version has no written notes.")
                                    .size(12.0)
                                    .color(theme::muted()),
                            );
                        }
                    },
                );

                ui.add_space(12.0);
                let response = theme::primary_button(ui, "Close");
                dialog_auto_focus(ctx, "whats-new-close", &response);
                if response.clicked() {
                    close = true;
                }
            });

        if close || escape {
            if let Some(id) = ctx.memory(|memory| memory.focused()) {
                ctx.memory_mut(|memory| memory.surrender_focus(id));
            }
            self.close_whats_new();
        }
    }
}
