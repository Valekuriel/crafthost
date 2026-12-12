//! The two windows a fresh install or an update owes the user.
//!
//! Terms/Privacy comes first. What's new follows once the terms window is
//! closed. Both block the server UI, and both close with Escape.

use egui::{Align2, RichText};

use crate::app::App;
use crate::legal;
use crate::theme;
use crate::version::VERSION;

impl App {
    pub fn startup_dialogs(&mut self, ctx: &egui::Context) {
        #[cfg(debug_assertions)]
        if self.startup.fail_build {
            self.startup.fail_build = false;
            panic!("startup window build failed");
        }
        if self.startup.terms_open {
            self.terms_dialog(ctx);
            return;
        }
        if self.startup.whats_new_open {
            self.whats_new_dialog(ctx);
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
            .default_width(780.0)
            .show(ctx, |ui| {
                ui.set_width(750.0);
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
                    if theme::primary_button(ui, "Accept").clicked() {
                        accept = true;
                    }
                    if theme::ghost_button(ui, "Not now").clicked() {
                        not_now = true;
                    }
                });
            });

        if accept {
            self.accept_terms();
        } else if not_now || escape {
            self.dismiss_terms();
        }
    }

    fn whats_new_dialog(&mut self, ctx: &egui::Context) {
        let escape = ctx.input(|input| input.key_pressed(egui::Key::Escape));
        let mut close = false;
        let mut retry = false;

        egui::Window::new("What's new")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .default_width(580.0)
            .show(ctx, |ui| {
                ui.set_width(550.0);
                ui.label(
                    RichText::new(format!("What's new in {VERSION}"))
                        .size(18.0)
                        .strong()
                        .color(theme::text()),
                );
                ui.add_space(8.0);

                theme::scroll_area(
                    ui,
                    egui::ScrollArea::vertical()
                        .max_height(360.0)
                        .auto_shrink([false, true]),
                    |ui| {
                        if let Some(lines) = &self.startup.note_lines {
                            for line in lines {
                                ui.label(
                                    RichText::new(format!("- {line}"))
                                        .size(12.0)
                                        .color(theme::text()),
                                );
                            }
                        } else if self.startup.notes_error.is_some() {
                            ui.label(
                                RichText::new("The update notes could not be loaded.")
                                    .size(12.0)
                                    .color(theme::muted()),
                            );
                            if theme::ghost_button(ui, "Retry").clicked() {
                                retry = true;
                            }
                        } else {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(
                                    RichText::new("Loading the update notes...")
                                        .size(12.0)
                                        .color(theme::muted()),
                                );
                            });
                        }
                    },
                );

                ui.add_space(12.0);
                if theme::primary_button(ui, "Close").clicked() {
                    close = true;
                }
            });

        if retry {
            self.retry_startup_notes();
        }
        if close || escape {
            self.close_whats_new();
        }
    }
}
