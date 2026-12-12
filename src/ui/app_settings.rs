use egui::{Align2, RichText};

use crate::app::App;
use crate::theme;

use super::common::card_header;

fn shorten_update_notes(notes: &str) -> String {
    let cleaned = notes.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.chars().count() <= 220 {
        cleaned
    } else {
        format!("{}...", cleaned.chars().take(219).collect::<String>())
    }
}

impl App {
    /// App-level settings for Crafthost itself. The global top bar opens this
    /// window on every screen, so a manual update check never depends on
    /// selecting or configuring a Minecraft server.
    pub fn app_settings_dialog(&mut self, ctx: &egui::Context) {
        if !self.update.settings_open {
            return;
        }
        let mut close = false;
        egui::Window::new("Crafthost settings")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .default_width(660.0)
            .show(ctx, |ui| {
                ui.set_width(640.0);
                ui.label(
                    RichText::new(
                        "Settings for the whole app, not for one server. Changes are kept on this computer.",
                    )
                    .size(10.5)
                    .color(theme::muted()),
                );
                ui.add_space(6.0);
                theme::scroll_area(
                    ui,
                    egui::ScrollArea::vertical()
                        .max_height(430.0)
                        .auto_shrink([false, true]),
                    |ui| {
                        self.appearance_card(ui);
                        ui.add_space(8.0);
                        self.test_client_card(ui);
                        ui.add_space(8.0);
                        self.update_card(ui);
                        ui.add_space(8.0);
                        self.curseforge_card(ui);
                        ui.add_space(8.0);
                        self.feedback_card(ui);
                        ui.add_space(8.0);
                        about_card(ui);
                        ui.add_space(8.0);
                        self.java_cleanup_card(ui);
                    },
                );
                ui.add_space(8.0);
                if theme::ghost_button(ui, "Close").clicked() {
                    close = true;
                }
            });
        if close {
            self.update.settings_open = false;
        }
    }

    /// App-wide colour scheme. Both schemes use the same layout and widget
    /// sizes; only the palette table changes, for the desktop and terminal UI.
    fn appearance_card(&mut self, ui: &mut egui::Ui) {
        let mut chosen = self.cfg.color_scheme;
        let mut changed = false;
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            card_header(
                ui,
                "Appearance",
                "Colour scheme for the desktop app and terminal UI",
                |_| {},
            );
            ui.label(
                RichText::new(
                    "Amber is the warm default. Classic uses the old neutral surfaces and green accent. The layout stays the same.",
                )
                .size(10.5)
                .color(theme::muted()),
            );
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                for scheme in theme::ColorScheme::ALL {
                    let selected = scheme == chosen;
                    let response = if selected {
                        theme::primary_button(ui, scheme.label())
                    } else {
                        theme::ghost_button(ui, scheme.label())
                    };
                    if response.clicked() {
                        chosen = scheme;
                        changed = true;
                    }
                }
            });
        });
        if changed && chosen != self.cfg.color_scheme {
            self.cfg.color_scheme = chosen;
            self.cfg.save();
            theme::set_scheme(chosen);
            theme::install(ui.ctx());
            ui.ctx().request_repaint();
        }
    }

    /// The owner's own CurseForge API key. CurseForge forbids an app from
    /// downloading its files with an app-owned key, so each user brings a free
    /// key of their own. The value lives only in this local config file.
    fn curseforge_card(&mut self, ui: &mut egui::Ui) {
        let mut changed = false;
        let mut open_key_page = false;
        let mut clear = false;
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            card_header(
                ui,
                "CurseForge (optional)",
                "Your own free API key is needed for CurseForge files",
                |ui| {
                    if theme::ghost_button(ui, "Get a free key").clicked() {
                        open_key_page = true;
                    }
                },
            );
            ui.label(
                RichText::new(
                    "CurseForge does not allow an app to download its files with the app's own key. Each user must get a free key from their own CurseForge account. The key stays on this computer and is sent only to the CurseForge API.",
                )
                .size(10.5)
                .color(theme::muted()),
            );
            ui.add_space(4.0);
            changed |= theme::field(
                ui,
                "CurseForge API key",
                "Paste the key from your CurseForge account",
                &mut self.cfg.curseforge_api_key,
            )
            .changed();
            ui.label(
                RichText::new(
                    "Stored only in Crafthost's own data folder. It is never written to a log, never shipped with the app, and never sent anywhere except api.curseforge.com.",
                )
                .size(10.0)
                .color(theme::muted()),
            );
            if !self.cfg.curseforge_api_key.trim().is_empty()
                && theme::ghost_button(ui, "Remove saved key").clicked()
            {
                clear = true;
            }
        });
        if clear {
            self.cfg.curseforge_api_key.clear();
            changed = true;
        }
        if changed {
            self.cfg.curseforge_api_key = self.cfg.curseforge_api_key.trim().to_string();
            self.cfg.save();
        }
        if open_key_page {
            if let Err(error) = crate::join::open_url("https://console.curseforge.com/") {
                self.toast(error, true);
            }
        }
    }

    /// One global client command for Test join. Leaving it empty keeps the
    /// owner on Crafthost's own provisioned client; Crafthost never guesses a
    /// third-party launcher path or touches another launcher's folder.
    fn test_client_card(&mut self, ui: &mut egui::Ui) {
        let mut browse = false;
        let mut save = false;
        let mut changed = false;
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            card_header(
                ui,
                "Test join client",
                "Optional: launch a client you already signed in to",
                |ui| {
                    if theme::ghost_button(ui, "Browse").clicked() {
                        browse = true;
                    }
                },
            );
            ui.label(
                RichText::new(
                    "Leave both fields empty to use Crafthost's own downloaded test client. A path here is used exactly as given; Crafthost does not read, sign in to, or write another launcher's folder.",
                )
                .size(10.5)
                .color(theme::muted()),
            );
            ui.add_space(4.0);
            changed |= theme::field(
                ui,
                "Client executable",
                r"C:\path\to\your-launcher.exe",
                &mut self.cfg.join_client_path,
            )
            .changed();
            changed |= theme::field(
                ui,
                "Arguments",
                "--launch {version} --server {server} --port {port}",
                &mut self.cfg.join_client_args,
            )
            .changed();
            ui.label(
                RichText::new(
                    "Placeholders: {server}, {port}, {address}, {version}, {player}. The command is split into arguments without a shell.",
                )
                .size(10.0)
                .color(theme::muted()),
            );
            ui.add_space(4.0);
            if theme::primary_button(ui, "Save client settings").clicked() {
                save = true;
            }
            ui.label(
                RichText::new("Changes are saved automatically; this button just confirms them.")
                    .size(9.8)
                    .color(theme::muted()),
            );
        });
        if browse {
            if let Some(file) = rfd::FileDialog::new().pick_file() {
                self.cfg.join_client_path = file.display().to_string();
                changed = true;
            }
        }
        if save {
            self.cfg.join_client_path = self.cfg.join_client_path.trim().to_string();
            self.cfg.join_client_args = self.cfg.join_client_args.trim().to_string();
        }
        if changed || save {
            self.cfg.save();
        }
    }

    /// The Feedback entry in the app settings. It opens the small form that
    /// posts to the same route as the website; it is not a main sidebar tab.
    fn feedback_card(&mut self, ui: &mut egui::Ui) {
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            card_header(
                ui,
                "Feedback",
                "Send a bug, an idea or other feedback to the project owner",
                |ui| {
                    if theme::ghost_button(ui, "Write feedback").clicked() {
                        self.feedback.open = true;
                        self.update.settings_open = false;
                    }
                },
            );
            ui.label(
                RichText::new(
                    "The message goes to the project owner. No account is needed. Only what you type is sent; Crafthost adds no system details.",
                )
                .size(10.5)
                .color(theme::muted()),
            );
        });
    }

    /// The single app-update card. It is rendered only by
    /// `app_settings_dialog`, never by a server's Settings tab.
    fn update_card(&mut self, ui: &mut egui::Ui) {
        let updates_supported = crate::platform::app_updates_supported();
        let install_kind = crate::update::current_kind();
        let system_installer = install_kind.is_some_and(crate::update::kind_uses_system_installer);
        let install_command = self.update.ready.as_ref().and_then(|path| {
            install_kind.and_then(|kind| crate::update::install_command(kind, path))
        });
        let current = crate::update::current_version().to_string();
        let checking = self.update.check.running();
        let found = self.update.found.clone();
        let ready = self.update.ready.is_some();
        let skipped = found
            .as_ref()
            .is_some_and(|manifest| manifest.version == self.update.skipped);
        let blockers = self.update_blockers();
        let mut check = false;
        let mut download = false;
        let mut install = false;
        let mut defer = false;
        let mut skip: Option<bool> = None;
        let mut cancel_download = false;
        let mut copy_command = false;

        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            card_header(
                ui,
                "Updates",
                if updates_supported {
                    "Crafthost app updates, checked from the Crafthost site"
                } else {
                    "App updates are not available on this system"
                },
                |ui| {
                    if updates_supported
                        && theme::ghost_button(ui, "Check for updates").clicked()
                    {
                        check = true;
                    }
                },
            );
            if !updates_supported {
                ui.label(
                    RichText::new(
                        "This build has no in-app updater. Install a new Crafthost build from the download page when one is published.",
                    )
                    .size(11.0)
                    .color(theme::muted()),
                );
                return;
            }
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new("Current version")
                        .size(11.0)
                        .color(theme::muted()),
                );
                theme::chip(ui, &current, theme::accent());
                if !self.update.last_success.is_empty() {
                    ui.label(
                        RichText::new(format!("Updated to {}", self.update.last_success))
                            .size(11.0)
                            .color(theme::accent()),
                    );
                }
            });

            ui.add_space(4.0);
            if checking {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(
                        RichText::new("Checking the Crafthost site...")
                            .size(11.5)
                            .color(theme::muted()),
                    );
                });
            } else if let Some(error) = &self.update.error {
                let title = if self.update.error_title.is_empty() {
                    "Update failed"
                } else {
                    &self.update.error_title
                };
                ui.label(
                    RichText::new(format!("{title}: {error}"))
                        .size(11.0)
                        .color(theme::red()),
                );
                ui.label(
                    RichText::new(
                        "Crafthost keeps working offline. You can try the check again at any time.",
                    )
                    .size(10.5)
                    .color(theme::muted()),
                );
            } else if let Some(manifest) = &found {
                ui.label(
                    RichText::new(if ready && system_installer {
                        format!(
                            "Version {} is downloaded and SHA-256 verified. Open it with your system installer.",
                            manifest.version
                        )
                    } else if ready {
                        format!(
                            "Version {} is downloaded and SHA-256 verified. It is ready to install.",
                            manifest.version
                        )
                    } else {
                        format!(
                            "Version {} is available from the Crafthost site.",
                            manifest.version
                        )
                    })
                    .size(12.0)
                    .color(theme::text()),
                );
                if !manifest.notes.trim().is_empty() {
                    ui.label(
                        RichText::new(shorten_update_notes(&manifest.notes))
                            .size(10.5)
                            .color(theme::muted()),
                    );
                }
                if skipped {
                    ui.label(
                        RichText::new(
                            "This version is skipped for automatic offers. Manual checks still show it.",
                        )
                        .size(10.5)
                        .color(theme::muted()),
                    );
                }
            } else if self.update.checked {
                ui.label(
                    RichText::new("You're up to date.")
                        .size(11.5)
                        .color(theme::muted()),
                );
            } else {
                ui.label(
                    RichText::new("Not checked yet. Crafthost checks once on startup when online.")
                        .size(11.0)
                        .color(theme::muted()),
                );
            }

            if let Some(download) = &self.update.download {
                if let Ok(progress) = download.progress.lock() {
                    ui.add_space(4.0);
                    ui.add(
                        egui::ProgressBar::new(progress.fraction)
                            .desired_height(7.0)
                            .fill(theme::accent()),
                    );
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(&progress.message)
                                .size(10.5)
                                .color(theme::muted()),
                        );
                        if theme::ghost_button(ui, "Cancel download").clicked() {
                            cancel_download = true;
                        }
                    });
                }
            }

            if system_installer {
                ui.label(
                    RichText::new(
                        "The system package manager may ask for your administrator password. Crafthost never starts apt, dnf or zypper with root rights.",
                    )
                    .size(10.5)
                    .color(theme::muted()),
                );
            } else if !blockers.is_empty() {
                ui.label(
                    RichText::new(format!(
                        "An update must wait for {} to finish.",
                        blockers.join(", ")
                    ))
                    .size(10.5)
                    .color(theme::muted()),
                );
            } else {
                ui.label(
                    RichText::new(
                        "Running servers keep running while Crafthost installs the update and restarts. They reattach when Crafthost opens again.",
                    )
                    .size(10.5)
                    .color(theme::muted()),
                );
            }

            if found.is_some() {
                ui.add_space(2.0);
                ui.horizontal_wrapped(|ui| {
                    if ready && system_installer {
                        if theme::primary_button(ui, "Open installer").clicked() {
                            install = true;
                        }
                    } else if ready {
                        if theme::primary_button(ui, "Install and restart").clicked() {
                            install = true;
                        }
                        if theme::ghost_button(ui, "Update on exit").clicked() {
                            defer = true;
                        }
                    } else if self.update.download.is_none()
                        && theme::primary_button(ui, "Download update").clicked()
                    {
                        download = true;
                    }
                    if skipped {
                        if theme::ghost_button(ui, "Don't skip this version").clicked() {
                            skip = Some(false);
                        }
                    } else if theme::ghost_button(ui, "Skip this version").clicked() {
                        skip = Some(true);
                    }
                });
            }
            if let Some(command) = &install_command {
                ui.add_space(2.0);
                ui.label(
                    RichText::new("If the installer does not open, run this exact command:")
                        .size(10.5)
                        .color(theme::muted()),
                );
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(command)
                            .monospace()
                            .size(10.0)
                            .color(theme::text()),
                    );
                    if theme::ghost_button(ui, "Copy command").clicked() {
                        copy_command = true;
                    }
                });
            }
            ui.label(
                RichText::new(if system_installer {
                    "The package comes from the Crafthost site. Crafthost verifies its SHA-256 and hands it to your system installer. It never runs the package manager as root."
                } else {
                    "The update comes from the Crafthost site. Crafthost verifies the download's SHA-256 before offering it and never replaces this executable while it is running."
                })
                .size(10.0)
                .color(theme::muted()),
            );
        });

        if copy_command {
            if let Some(command) = &install_command {
                self.ctx.copy_text(command.clone());
                self.toast("Copied the update command.", false);
            }
        }

        if check {
            self.check_for_updates(true);
        }
        if download {
            self.begin_update_download();
        }
        if cancel_download {
            self.cancel_update_download();
        }
        if install {
            self.request_update_install();
        }
        if defer {
            self.request_update_on_exit();
        }
        if let Some(skipped) = skip {
            self.set_update_skipped(skipped);
        }
    }
}

/// The About area. It uses the package version and the one module that owns
/// the legal texts, so neither is copied into UI code. The terms open in this
/// window, not in a browser.
fn about_card(ui: &mut egui::Ui) {
    use crate::legal;
    use crate::version;

    theme::card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        card_header(
            ui,
            "About Crafthost",
            "Version and the short legal texts",
            |_ui| {},
        );
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(format!("Version {}", version::VERSION))
                    .size(11.0)
                    .color(theme::muted()),
            );
            ui.label(
                RichText::new(format!("Public name: {}", legal::PUBLIC_NAME))
                    .size(11.0)
                    .color(theme::muted()),
            );
        });
        ui.label(
            RichText::new(legal::LICENSE)
                .size(10.5)
                .color(theme::text()),
        );
        ui.label(
            RichText::new(legal::FOOTER)
                .size(10.5)
                .color(theme::muted()),
        );
        ui.add_space(4.0);
        // The three short cards sit side by side like the approved layout. The
        // legal texts stay collapsed; the notes for this version start open.
        ui.columns(3, |columns| {
            for (index, (title, text)) in [
                ("Terms of Use", legal::TERMS),
                ("Privacy Policy", legal::PRIVACY),
            ]
            .into_iter()
            .enumerate()
            {
                egui::CollapsingHeader::new(RichText::new(title).size(12.0).strong())
                    .id_salt(title)
                    .show(&mut columns[index], |ui| {
                        ui.label(RichText::new(text).size(10.5).color(theme::muted()));
                    });
            }
            if let Some(note) = crate::changelog::notes_for(crate::version::VERSION) {
                egui::CollapsingHeader::new(
                    RichText::new(format!("What's new in {}", note.version))
                        .size(12.0)
                        .strong(),
                )
                .id_salt("whats-new")
                .default_open(true)
                .show(&mut columns[2], |ui| {
                    for item in note.items {
                        ui.label(
                            RichText::new(format!("- {item}"))
                                .size(10.5)
                                .color(theme::muted()),
                        );
                    }
                });
            }
        });
    });
}
