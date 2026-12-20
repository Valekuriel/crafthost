use egui::{Align2, RichText};

use crate::app::App;
use crate::feedback::{self, Category};
use crate::theme;

use super::common::dialog_auto_focus;

impl App {
    /// Poll the background send once per frame. Kept with the panel so the
    /// dialog and the state transitions that follow it stay in one place.
    pub(crate) fn poll_feedback(&mut self) {
        if self.feedback.sending() {
            self.ctx
                .request_repaint_after(std::time::Duration::from_millis(100));
            return;
        }
        let Some(result) = self.feedback.send.take() else {
            return;
        };
        match result {
            Ok(_) => {
                self.feedback.success = true;
                self.feedback.error = None;
                self.feedback.message.clear();
            }
            Err(error) => {
                self.feedback.success = false;
                self.feedback.error = Some(error);
            }
        }
        self.ctx.request_repaint();
    }

    /// Start one request. The `Async` slot itself refuses a second run, and the
    /// button is disabled while it runs, so two clicks cannot make two entries.
    pub fn send_feedback(&mut self) {
        if !self.feedback.can_send() {
            return;
        }
        let draft = self.feedback.draft();
        let endpoint = self.feedback.endpoint.clone();
        self.feedback.success = false;
        self.feedback.error = None;
        self.feedback
            .send
            .spawn(move || feedback::submit(&endpoint, &draft));
        self.ctx.request_repaint();
    }

    /// The small feedback panel opened from the Feedback card in Crafthost
    /// settings. It is deliberately not a main sidebar tab.
    pub fn feedback_dialog(&mut self, ctx: &egui::Context) {
        if !self.feedback.open {
            return;
        }
        let mut open = true;
        let mut close = false;
        let mut send = false;
        let mut edited = false;
        let sending = self.feedback.sending();
        let can_send = self.feedback.can_send();

        egui::Window::new("Feedback")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .default_width(theme::dialog_width(ctx, 620.0))
            .show(ctx, |ui| {
                ui.set_width(theme::dialog_content_width(ui, 600.0));
                ui.label(
                    RichText::new(
                        "The message goes to the project owner. No account is needed. \
                         Only this form is sent; Crafthost adds no system details.",
                    )
                    .size(11.0)
                    .color(theme::muted()),
                );
                ui.add_space(8.0);

                ui.add_enabled_ui(!sending, |ui| {
                    ui.label(RichText::new("Category").size(12.0).color(theme::muted()));
                    ui.horizontal(|ui| {
                        for category in Category::ALL {
                            if ui
                                .radio_value(
                                    &mut self.feedback.category,
                                    category,
                                    category.label(),
                                )
                                .clicked()
                            {
                                edited = true;
                            }
                        }
                    });
                    ui.add_space(4.0);

                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Rating").size(12.0).color(theme::muted()));
                        for stars in 1..=5 {
                            let label = if stars == 1 {
                                "1 star".to_string()
                            } else {
                                format!("{stars} stars")
                            };
                            if ui
                                .selectable_value(&mut self.feedback.rating, stars, label)
                                .clicked()
                            {
                                edited = true;
                            }
                        }
                    });
                    ui.label(
                        RichText::new("The website form requires a rating from 1 to 5 stars.")
                            .size(10.0)
                            .color(theme::muted()),
                    );
                    if self.feedback.category == Category::Other {
                        ui.label(
                            RichText::new(
                                "Other is stored as Praise in the website inbox, because the site has no Other category.",
                            )
                            .size(10.0)
                            .color(theme::muted()),
                        );
                    }
                    ui.add_space(6.0);

                    let message_label =
                        ui.label(RichText::new("Message").size(12.0).color(theme::muted()));
                    let message = ui
                        .add(
                            egui::TextEdit::multiline(&mut self.feedback.message)
                                .hint_text("What happened, what you expected, or what would help.")
                                .desired_rows(6)
                                .desired_width(f32::INFINITY)
                                .char_limit(feedback::MAX_MESSAGE_CHARS),
                        )
                        .labelled_by(message_label.id);
                    edited |= message.changed();
                    let units = self.feedback.message_units();
                    let count_color = if units > feedback::MAX_MESSAGE_CHARS {
                        theme::red()
                    } else if units < feedback::MIN_MESSAGE_CHARS {
                        theme::muted()
                    } else {
                        theme::accent()
                    };
                    ui.label(
                        RichText::new(format!(
                            "{units} / {} characters - at least {}",
                            feedback::MAX_MESSAGE_CHARS,
                            feedback::MIN_MESSAGE_CHARS
                        ))
                        .size(10.0)
                        .color(count_color),
                    );
                    ui.add_space(6.0);

                    let email_label = ui.label(
                        RichText::new("Email (optional)")
                            .size(12.0)
                            .color(theme::muted()),
                    );
                    let email = ui
                        .add(
                            egui::TextEdit::singleline(&mut self.feedback.email)
                                .hint_text("Only if you want a reply")
                                .desired_width(f32::INFINITY)
                                .char_limit(feedback::MAX_CONTACT_CHARS),
                        )
                        .labelled_by(email_label.id);
                    edited |= email.changed();
                    ui.label(
                        RichText::new("Used only to reply to you. Never shown publicly.")
                            .size(10.0)
                            .color(theme::muted()),
                    );
                    ui.add_space(8.0);

                    ui.horizontal(|ui| {
                        let send_response =
                            theme::primary_button_enabled(ui, "Send feedback", can_send);
                        if can_send {
                            dialog_auto_focus(ctx, "feedback-send", &send_response);
                        }
                        if send_response.clicked() {
                            send = true;
                        }
                        let close_response = theme::ghost_button(ui, "Close");
                        if !can_send {
                            dialog_auto_focus(ctx, "feedback-close", &close_response);
                        }
                        if close_response.clicked() {
                            close = true;
                        }
                    });
                });

                ui.add_space(6.0);
                if sending {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(
                            RichText::new("Sending to the Crafthost site...")
                                .size(11.5)
                                .color(theme::muted()),
                        );
                    });
                } else if self.feedback.success {
                    ui.label(
                        RichText::new("Thanks. Your feedback was sent to the project owner.")
                            .size(11.5)
                            .color(theme::accent()),
                    );
                } else if let Some(error) = &self.feedback.error {
                    ui.label(RichText::new(error).size(11.5).color(theme::red()));
                } else {
                    let mut hint = None;
                    if self.feedback.rating == 0 {
                        hint = Some("Choose a rating from 1 to 5 stars.");
                    }
                    if self.feedback.message_units() > feedback::MAX_MESSAGE_CHARS {
                        hint = Some("The message is too long. Shorten it to 2000 characters or fewer.");
                    } else if !self.feedback.message_is_valid() {
                        hint = Some("Write a message of at least 10 characters.");
                    }
                    if let Some(hint) = hint {
                        ui.label(RichText::new(hint).size(10.5).color(theme::muted()));
                    }
                }
            });

        if close {
            open = false;
        }
        self.feedback.open = open;
        if edited && !sending {
            self.feedback.clear_result();
        }
        if send {
            self.send_feedback();
        }
    }
}
