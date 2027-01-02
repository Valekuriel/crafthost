use std::path::{Path, PathBuf};

use egui::{Align2, RichText};

use super::common::{card_header, dialog_auto_focus, help_text};

use crate::app::{App, DirectCreateRequest, JoinSource};
use crate::client_provision;
use crate::firewall;
use crate::join;
use crate::loader::ServerFlavor;
use crate::minecraft;
use crate::model::ServerConfig;
use crate::playit;
use crate::presets::{self, ServerPreset};
use crate::runtime::Status;
use crate::test_join::CheckResult;
use crate::theme;
use crate::world_import;

/// A version choice states whether Crafthost must download it. Availability in
/// a detected third-party launcher is shown too, but it never decides the list.
fn join_version_label(version: &str, ready: bool, launcher: Option<&str>) -> String {
    if ready {
        format!("{version} - ready in Crafthost")
    } else if let Some(launcher) = launcher {
        format!("{version} - in {launcher}")
    } else {
        format!("{version} - download needed")
    }
}

fn fallback_buttons(
    ui: &mut egui::Ui,
    official: Option<&Path>,
    address_available: bool,
    open_official: &mut bool,
    open_download: &mut bool,
) {
    ui.horizontal(|ui| {
        if address_available
            && official.is_some()
            && theme::ghost_button(ui, "Open official launcher").clicked()
        {
            *open_official = true;
        }
        if official.is_none() && theme::ghost_button(ui, "Get Minecraft").clicked() {
            *open_download = true;
        }
    });
}

impl App {
    /// Closable windows and overlays in the order they are drawn. Used to
    /// remember where focus came from and to close the topmost one with Escape.
    fn overlay_ids(&self) -> Vec<&'static str> {
        let mut ids = Vec::new();
        if self.wizard.open {
            ids.push("wizard");
        }
        if self.new.open {
            ids.push("new-server");
        }
        if self.java_setup.open {
            ids.push("java-setup");
        }
        if self.eula_prompt.is_some() {
            ids.push("eula");
        }
        if self.show_remove.is_some() {
            ids.push("remove");
        }
        if self
            .selected
            .as_ref()
            .and_then(|id| self.server_ui.get(id))
            .is_some_and(|state| state.confirm_restore.is_some())
        {
            ids.push("restore");
        }
        if !self.restore_failures.is_empty() {
            ids.push("restore-failure");
        }
        if self.firewall_prompt.is_some() {
            ids.push("firewall");
        }
        if self
            .selected
            .as_ref()
            .and_then(|id| self.server_ui.get(id))
            .is_some_and(|state| state.confirm_backup_delete.is_some())
        {
            ids.push("delete-backup");
        }
        if self.show_migration {
            ids.push("migration");
        }
        if self.show_switch_report {
            ids.push("switch-report");
        }
        if self.show_presets {
            ids.push("presets");
        }
        if self.show_multiworld {
            ids.push("multiworld");
        }
        if self.playit.setup.open {
            ids.push("playit-setup");
        }
        if self.update.settings_open {
            ids.push("app-settings");
        }
        if self.defender_confirm_open {
            ids.push("defender-confirm");
        }
        if self.users_ui.open {
            ids.push("users");
        }
        if self.nodes_ui.open {
            ids.push("nodes");
        }
        if self.users_ui.audit_open {
            ids.push("audit");
        }
        if self.feedback.open {
            ids.push("feedback");
        }
        if self.import_menu {
            ids.push("import-menu");
        }
        if self.import_pick.is_some() {
            ids.push("world-pick");
        }
        if self.java_runtimes_open {
            ids.push("java-runtimes");
        }
        if self.hub_open {
            ids.push("hub");
        }
        if self.whats_new_panel_shown() {
            ids.push("whats-new");
        }
        ids
    }

    /// Tracks the focus that opened each overlay. When the topmost overlay
    /// closes, focus returns to the control that opened it.
    pub(crate) fn sync_overlay_focus(&mut self, ctx: &egui::Context) {
        let list_key = egui::Id::new("crafthost-overlay-list");
        let stack_key = egui::Id::new("crafthost-overlay-focus-stack");
        let current = self.overlay_ids();
        let previous = ctx
            .data(|data| data.get_temp::<Vec<&'static str>>(list_key))
            .unwrap_or_default();
        if current == previous {
            return;
        }
        let common = previous
            .iter()
            .zip(current.iter())
            .take_while(|(a, b)| a == b)
            .count();
        let mut stack = ctx
            .data(|data| data.get_temp::<Vec<egui::Id>>(stack_key))
            .unwrap_or_default();
        if common < previous.len() {
            let mut restore = None;
            for _ in common..previous.len() {
                restore = stack.pop();
            }
            if let Some(current) = ctx.memory(|memory| memory.focused()) {
                ctx.memory_mut(|memory| memory.surrender_focus(current));
            }
            if let Some(id) = restore {
                if id != egui::Id::NULL {
                    ctx.memory_mut(|memory| memory.request_focus(id));
                }
            }
        }
        for _ in common..current.len() {
            let focused = ctx
                .memory(|memory| memory.focused())
                .unwrap_or(egui::Id::NULL);
            stack.push(focused);
        }
        ctx.data_mut(|data| {
            data.insert_temp(list_key, current);
            data.insert_temp(stack_key, stack);
        });
    }

    /// Escape closes the topmost dialog or overlay. Returns true when one was
    /// open. Blocking sign-in, lock and password-change screens stay open.
    pub fn close_top_overlay(&mut self) -> bool {
        if self.whats_new_panel_shown() {
            self.close_whats_new();
            return true;
        }
        if self.startup.terms_open {
            self.dismiss_terms();
            return true;
        }
        if self.hub_open {
            self.hub_open = false;
            return true;
        }
        if self.java_runtimes_open {
            self.java_runtimes_open = false;
            self.java_runtimes_remove_confirm = None;
            return true;
        }
        if self.import_pick.take().is_some() {
            return true;
        }
        if self.import_menu {
            self.import_menu = false;
            return true;
        }
        if self.feedback.open {
            self.feedback.open = false;
            return true;
        }
        if self.users_ui.audit_open {
            self.users_ui.audit_open = false;
            return true;
        }
        if self.nodes_ui.open {
            self.nodes_ui.open = false;
            return true;
        }
        if self.users_ui.open {
            let users = &mut self.users_ui;
            if users.confirm_delete.take().is_some()
                || users.password_for.take().is_some()
                || users.rename_for.take().is_some()
                || users.confirm_transfer.take().is_some()
                || users.share_user.take().is_some()
            {
                return true;
            }
            self.users_ui.open = false;
            return true;
        }
        if self.defender_confirm_open {
            self.defender_confirm_open = false;
            self.defender_error = None;
            return true;
        }
        if self.update.settings_open {
            self.update.settings_open = false;
            return true;
        }
        if self.playit.setup.open {
            if self.playit.setup.active {
                self.playit.cancel_setup();
            } else {
                self.playit.setup.open = false;
            }
            return true;
        }
        if self.show_multiworld {
            self.show_multiworld = false;
            return true;
        }
        if self.show_presets {
            self.show_presets = false;
            return true;
        }
        if self.show_switch_report {
            self.show_switch_report = false;
            return true;
        }
        if self.show_migration {
            self.show_migration = false;
            return true;
        }
        if let Some(id) = self.selected.clone() {
            if let Some(state) = self.server_ui.get_mut(&id) {
                if state.confirm_backup_delete.take().is_some() {
                    return true;
                }
            }
        }
        if self.firewall_prompt.take().is_some() {
            return true;
        }
        if !self.restore_failures.is_empty() {
            self.restore_failures.remove(0);
            return true;
        }
        if let Some(id) = self.selected.clone() {
            if let Some(state) = self.server_ui.get_mut(&id) {
                if state.confirm_restore.take().is_some() {
                    return true;
                }
            }
        }
        if self.show_remove.take().is_some() {
            return true;
        }
        if self.eula_prompt.take().is_some() {
            return true;
        }
        if self.new.open {
            if self.new.pending.is_some() {
                if let Some(pending) = self.new.pending.as_ref() {
                    pending
                        .cancel
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                    if let Ok(mut progress) = pending.progress.lock() {
                        progress.message = "Cancelling after the current step...".to_string();
                    }
                }
            } else {
                self.new.open = false;
            }
            return true;
        }
        if self.java_setup.open {
            let running = self
                .jobs
                .iter()
                .any(|job| matches!(&job.kind, crate::app::JobKind::Java { .. }) && !job.finished);
            if running {
                self.java_setup
                    .cancel
                    .store(true, std::sync::atomic::Ordering::SeqCst);
            }
            self.java_setup.open = false;
            return true;
        }
        if self.wizard.open {
            self.wizard.open = false;
            self.open_settings_after_create = false;
            return true;
        }
        false
    }

    pub fn dialogs(&mut self, ctx: &egui::Context) {
        self.wizard_dialog(ctx);
        self.new_server_dialog(ctx);
        // Draw the managed-Java progress after New Server so its Cancel/Retry
        // dialog is never hidden behind the form that opened it.
        self.java_setup_dialog(ctx);
        self.eula_dialog(ctx);
        self.remove_dialog(ctx);
        self.restore_dialog(ctx);
        self.restore_failure_dialog(ctx);
        self.firewall_dialog(ctx);
        self.delete_backup_dialog(ctx);
        self.setup_dialogs(ctx);
        self.playit_setup_dialog(ctx);
        self.app_settings_dialog(ctx);
        self.defender_confirm_dialog(ctx);
        self.users_dialog(ctx);
        let nodes = self.nodes_dialog_data();
        self.nodes_dialog(ctx, nodes);
        self.node_connect_dialog(ctx);
        self.notifications_dialog(ctx);
        self.move_server_dialog(ctx);
        self.audit_dialog(ctx);
        self.feedback_dialog(ctx);
        self.import_menu_dialog(ctx);
        self.world_pick_dialog(ctx);
        self.java_runtimes_dialog(ctx);
        self.hub_dialog(ctx);
    }

    /// The top-bar "N runtimes" panel. It shows only runtime folders that
    /// passed inspection, names the servers that use each one, and allows a
    /// shared cache with no users to be removed. A runtime in a server folder
    /// belongs to that server and is never offered for deletion here.
    fn java_runtimes_dialog(&mut self, ctx: &egui::Context) {
        if !self.java_runtimes_open {
            return;
        }
        let entries = self.java_runtimes.clone();
        let mut open = true;
        let mut close = false;
        let mut delete_major = None;
        egui::Window::new("Java runtimes")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .default_width(theme::dialog_width(ctx, 560.0))
            .show(ctx, |ui| {
                ui.set_width(theme::dialog_content_width(ui, 540.0));
                ui.label(
                    RichText::new(
                        "These are the Java runtimes that really exist in Crafthost's folders. \
                         The count in the top bar is the runtime builds your servers use, \
                         counted once; this list also shows shared download caches.",
                    )
                    .size(11.5)
                    .color(theme::muted()),
                );
                help_text(
                    ui,
                    "Shared cache entries are never launched; servers copy from them. Server-folder copies belong to one server. In use means a server config points at that copy.",
                );
                ui.add_space(4.0);
                self.java_cleanup_section(ui);
                ui.add_space(6.0);
                if entries.is_empty() {
                    ui.label(
                        RichText::new("No Java runtime folders were found.")
                            .size(12.0)
                            .color(theme::muted()),
                    );
                }
                theme::scroll_area(ui, egui::ScrollArea::vertical().max_height(380.0), |ui| {
                    for entry in &entries {
                        egui::Frame::new()
                            .fill(theme::card_color())
                            .corner_radius(egui::CornerRadius::ZERO)
                            .inner_margin(10)
                            .show(ui, |ui| {
                                ui.set_width(theme::dialog_content_width(ui, 510.0));
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(format!("Java {}", entry.major()))
                                            .size(13.5)
                                            .strong(),
                                    );
                                    if entry.shared {
                                        theme::chip(ui, "Shared cache", theme::blue());
                                    } else {
                                        theme::chip(ui, "Server folder", theme::accent());
                                    }
                                    if !entry.users.is_empty() {
                                        theme::chip(ui, "In use", theme::accent());
                                    }
                                });
                                let release = entry.info.manifest.release.trim();
                                if !release.is_empty() {
                                    ui.label(
                                        RichText::new(release).size(11.0).color(theme::text()),
                                    );
                                }
                                ui.label(
                                    RichText::new(entry.display_path())
                                        .size(10.5)
                                        .color(theme::muted()),
                                );
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(format!(
                                            "{} on disk",
                                            App::format_disk(entry.disk_bytes())
                                        ))
                                        .size(10.5)
                                        .color(theme::muted()),
                                    );
                                    if entry.users.is_empty() {
                                        ui.label(
                                            RichText::new("Not used by a server")
                                                .size(10.5)
                                                .color(theme::muted()),
                                        );
                                    } else {
                                        ui.label(
                                            RichText::new(format!(
                                                "Used by {}",
                                                entry.users.join(", ")
                                            ))
                                            .size(10.5)
                                            .color(theme::text()),
                                        );
                                    }
                                });
                                if entry.shared && entry.users.is_empty() {
                                    if self.java_runtimes_remove_confirm == Some(entry.major()) {
                                        ui.label(
                                            RichText::new(
                                                "Delete this shared cache? The next install \
                                                     downloads it again.",
                                            )
                                            .size(10.5)
                                            .color(theme::accent()),
                                        );
                                        ui.horizontal(|ui| {
                                            if theme::danger_button(ui, "Delete cache").clicked() {
                                                delete_major = Some(entry.major());
                                            }
                                            if theme::ghost_button(ui, "Keep it").clicked() {
                                                self.java_runtimes_remove_confirm = None;
                                            }
                                        });
                                    } else if theme::ghost_button(ui, "Delete...").clicked() {
                                        self.java_runtimes_remove_confirm = Some(entry.major());
                                    }
                                }
                            });
                        ui.add_space(6.0);
                    }
                });
                ui.add_space(4.0);
                let response = theme::ghost_button(ui, "Close");
                dialog_auto_focus(ctx, "java-runtimes-close", &response);
                if response.clicked() {
                    close = true;
                }
            });
        if let Some(major) = delete_major {
            self.java_runtimes_remove_confirm = None;
            self.remove_java_cache(major);
            self.refresh_java_runtimes();
        }
        if close || !open {
            self.java_runtimes_open = false;
        }
    }

    fn playit_setup_dialog(&mut self, ctx: &egui::Context) {
        if !self.playit.setup.open {
            return;
        }
        let progress = self.playit.setup.progress();
        let linked = self.playit.linked();
        let active = self.playit.setup.active;
        let url = progress
            .code
            .as_ref()
            .map(|code| format!("https://playit.gg/claim/{code}"));
        let mut close = false;
        let mut retry = false;
        let mut cancel = false;
        let mut relink = false;
        let mut open_claim = false;
        let mut copy_claim = false;
        let mut open_dashboard = false;
        if progress.phase == crate::playit::ClaimPhase::WaitingForUserVisit
            && progress.code.is_some()
            && self.playit.setup.claim_opened != progress.code
        {
            if let Some(url) = &url {
                if crate::join::open_url(url).is_ok() {
                    self.playit.setup.claim_opened = progress.code.clone();
                    self.toast("Opened the playit.gg claim page in your browser.", false);
                }
            }
        }
        egui::Window::new("playit.gg setup")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .default_width(theme::dialog_width(ctx, 500.0))
            .show(ctx, |ui| {
                ui.set_width(theme::dialog_content_width(ui, 480.0));
                ui.label(RichText::new("playit.gg invite relay").size(18.0).strong());
                ui.label(
                    RichText::new(format!(
                        "One claim per {}. Crafthost asks playit.gg for a code, opens the claim page, \
                         waits for your approval, then stores the agent secret with {}. You never edit \
                         a config file.",
                        crate::platform::account_user(),
                        crate::platform::secret_storage_label()
                    ))
                    .size(10.5)
                    .color(theme::muted()),
                );
                if let Some(error) = &self.playit.secret_error {
                    ui.label(RichText::new(error).size(10.5).color(theme::red()));
                }
                ui.add_space(8.0);
                if let Some(code) = &progress.code {
                    theme::inset().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(
                            RichText::new("CLAIM CODE")
                                .size(10.5)
                                .strong()
                                .color(theme::muted()),
                        );
                        ui.label(
                            RichText::new(code)
                                .monospace()
                                .size(22.0)
                                .strong()
                                .color(theme::accent()),
                        );
                        if let Some(url) = &url {
                            ui.label(RichText::new(url).monospace().size(11.0));
                        }
                        ui.horizontal_wrapped(|ui| {
                            if theme::primary_button(ui, "Open claim page in browser").clicked() {
                                open_claim = true;
                            }
                            if theme::ghost_button(ui, "Copy claim link").clicked() {
                                copy_claim = true;
                            }
                        });
                        ui.label(
                            RichText::new(
                                "Crafthost opens this page for you. If it did not open, choose Open claim page in browser or copy the link.",
                            )
                            .size(10.0)
                            .color(theme::muted()),
                        );
                    });
                    ui.add_space(4.0);
                }
                ui.horizontal(|ui| {
                    if progress.phase.is_waiting() {
                        ui.spinner();
                    }
                    ui.label(
                        RichText::new(progress.phase.label())
                            .size(12.0)
                            .strong()
                            .color(if progress.phase == crate::playit::ClaimPhase::Error {
                                theme::red()
                            } else if progress.phase == crate::playit::ClaimPhase::Linked {
                                theme::accent()
                            } else {
                                theme::text()
                            }),
                    );
                });
                if !progress.note.is_empty() {
                    ui.label(
                        RichText::new(&progress.note)
                            .size(10.5)
                            .color(if progress.phase == crate::playit::ClaimPhase::Error {
                                theme::red()
                            } else {
                                theme::muted()
                            }),
                    );
                }
                if progress.phase.is_waiting() {
                    ui.add(
                        egui::ProgressBar::new(progress.percent.clamp(0.0, 1.0))
                            .desired_height(6.0)
                            .fill(theme::accent()),
                    );
                    ui.label(
                        RichText::new(
                            "Keep this window open until playit.gg shows approval. The browser and this app both need to reach playit.gg.",
                        )
                        .size(10.0)
                        .color(theme::muted()),
                    );
                }
                if linked && !active {
                    ui.label(
                        RichText::new(
                            "Linked. playit.gg starts automatically with the first invite-enabled server. Free accounts get 4 port allocations and global routing; Premium raises this to 16 ports, adds regional tunnels and more agents. Raw TCP requires Premium.",
                        )
                        .size(10.5)
                        .color(theme::accent()),
                    );
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if active {
                        let response = theme::ghost_button(ui, "Cancel setup");
                        dialog_auto_focus(ctx, "playit-cancel", &response);
                        if response.clicked() {
                            cancel = true;
                        }
                    } else if progress.phase == crate::playit::ClaimPhase::Error {
                        let response = theme::primary_button(ui, "Retry");
                        dialog_auto_focus(ctx, "playit-retry", &response);
                        if response.clicked() {
                            retry = true;
                        }
                    } else {
                        let response = theme::ghost_button(ui, "Close");
                        dialog_auto_focus(ctx, "playit-close", &response);
                        if response.clicked() {
                            close = true;
                        }
                    }
                });
                if linked && !active && theme::ghost_button(ui, "Link a different playit.gg account").clicked() {
                    relink = true;
                }
                if theme::ghost_button(ui, "Open Playit dashboard").clicked() {
                    open_dashboard = true;
                }
            });
        if open_claim {
            if let Some(url) = url.clone() {
                if let Err(error) = crate::join::open_url(&url) {
                    self.toast(error, true);
                }
            }
        }
        if copy_claim {
            if let Some(url) = url {
                ctx.copy_text(url);
                self.toast("Claim link copied.", false);
            }
        }
        if open_dashboard {
            if let Err(error) = crate::join::open_url("https://playit.gg/account/tunnels") {
                self.toast(error, true);
            }
        }
        if retry {
            self.playit.begin_setup();
        }
        if relink {
            self.relink_playit();
        }
        if cancel {
            self.playit.cancel_setup();
        }
        if close {
            self.playit.setup.open = false;
        }
    }

    fn java_setup_dialog(&mut self, ctx: &egui::Context) {
        if !self.java_setup.open {
            return;
        }
        let running_job = self
            .jobs
            .iter()
            .find(|job| matches!(&job.kind, crate::app::JobKind::Java { .. }) && !job.finished);
        let (fraction, message) = running_job
            .and_then(|job| {
                job.progress
                    .lock()
                    .ok()
                    .map(|progress| (progress.fraction, progress.message.clone()))
            })
            .unwrap_or((if self.java_setup.done { 1.0 } else { 0.0 }, String::new()));
        let running = running_job.is_some();
        let error = self.java_setup.error.clone().map(|error| {
            let error = crate::redact::text(&error);
            if error.to_ascii_lowercase().contains("cancelled") {
                "Download cancelled. No runtime was left behind. Press Retry download to try again."
                    .to_string()
            } else {
                error
            }
        });
        let done = self.java_setup.done;
        let installed = self.java_setup.installed.clone();
        let major = self.java_setup.major;
        let targeted_server = self.java_setup.server_id.clone();
        let mut cancel = false;
        let mut retry = false;
        let mut close = false;
        egui::Window::new("Install Java runtime")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .default_width(theme::dialog_width(ctx, 480.0))
            .show(ctx, |ui| {
                ui.set_width(theme::dialog_content_width(ui, 460.0));
                ui.label(
                    RichText::new(format!(
                        "{} {major}",
                        crate::platform::java::provider_label()
                    ))
                        .size(15.0)
                        .strong(),
                );
                ui.label(
                    RichText::new(if cfg!(target_os = "android") {
                        if targeted_server.is_some() {
                            "The Android OpenJDK build supplies the runtime and its published SHA-256. \
                             Crafthost downloads once into a hidden staging folder, verifies the archive, \
                             then copies the verified runtime into this server's folder. Other servers \
                             needing the same major reuse that copy without downloading again."
                        } else {
                            "The Android OpenJDK build supplies the runtime and its published SHA-256. \
                             Crafthost verifies the archive and keeps one shared download. The first Start \
                             copies it into the target server's folder; no system Java is installed."
                        }
                    } else if targeted_server.is_some() {
                        "The official Adoptium API supplies the JDK and its published SHA-256. \
                         Crafthost downloads once into a hidden staging folder, verifies the archive, \
                         then copies the verified runtime into this server's folder. Other servers \
                         needing the same major reuse that copy without downloading again."
                    } else {
                        "The official Adoptium API supplies the JDK and its published SHA-256. \
                         Crafthost verifies the archive and keeps one shared download. The first Start \
                         copies it into the target server's folder; no system Java is installed."
                    })
                    .size(11.0)
                    .color(theme::muted()),
                );
                ui.add_space(8.0);
                if running {
                    ui.add(
                        egui::ProgressBar::new(fraction)
                            .desired_height(8.0)
                            .fill(theme::accent()),
                    );
                    ui.label(
                        RichText::new(if message.is_empty() {
                            "Preparing the download..."
                        } else {
                            &message
                        })
                        .size(11.0)
                        .color(theme::muted()),
                    );
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new("Cancel is safe while downloading or unpacking; a cancelled install leaves no runtime behind.")
                            .size(10.5)
                            .color(theme::muted()),
                    );
                    let response = theme::ghost_button(ui, "Cancel download");
                    dialog_auto_focus(ctx, "java-setup-cancel", &response);
                    if response.clicked() {
                        cancel = true;
                    }
                } else if done {
                    ui.label(
                        RichText::new(if targeted_server.is_some() {
                            "Java is verified and ready for this server."
                        } else {
                            "Java is verified in the shared cache; the first Start copies it into the server folder."
                        })
                        .size(12.0)
                        .color(theme::accent()),
                    );
                    if let Some(path) = &installed {
                        ui.label(
                            RichText::new(path.to_string_lossy())
                                .size(10.0)
                                .color(theme::muted()),
                        );
                    }
                    ui.add_space(6.0);
                    let response = theme::primary_button(ui, "Close");
                    dialog_auto_focus(ctx, "java-setup-close", &response);
                    if response.clicked() {
                        close = true;
                    }
                } else {
                    if let Some(error) = &error {
                        ui.label(RichText::new(error).size(11.0).color(theme::red()));
                        ui.add_space(4.0);
                    } else {
                        ui.label(
                            RichText::new("The runtime is not installed yet.")
                                .size(11.0)
                                .color(theme::muted()),
                        );
                    }
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        let response = theme::primary_button(ui, "Retry download");
                        dialog_auto_focus(ctx, "java-setup-retry", &response);
                        if response.clicked() {
                            retry = true;
                        }
                        if theme::ghost_button(ui, "Close").clicked() {
                            close = true;
                        }
                    });
                    ui.add_space(4.0);
                    ui.hyperlink_to(
                        RichText::new(if cfg!(target_os = "android") {
                            "Get Java manually from the Android OpenJDK build"
                        } else {
                            "Get Java manually from Adoptium"
                        })
                            .color(theme::accent())
                            .underline(),
                        crate::platform::java::manual_download_url(),
                    );
                }
            });
        if cancel {
            self.java_setup
                .cancel
                .store(true, std::sync::atomic::Ordering::SeqCst);
            self.ctx.request_repaint();
        }
        if close && !running {
            self.java_setup.open = false;
        }
        if retry {
            let targeted = self.java_setup.server_id.clone();
            self.java_setup.open = false;
            if targeted.is_some() {
                self.retry_java_install(major);
            } else {
                self.install_java_shared(major);
            }
        }
    }

    /// Test join is a tab in the server view, not a window. The content is the
    /// same join flow; leaving the tab cancels a pending download like closing
    /// the old window did.
    pub fn join_tab(&mut self, ui: &mut egui::Ui, id: &str) {
        if !self.can_control_server(id) {
            self.toast("You have view-only access to this server.", true);
            return;
        }
        if !self.join.open || self.join.server.as_deref() != Some(id) {
            self.open_join(id);
        }
        self.join.open = true;
        theme::scroll_area(
            ui,
            egui::ScrollArea::vertical().auto_shrink([false, false]),
            |ui| self.join_content(ui, id.to_string()),
        );
    }

    fn join_content(&mut self, ui: &mut egui::Ui, id: String) {
        let ctx = ui.ctx().clone();
        self.join.server = Some(id.clone());
        let Some(cfg) = self.cfg.find(&id).cloned() else {
            return;
        };
        // Ask playit for the account status and tunnel count once when Test
        // join opens. The answer is a warning, never a start blocker.
        self.playit.probe_account();
        // The version catalog is loaded lazily: a status-only dialog never
        // starts a Mojang request, and switching to the Crafthost client loads
        // it on the next frame.
        if self.join.source == JoinSource::Crafthost {
            self.ensure_join_versions(
                ServerFlavor::from_software(&cfg.software).unwrap_or_default(),
            );
        }

        let status = self.status_of(&id);
        let address = self.join_address(&id);
        let clients = self.join.detection.clients.clone();
        let mut selected_client = self
            .join
            .selected_client
            .min(clients.len().saturating_sub(1));
        let client = clients.get(selected_client).cloned();
        let no_launchable_instances = client
            .as_ref()
            .is_none_or(|client| client.instances.is_empty());
        let mut client_changed = false;
        let official = self.join.detection.official.clone();
        let installed = self.join.installed.clone();
        let installed_error = self
            .join
            .installed_error
            .clone()
            .map(|error| crate::redact::text(&error));
        let installed_scanning = self.join.installed_scan.running();
        let mut disabled_keys = self.cfg.join_disabled_clients.clone();
        let mut selected_installed = self.join.selected_installed.clone();
        let mut installed_toggle: Option<(String, bool)> = None;
        let mut refresh_clients = false;
        let pending = self.join.pending;
        let error = self
            .join
            .error
            .clone()
            .map(|error| crate::redact::text(&error));
        let check = self.join.check.result().cloned();
        let checking = self.join.check.is_running();
        let mut source = self.join.source;
        let mut source_picked = false;
        let mut version = self.join.version.clone();
        let versions = self.join.versions.clone();
        let versions_error = self
            .join_versions_error
            .clone()
            .map(|error| crate::redact::text(&error));
        let versions_loading = self.join_versions.running();
        let job_running = self.join.job.running;
        let job_step = self.join.job.step.clone();
        let job_fraction = self.join.job.fraction;
        let job_error = self.join.job.error.clone();
        let launched = self.join.launched.clone();
        let client_running = self.join.client.is_some();
        let custom_set = !self.cfg.join_client_path.trim().is_empty();
        let online_mode = self.join_requires_account(&cfg);
        let proxy = ServerFlavor::from_software(&cfg.software)
            .map(|flavor| flavor.is_proxy())
            .unwrap_or(false);
        let loader_flavor =
            ServerFlavor::from_software(&cfg.software).filter(|flavor| flavor.needs_loader());
        let client_root = client_provision::client_root();
        let catalog_ready = !versions.is_empty();
        let mut cancel_job = false;
        let mut retry_job = false;
        let mut stop_client = false;
        let mut open_settings = false;
        let mut retry_versions = false;
        let mut delete_client = false;
        let mut selected_instance = self.join.selected_instance.clone();
        let mut copy = false;
        let mut refresh = false;
        let mut start_and_join = false;
        let mut launch = false;
        let mut cancel_pending = false;
        let mut open_official = false;
        let mut open_download = false;
        let mut check_status = false;
        let mut tunnel_toggle = cfg.tunnel_enabled;
        let mut tunnel_provider = if crate::tunnel::playit_supported() {
            cfg.tunnel_provider
        } else {
            crate::model::TunnelProvider::Pinggy
        };
        let mut playit_tunnel = cfg.playit_tunnel;
        let mut tunnel_fallback = cfg.tunnel_fallback;
        let mut playit_bedrock = cfg.playit_bedrock;
        let mut bedrock_port = cfg.bedrock_port;
        let mut bedrock_port_changed = false;
        let mut copy_tunnel = false;
        let mut copy_playit_fallback = false;
        let mut copy_playit_bedrock = false;
        let mut open_playit_setup = false;
        let mut open_playit_dashboard = false;
        let mut open_playit_verification = false;
        let mut check_playit_account = false;
        let mut relink_playit = false;
        let mut retry_tunnel = false;
        let mut use_pinggy = false;
        let mut use_minecraft_java = false;
        let mut open_playit_plans = false;
        let mut allow_firewall = false;
        let can_check_status = matches!(status, Status::Starting | Status::Running);
        let tunnel_address = self.tunnel_address(&id);
        let playit_server = self.playit_servers.get(&id).cloned();
        let java_server = playit::is_java_game_server(&cfg.software);
        let bedrock_server = playit::is_bedrock_server(&cfg.software);
        let playit_linked = self.playit.linked();
        let playit_installed = self.playit.agent_installed();
        let playit_state = self.playit.account_state();
        let playit_account_error = self.playit.account_error.clone();
        let pinggy_expiry = self.pinggy_expiry(&id);
        let tunnel_error = self
            .tunnel_errors
            .get(&id)
            .cloned()
            .or_else(|| self.tunnels.get(&id).and_then(|tunnel| tunnel.error()));
        let port = self
            .server_ui
            .get(&id)
            .and_then(|ui| ui.started_port)
            .unwrap_or_else(|| minecraft::Properties::load(&cfg.dir).port());
        let lan = join::lan_address()
            .and_then(|host| join::address_for(&host, port))
            .unwrap_or_else(|| "No LAN address detected".to_string());
        let required_java = crate::loader::required_java_for_game(&cfg.version);
        let firewall_java = self.java_for(&cfg, Some(required_java));
        let invite_note = if !cfg.tunnel_enabled {
            "off"
        } else {
            match cfg.tunnel_provider {
                crate::model::TunnelProvider::Playit => match playit_state {
                    crate::playit::AccountState::EmailNotVerified => {
                        "playit.gg linked - email not verified"
                    }
                    crate::playit::AccountState::NoTunnel => "playit.gg linked - no tunnel yet",
                    crate::playit::AccountState::TunnelPresent => {
                        "playit.gg linked - tunnel present"
                    }
                    crate::playit::AccountState::Unknown => "playit.gg linked - checking account",
                    crate::playit::AccountState::NotLinked => "playit.gg not linked",
                },
                crate::model::TunnelProvider::Pinggy => "Pinggy quick tunnel",
            }
        };

        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Test join").size(18.0).strong());
            theme::chip(ui, status.label(), status.color());
            if status == Status::Running {
                theme::chip(ui, "ready for players", theme::accent());
            }
            let limit = if theme::is_mobile(ui.ctx()) { 36 } else { 90 };
            let shown = if cfg.name.chars().count() > limit {
                let mut short: String = cfg.name.chars().take(limit - 3).collect();
                short.push_str("...");
                short
            } else {
                cfg.name.clone()
            };
            let name = ui.label(RichText::new(&shown).size(10.5).color(theme::muted()));
            if shown != cfg.name {
                name.on_hover_text(&cfg.name);
            }
        });
        ui.label(
                    RichText::new(
                        "Check status pings the Minecraft status endpoint only. Test join launches a client for verification. Crafthost can download its own test client for the version you choose, so it does not depend on another launcher.",
                    )
                    .size(10.5)
                    .color(theme::muted()),
                );
        ui.add_space(4.0);

        // On phones the two cards stack in one full-width column so the
        // address, picker and buttons never share a 393 dp screen side by side.
        let single = theme::is_mobile(ui.ctx());
        let column_width = if single {
            ui.available_width()
        } else {
            join_column_width(ui)
        };
        ui.columns(if single { 1 } else { 2 }, |cols| {
            {
                let ui = &mut cols[0];
                join_card(
                    ui,
                    column_width,
                    "Server address",
                    |_| "the address friends use".to_string(),
                    |ui| {
                        match &address {
                            Some(address) => {
                                ui.label(
                                    RichText::new(address)
                                        .monospace()
                                        .size(20.0)
                                        .strong()
                                        .color(theme::text()),
                                );
                            }
                            None => {
                                ui.label(
                                    RichText::new("Set server-port in Settings first.")
                                        .size(12.0)
                                        .color(theme::accent()),
                                );
                            }
                        }
                        if address.is_some() {
                            ui.add_space(4.0);
                            ui.horizontal_wrapped(|ui| {
                                let copy_button = if no_launchable_instances {
                                    theme::primary_button(ui, "Copy address")
                                } else {
                                    theme::ghost_button(ui, "Copy address")
                                };
                                if copy_button.clicked() {
                                    copy = true;
                                }
                                if can_check_status
                                    && theme::ghost_button(ui, "Check status").clicked()
                                {
                                    check_status = true;
                                }
                            });
                        }
                        if address.is_some() && !can_check_status {
                            ui.label(
                                RichText::new("Start the server to check its status.")
                                    .size(10.5)
                                    .color(theme::muted()),
                            );
                        }
                        if checking || check.is_some() {
                            ui.add_space(4.0);
                            theme::inset().show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                if checking && address.is_some() {
                                    ui.horizontal(|ui| {
                                        ui.spinner();
                                        ui.label(
                                            RichText::new(
                                                "Pinging the Minecraft status endpoint...",
                                            )
                                            .size(11.0)
                                            .color(theme::muted()),
                                        );
                                    });
                                } else if let Some(result) = &check {
                                    match result {
                                        CheckResult::Online(status) => {
                                            ui.horizontal(|ui| {
                                                theme::chip(ui, "Status online", theme::accent());
                                                ui.label(
                                                    RichText::new(format!(
                                                        "Minecraft responded in {} ms",
                                                        status.latency_ms
                                                    ))
                                                    .size(11.0)
                                                    .color(theme::muted()),
                                                );
                                            });
                                            ui.label(
                                                RichText::new(format!("MOTD - {}", status.motd))
                                                    .size(11.0)
                                                    .color(theme::text()),
                                            );
                                            let version = status
                                                .version_name
                                                .as_deref()
                                                .unwrap_or("unknown version");
                                            let protocol = status
                                                .protocol
                                                .map(|protocol| format!("protocol {protocol}"))
                                                .unwrap_or_else(|| "protocol unknown".to_string());
                                            ui.label(
                                                RichText::new(format!(
                                                    "Version - {version} ({protocol})"
                                                ))
                                                .size(11.0)
                                                .color(theme::muted()),
                                            );
                                            let players = match (
                                                status.players_online,
                                                status.players_max,
                                            ) {
                                                (Some(online), Some(max)) => {
                                                    format!("Players - {online}/{max}")
                                                }
                                                (Some(online), None) => {
                                                    format!("Players - {online}")
                                                }
                                                _ => "Players - unknown".to_string(),
                                            };
                                            ui.label(
                                                RichText::new(players)
                                                    .size(11.0)
                                                    .color(theme::muted()),
                                            );
                                        }
                                        CheckResult::Offline(error) => {
                                            theme::chip(ui, "Status offline", theme::accent());
                                            ui.label(
                                                RichText::new(format!(
                                                    "Status check failed - {}",
                                                    error.label()
                                                ))
                                                .size(10.5)
                                                .color(theme::muted()),
                                            );
                                            ui.label(
                                                RichText::new(&error.detail)
                                                    .size(10.5)
                                                    .color(theme::muted()),
                                            );
                                        }
                                    }
                                }
                            });
                        }
                    },
                    None::<fn(&mut egui::Ui, ())>,
                );
            }
            {
                let ui = &mut cols[if single { 0 } else { 1 }];
                join_card(
                    ui,
                    column_width,
                    "Invite friends",
                    |_| invite_note.to_string(),
                    |ui| {
                    ui.horizontal(|ui| {
                        if crate::tunnel::playit_supported()
                            && theme::ghost_button(ui, "Open Playit dashboard").clicked()
                        {
                            open_playit_dashboard = true;
                        }
                        if playit_linked
                            && playit_installed
                            && theme::ghost_button(ui, "Re-link playit.gg").clicked()
                        {
                            relink_playit = true;
                        }
                    });
                    ui.checkbox(&mut tunnel_toggle, "Invite friends without port forwarding");
                    if tunnel_toggle {
                        ui.horizontal_wrapped(|ui| {
                            if crate::tunnel::playit_supported() {
                                ui.radio_value(
                                    &mut tunnel_provider,
                                    crate::model::TunnelProvider::Playit,
                                    "playit.gg - stays up",
                                );
                            }
                            if crate::tunnel::pinggy_supported() {
                                ui.radio_value(
                                    &mut tunnel_provider,
                                    crate::model::TunnelProvider::Pinggy,
                                    "Pinggy quick tunnel - 60 minutes",
                                );
                            }
                        });
                        if !crate::tunnel::playit_supported() {
                            ui.label(
                                RichText::new(
                                    "Pinggy works on this device without an account. playit.gg needs its desktop agent, which is not available on Android.",
                                )
                                .size(9.8)
                                .color(theme::muted()),
                            );
                        }
                        let invite_info = JoinInviteAddress {
                            provider: tunnel_provider,
                            playit: playit_server.as_ref(),
                            tunnel_address: tunnel_address.as_deref(),
                            status,
                            java_server,
                            playit_tunnel,
                        };
                        join_invite_address(
                            ui,
                            &invite_info,
                            &mut copy_tunnel,
                            &mut copy_playit_fallback,
                            &mut copy_playit_bedrock,
                        );
                        match tunnel_provider {
                            crate::model::TunnelProvider::Playit => {
                                if !playit_linked {
                                    ui.label(
                                        RichText::new(format!(
                                            "playit.gg is not linked yet. Setup opens a claim page once \
                                             for {}; there is no config file to edit.",
                                            crate::platform::account_scope()
                                        ))
                                        .size(9.8)
                                        .color(theme::accent()),
                                    );
                                    if theme::ghost_button(ui, "Set up playit.gg").clicked() {
                                        open_playit_setup = true;
                                    }
                                } else if !playit_installed {
                                    ui.label(
                                        RichText::new(format!(
                                            "The playit.gg agent is missing. Re-run setup to reinstall \
                                             the official agent for {}.",
                                            crate::platform::account_scope()
                                        ))
                                        .size(9.8)
                                        .color(theme::accent()),
                                    );
                                    if theme::ghost_button(ui, "Set up playit.gg").clicked() {
                                        open_playit_setup = true;
                                    }
                                } else {
                                    match playit_state {
                                        crate::playit::AccountState::EmailNotVerified => {
                                            ui.label(
                                                RichText::new(
                                                    "Linked. playit.gg asks for email verification. This is only a hint: the invite option and the server keep working. Open the verification page, then press Check again.",
                                                )
                                                .size(9.8)
                                                .color(theme::muted()),
                                            );
                                            ui.horizontal_wrapped(|ui| {
                                                if theme::ghost_button(ui, "Open verification page")
                                                    .clicked()
                                                {
                                                    open_playit_verification = true;
                                                }
                                                if theme::ghost_button(ui, "Check again").clicked() {
                                                    check_playit_account = true;
                                                    if status.is_active() && cfg.tunnel_enabled {
                                                        retry_tunnel = true;
                                                    }
                                                }
                                            });
                                        }
                                        crate::playit::AccountState::NoTunnel => {
                                            ui.label(
                                                RichText::new(
                                                    "Linked. The account has no playit.gg tunnel yet. Crafthost creates one when the server starts, or you can create one in the dashboard.",
                                                )
                                                .size(9.8)
                                                .color(theme::muted()),
                                            );
                                        }
                                        crate::playit::AccountState::TunnelPresent => {
                                            ui.label(
                                                RichText::new(
                                                    "Linked. A playit.gg tunnel is present on the account.",
                                                )
                                                .size(9.8)
                                                .color(theme::accent()),
                                            );
                                        }
                                        crate::playit::AccountState::Unknown => {
                                            if playit_account_error.is_some() {
                                                ui.label(
                                                    RichText::new(
                                                        "Linked, but playit.gg's account status and tunnel list could not be read. This is a warning only; the server can still start.",
                                                    )
                                                    .size(9.8)
                                                    .color(theme::accent()),
                                                );
                                            } else {
                                                ui.horizontal(|ui| {
                                                    ui.spinner();
                                                    ui.label(
                                                        RichText::new(
                                                            "Checking the playit.gg account...",
                                                        )
                                                        .size(9.8)
                                                        .color(theme::muted()),
                                                    );
                                                });
                                                ui.ctx().request_repaint_after(
                                                    std::time::Duration::from_secs(1),
                                                );
                                            }
                                        }
                                        crate::playit::AccountState::NotLinked => {}
                                    }
                                    if let Some(error) = &playit_account_error {
                                        ui.label(
                                            RichText::new(format!(
                                                "Could not check the playit.gg account: {error}"
                                            ))
                                            .size(9.8)
                                            .color(theme::muted()),
                                        );
                                    }
                                }
                                let mut raw_tcp = playit_tunnel == crate::model::PlayitTunnel::RawTcp;
                                let mut raw_udp = playit_tunnel == crate::model::PlayitTunnel::RawUdp;
                                let raw_udp_port_label = if java_server {
                                    "UDP service or Geyser Bedrock port"
                                } else {
                                    "UDP port"
                                };
                                if java_server {
                                    ui.label(
                                                RichText::new(if raw_udp {
                                                    "Tunnel type: Raw UDP (plan-checked by playit). It gives a name.joinmc.link:port address for one UDP listener; the Java address is not exposed while this is selected."
                                                } else if raw_tcp {
                                                    "Tunnel type: Raw TCP (Premium). It gives a name.joinmc.link:port address for a non-Java TCP service; the free Minecraft Java tunnel is normally a better fit for a Java game server."
                                                } else {
                                                    "Tunnel type: Minecraft Java (free). It gives a name.joinmc.link address without a public port; Crafthost gives playit the local server port."
                                                })
                                                .size(9.8)
                                                .color(theme::muted()),
                                            );
                                    if !raw_udp {
                                        ui.checkbox(
                                                    &mut playit_bedrock,
                                                    "Also expose a Bedrock/Geyser UDP port with a raw UDP companion (plan-checked by playit)",
                                                );
                                        ui.label(
                                                    RichText::new(if playit_bedrock {
                                                        if raw_tcp {
                                                            "The raw TCP address stays primary; the raw UDP companion exposes the Bedrock port. If playit refuses it, the TCP address stays live and the exact answer is shown here."
                                                        } else {
                                                            "The free Java address stays primary; the raw UDP companion exposes the Bedrock port. If playit refuses it, Java stays live and the exact answer is shown here."
                                                        }
                                                    } else {
                                                        if cfg.geyser {
                                                            "Geyser is installed. Bedrock players need a UDP address: tick the companion above to keep Java and add Bedrock, or select raw UDP to replace Java with one UDP address."
                                                        } else {
                                                            "If this server has Geyser or another UDP listener, tick the companion above to keep Java and add UDP, or select raw UDP to replace Java with one UDP address."
                                                        }
                                                    })
                                                    .size(9.8)
                                                    .color(theme::accent()),
                                                );
                                    }
                                    if ui
                                        .checkbox(
                                            &mut raw_tcp,
                                            "Use raw TCP instead (Premium; for a custom non-Java TCP port)",
                                        )
                                        .changed()
                                    {
                                        playit_tunnel = if raw_tcp {
                                            crate::model::PlayitTunnel::RawTcp
                                        } else {
                                            crate::model::PlayitTunnel::Auto
                                        };
                                        raw_udp = false;
                                    }
                                    if ui
                                                .checkbox(
                                                    &mut raw_udp,
                                                    "Use raw UDP instead (plan-checked by playit; Bedrock/Geyser or another UDP port)",
                                                )
                                                .changed()
                                            {
                                                playit_tunnel = if raw_udp {
                                                    crate::model::PlayitTunnel::RawUdp
                                                } else {
                                                    crate::model::PlayitTunnel::Auto
                                                };
                                                raw_tcp = false;
                                                if raw_udp {
                                                    playit_bedrock = false;
                                                }
                                            }
                                } else if bedrock_server {
                                    ui.label(
                                                RichText::new(
                                                    "Bedrock uses UDP. Choose raw UDP to expose its server port; the free Minecraft Java tunnel cannot carry it.",
                                                )
                                                .size(9.8)
                                                .color(theme::accent()),
                                            );
                                    ui.checkbox(
                                        &mut raw_udp,
                                        "Use raw UDP (plan-checked by playit) for Bedrock's UDP port",
                                    );
                                    if raw_udp {
                                        playit_tunnel = crate::model::PlayitTunnel::RawUdp;
                                    } else if playit_tunnel == crate::model::PlayitTunnel::RawUdp {
                                        playit_tunnel = crate::model::PlayitTunnel::Auto;
                                    }
                                    tunnel_fallback = false;
                                } else {
                                    ui.label(
                                                RichText::new(
                                                    "This server is not a standard Minecraft Java game server (it is a proxy or an unknown type), so playit's free Java tunnel would expose the wrong protocol. Choose the raw protocol this port needs.",
                                                )
                                                .size(9.8)
                                                .color(theme::accent()),
                                            );
                                    if ui
                                        .checkbox(
                                            &mut raw_tcp,
                                            "Use raw TCP (Premium) for this server's TCP port",
                                        )
                                        .changed()
                                    {
                                        playit_tunnel = if raw_tcp {
                                            crate::model::PlayitTunnel::RawTcp
                                        } else {
                                            crate::model::PlayitTunnel::Auto
                                        };
                                        raw_udp = false;
                                    }
                                    if ui
                                        .checkbox(
                                            &mut raw_udp,
                                            "Use raw UDP (plan-checked by playit) for this server's UDP port",
                                        )
                                        .changed()
                                    {
                                        playit_tunnel = if raw_udp {
                                            crate::model::PlayitTunnel::RawUdp
                                        } else {
                                            crate::model::PlayitTunnel::Auto
                                        };
                                        raw_tcp = false;
                                    }
                                    if !raw_tcp && !raw_udp {
                                        ui.label(
                                                    RichText::new(if crate::tunnel::pinggy_supported() {
                                                        "Choose raw TCP, raw UDP, or use Pinggy. Crafthost will not silently downgrade this server to a Java tunnel."
                                                    } else {
                                                        "Choose raw TCP or raw UDP. Crafthost will not silently downgrade this server to a Java tunnel."
                                                    })
                                                    .size(9.8)
                                                    .color(theme::accent()),
                                                );
                                        if crate::tunnel::pinggy_supported()
                                            && theme::ghost_button(ui, "Use Pinggy quick tunnel").clicked()
                                        {
                                            use_pinggy = true;
                                        }
                                    }
                                }
                                if raw_udp || playit_bedrock {
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new(if raw_udp {
                                                raw_udp_port_label
                                            } else {
                                                "Geyser Bedrock port for the companion"
                                            })
                                            .size(10.0)
                                            .color(theme::muted()),
                                        );
                                        if ui
                                            .add(
                                                egui::DragValue::new(&mut bedrock_port)
                                                    .range(1024..=65535)
                                                    .speed(1.0),
                                            )
                                            .changed()
                                        {
                                            bedrock_port_changed = true;
                                        }
                                    });
                                    ui.label(
                                                RichText::new(if raw_udp {
                                                    "This sends playit's documented raw-ports UDP request as the server's primary tunnel. Selecting it replaces the Java address while active; a free-account refusal is shown with a switch to Java."
                                                } else {
                                                    "This adds playit's documented raw-ports UDP request alongside the Java tunnel. A free-account refusal is shown with a switch to disable the companion; the Java address stays live."
                                                })
                                                .size(9.8)
                                                .color(theme::muted()),
                                            );
                                }
                                if java_server || raw_tcp || raw_udp {
                                    ui.checkbox(
                                        &mut tunnel_fallback,
                                        if java_server && !raw_tcp && !raw_udp {
                                            "Add a second Minecraft Java address (same agent and network)"
                                        } else {
                                            "Add a second raw address (same agent and network)"
                                        },
                                    );
                                    ui.label(
                                                RichText::new(if java_server && !raw_tcp && !raw_udp {
                                                    "Both addresses use the same playit agent and network; the second is another tunnel, not an independent route. Playit may refuse it when no allocation is left, and the primary address stays live."
                                                } else {
                                                    "Both addresses use the same playit agent and network; the fallback only helps if one address allocation breaks. Raw tunnels can require Premium, and a fallback uses a second port allocation; if playit refuses it the primary stays live."
                                                })
                                                .size(9.8)
                                                .color(theme::muted()),
                                            );
                                } else {
                                    tunnel_fallback = false;
                                }
                            }
                            crate::model::TunnelProvider::Pinggy => {
                                ui.label(
                                            RichText::new(
                                                "Pinggy's free relay forwards the Minecraft TCP stream over SSH and expires after about 60 minutes. Crafthost reconnects automatically and shows the new address. Anyone with the address can reach the server; it is not a private VPN.",
                                            )
                                            .size(9.8)
                                            .color(theme::accent()),
                                        );
                                if let Some(left) = pinggy_expiry {
                                    ui.label(
                                                RichText::new(format!(
                                                    "This session expires in about {} minutes; a fresh address will be shown after the automatic reconnect.",
                                                    left.as_secs() / 60
                                                ))
                                                .size(10.0)
                                                .color(theme::accent()),
                                            );
                                }
                            }
                        }
                        if let Some(error) = &tunnel_error {
                            let verification = playit::is_verification_error(error);
                            // The account card above already carries the quiet
                            // hint and its two actions in this state. Do not
                            // draw a second copy of the same warning.
                            let duplicate_hint =
                                verification && playit_state == crate::playit::AccountState::EmailNotVerified;
                            if !duplicate_hint {
                                ui.label(RichText::new(error).size(10.5).color(if verification {
                                    theme::muted()
                                } else {
                                    theme::red()
                                }));
                                if verification {
                                    ui.horizontal_wrapped(|ui| {
                                        if theme::ghost_button(ui, "Open verification page").clicked()
                                        {
                                            open_playit_verification = true;
                                        }
                                        if theme::ghost_button(ui, "Check again").clicked() {
                                            check_playit_account = true;
                                            if status.is_active() && cfg.tunnel_enabled {
                                                retry_tunnel = true;
                                            }
                                        }
                                    });
                                }
                            }
                            let raw_tcp_paywall = error.contains("RequiresPlayitPremium")
                                || error.contains("Raw TCP is a Premium tunnel type")
                                || error.contains("Raw tunnels such as raw TCP");
                            let needs_tunnel_choice = error.contains("free Minecraft Java tunnel cannot serve");
                            if status.is_active()
                                && !verification
                                && !raw_tcp_paywall
                                && !needs_tunnel_choice
                                && theme::ghost_button(ui, "Retry tunnel").clicked()
                            {
                                retry_tunnel = true;
                            }
                            if raw_tcp_paywall
                                && java_server
                                && matches!(
                                    playit_tunnel,
                                    crate::model::PlayitTunnel::RawTcp | crate::model::PlayitTunnel::RawUdp
                                )
                                && theme::ghost_button(ui, "Use Minecraft Java tunnel (free)").clicked() {
                                    use_minecraft_java = true;
                                }
                            if raw_tcp_paywall && crate::tunnel::pinggy_supported() {
                                ui.label(
                                            RichText::new(
                                                "Pinggy is a TCP relay and cannot carry a Bedrock UDP listener; it only gives Java TCP clients an address.",
                                            )
                                            .size(9.8)
                                            .color(theme::muted()),
                                        );
                            }
                            if raw_tcp_paywall
                                && (java_server || playit_tunnel != crate::model::PlayitTunnel::RawUdp)
                                && !bedrock_server
                                && crate::tunnel::pinggy_supported()
                                && theme::ghost_button(ui, "Use Pinggy quick tunnel").clicked()
                            {
                                use_pinggy = true;
                            }
                            if raw_tcp_paywall
                                && (bedrock_server
                                    || (!java_server && playit_tunnel == crate::model::PlayitTunnel::RawUdp))
                            {
                                ui.label(
                                            RichText::new(
                                                "A Bedrock/UDP listener needs a playit plan or provider that can carry UDP; the free Java tunnel cannot. Check playit's plan options, then retry raw UDP.",
                                            )
                                            .size(9.8)
                                            .color(theme::muted()),
                                        );
                                if theme::ghost_button(ui, "Open playit.gg plan options").clicked() {
                                    open_playit_plans = true;
                                }
                            }
                        }
                        if let Some(warning) = playit_server.as_ref().and_then(|s| s.warning.as_ref()) {
                            ui.label(RichText::new(warning).size(10.0).color(theme::accent()));
                            if playit_bedrock
                                && warning.contains("Bedrock UDP tunnel")
                                && theme::ghost_button(ui, "Turn off Bedrock companion").clicked()
                            {
                                playit_bedrock = false;
                            }
                        }
                    }
                }, None::<fn(&mut egui::Ui, ())>);
                join_card(
                    ui,
                    column_width,
                    "Manual path",
                    |_| "always available".to_string(),
                    |ui| {
                    ui.label(
                        RichText::new(format!(
                            "Friends on this network use the LAN address above. For friends outside it, forward TCP port {port} on your router to this computer and allow Java through the firewall; never forward a port you do not need."
                        ))
                        .size(10.0)
                        .color(theme::muted()),
                    );
                    ui.label(
                        RichText::new(format!("LAN - {lan}"))
                            .size(10.0)
                            .color(theme::muted()),
                    );
                    if crate::platform::automatic_firewall_supported() {
                        if firewall_java.is_some() {
                            if theme::ghost_button(ui, "Allow Java through Windows Firewall").clicked()
                            {
                                allow_firewall = true;
                            }
                        } else {
                            ui.label(
                                RichText::new(
                                    "Install Java first to add the one-click firewall rule.",
                                )
                                .size(10.0)
                                .color(theme::muted()),
                            );
                        }
                    } else {
                        ui.label(
                            RichText::new(crate::platform::firewall_hint(port))
                                .size(10.0)
                                .color(theme::muted()),
                        );
                    }
                }, None::<fn(&mut egui::Ui, ())>);
            }
            {
                let ui = &mut cols[0];
                join_card(
                    ui,
                    column_width,
                    "Test client",
                    |state| match state.source {
                        JoinSource::Crafthost => "Crafthost test client",
                        JoinSource::Custom => "your client",
                        JoinSource::Launcher => "Prism / MultiMC",
                        JoinSource::Installed => "installed client",
                    }
                    .to_string(),
                    |ui| {
                    // The card now sits in one column, so the pickers take the
                    // measured body width instead of a fixed slice.
                    let combo_width = join_picker_width(ui, "Minecraft version");
                    let selected_installed_label = selected_installed
                        .as_deref()
                        .and_then(|key| installed.iter().find(|client| client.key() == key))
                        .map(|client| format!("Detected - {}", client.name));
                    let source_label = match source {
                        JoinSource::Crafthost => "Crafthost test client - offline, no account".to_string(),
                        JoinSource::Custom if custom_set => "Your configured client".to_string(),
                        JoinSource::Custom => "Your client - not configured".to_string(),
                        JoinSource::Launcher => "Prism Launcher / MultiMC".to_string(),
                        JoinSource::Installed => selected_installed_label
                            .clone()
                            .unwrap_or_else(|| "Detected client - none selected".to_string()),
                    };
                    ui.add_enabled_ui(!job_running, |ui| {
                        theme::combo_box(ui, egui::ComboBox::from_label("Client")
                            .selected_text(source_label)
                            .width(combo_width)
                            ,
        |ui| {
                                if ui
                                    .selectable_label(
                                        source == JoinSource::Crafthost,
                                        "Crafthost test client - offline, no account",
                                    )
                                    .clicked()
                                {
                                    source = JoinSource::Crafthost;
                                    source_picked = true;
                                }
                                let custom = if custom_set {
                                    "Your configured client"
                                } else {
                                    "Your client - set it in Crafthost settings"
                                };
                                if ui
                                    .selectable_label(source == JoinSource::Custom, custom)
                                    .clicked()
                                {
                                    source = JoinSource::Custom;
                                    source_picked = true;
                                }
                                if !clients.is_empty()
                                    && ui
                                        .selectable_label(
                                            source == JoinSource::Launcher,
                                            "Prism Launcher / MultiMC",
                                        )
                                        .clicked()
                                {
                                    source = JoinSource::Launcher;
                                    source_picked = true;
                                }
                                if !installed.is_empty()
                                    && ui
                                        .selectable_label(
                                            source == JoinSource::Installed,
                                            selected_installed_label
                                                .clone()
                                                .unwrap_or_else(|| "Detected client".to_string()),
                                        )
                                        .clicked()
                                {
                                    source = JoinSource::Installed;
                                    source_picked = true;
                                    if selected_installed.is_none() {
                                        selected_installed = installed
                                            .iter()
                                            .find(|client| {
                                                !disabled_keys
                                                    .iter()
                                                    .any(|key| key == client.key())
                                            })
                                            .map(|client| client.key().to_string());
                                    }
                                }
                            });
                    });

                    // The detected clients are a plain list, not a second layer
                    // of cards. Selecting a row uses it for Start; the checkbox
                    // is the one-click off switch and is saved at once. With no
                    // detected client and no scan in flight, the section is
                    // omitted so the existing card layout stays unchanged.
                    if !installed.is_empty() || installed_scanning || installed_error.is_some() {
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Installed clients").size(12.0).strong());
                        if installed_scanning {
                            ui.spinner();
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if theme::ghost_button(ui, "Refresh").clicked() {
                                refresh_clients = true;
                            }
                        });
                    });
                    if installed.is_empty() {
                        if installed_scanning {
                            ui.label(
                                RichText::new("Looking for Lunar, Dawn, OneClient, NoRisk and Badlion...")
                                    .size(10.5)
                                    .color(theme::muted()),
                            );
                        } else if let Some(error) = &installed_error {
                            ui.label(
                                RichText::new(format!("Could not scan installed clients: {error}"))
                                    .size(10.5)
                                    .color(theme::red()),
                            );
                        } else if cfg!(target_os = "linux") {
                            ui.label(
                                RichText::new(
                                    "Automatic detection of these launchers is not available on \
                                     Linux. Use Prism Launcher or MultiMC below, or set your own \
                                     client command.",
                                )
                                .size(10.5)
                                .color(theme::muted()),
                            );
                        } else {
                            ui.label(
                                RichText::new("No supported client launcher was found.")
                                    .size(10.5)
                                    .color(theme::muted()),
                            );
                        }
                    } else {
                        for candidate in &installed {
                            let key = candidate.key();
                            let mut enabled = !disabled_keys.iter().any(|disabled| disabled == key);
                            let selected =
                                source == JoinSource::Installed
                                    && selected_installed.as_deref() == Some(key);
                            ui.horizontal(|ui| {
                                if let Some(icon) = candidate.icon.as_deref().and_then(|path| {
                                    self.join.installed_icons.local_texture(&ctx, path)
                                }) {
                                    ui.add(
                                        egui::Image::new(&icon)
                                            .fit_to_exact_size(egui::vec2(16.0, 16.0)),
                                    );
                                }
                                let name = RichText::new(&candidate.name).size(12.5).color(
                                    if enabled { theme::text() } else { theme::muted() },
                                );
                                let response = ui.selectable_label(selected, name);
                                if response.clicked() && enabled {
                                    source = JoinSource::Installed;
                                    source_picked = true;
                                    selected_installed = Some(key.to_string());
                                }
                                response.on_hover_text(candidate.program.display().to_string());
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui.checkbox(&mut enabled, "Use").changed() {
                                            installed_toggle = Some((key.to_string(), enabled));
                                            if enabled {
                                                disabled_keys.retain(|disabled| disabled != key);
                                            } else {
                                                disabled_keys.push(key.to_string());
                                                if selected {
                                                    source = JoinSource::Crafthost;
                                                    source_picked = true;
                                                }
                                            }
                                        }
                                    },
                                );
                            });
                            ui.label(
                                RichText::new(if enabled {
                                    candidate.detail()
                                } else {
                                    "switched off".to_string()
                                })
                                .size(10.0)
                                .color(if enabled { theme::muted() } else { theme::accent() }),
                            );
                            ui.add_space(2.0);
                        }
                    }
                    }

                    if source == JoinSource::Crafthost {
                        ui.add_space(4.0);
                        if proxy {
                            ui.label(
                                        RichText::new(
                                            "This server is a proxy, so it has no client version. Join a backend server through it instead.",
                                        )
                                        .size(11.0)
                                        .color(theme::accent()),
                                    );
                        } else if versions.is_empty() {
                            if versions_loading {
                                ui.horizontal(|ui| {
                                    ui.spinner();
                                    ui.label(
                                        RichText::new("Loading the versions this server can run...")
                                            .size(11.0)
                                            .color(theme::muted()),
                                    );
                                });
                            } else if let Some(version_error) = &versions_error {
                                ui.label(
                                    RichText::new(format!(
                                        "Could not load this server's Minecraft version list: {version_error}"
                                    ))
                                    .size(11.0)
                                    .color(theme::red()),
                                );
                                if theme::ghost_button(ui, "Retry version list").clicked() {
                                    retry_versions = true;
                                }
                            }
                        } else {
                            let launcher_for = |candidate: &str| {
                                clients.iter().find_map(|client| {
                                    client
                                        .instances
                                        .iter()
                                        .any(|instance| instance.version.as_deref() == Some(candidate))
                                        .then_some(client.label())
                                })
                            };
                            let current_label = join_version_label(
                                &version,
                                client_provision::is_ready(&client_root, &version),
                                launcher_for(&version),
                            );
                            ui.add_enabled_ui(!job_running, |ui| {
                                theme::combo_box(ui, egui::ComboBox::from_label("Minecraft version")
                                    .selected_text(current_label)
                                    .width(combo_width)
                                    ,
        |ui| {
                                        for candidate in &versions {
                                            let label = join_version_label(
                                                candidate,
                                                client_provision::is_ready(&client_root, candidate),
                                                launcher_for(candidate),
                                            );
                                            if ui.selectable_label(version == *candidate, label).clicked() {
                                                version = candidate.clone();
                                            }
                                        }
                                    });
                            });
                            ui.label(
                                        RichText::new(format!(
                                            "Versions come from {} and Mojang, not from another launcher. A version marked ready is already downloaded in Crafthost.",
                                            ServerFlavor::from_software(&cfg.software)
                                                .map(|flavor| flavor.label())
                                                .unwrap_or("this server")
                                        ))
                                        .size(10.0)
                                        .color(theme::muted()),
                                    );
                            if !client_provision::launchable_version(&version) {
                                ui.label(
                                            RichText::new(
                                                "Minecraft versions older than 1.6 are not supported by Crafthost's test client. Choose 1.6 or newer, or set your own client command.",
                                            )
                                            .size(10.5)
                                            .color(theme::accent()),
                                        );
                            }
                            if client_provision::is_ready(&client_root, &version) {
                                ui.label(
                                            RichText::new(
                                                "Already downloaded in Crafthost; the test starts without fetching it again.",
                                            )
                                            .size(10.0)
                                            .color(theme::accent()),
                                        );
                            } else if catalog_ready {
                                ui.label(
                                            RichText::new(
                                                "Crafthost downloads this client jar, its libraries, natives and asset objects into its own test-clients folder, then reuses them.",
                                            )
                                            .size(10.0)
                                            .color(theme::muted()),
                                        );
                            }
                        }
                        // Offered even when the catalog could not load: a partial
                        // or damaged download must always be removable.
                        if !proxy
                            && !version.trim().is_empty()
                            && !job_running
                            && client_provision::has_files(&client_root, &version)
                            && theme::ghost_button(ui, "Delete downloaded client").clicked()
                        {
                            delete_client = true;
                        }
                        if !proxy && !version.trim().is_empty() {
                            if let Some(flavor) = loader_flavor {
                                ui.label(
                                            RichText::new(format!(
                                                "This server runs {}. Crafthost's test client is the vanilla Mojang client, so a {} server that requires its loader will refuse it. Use your own signed-in client with the matching mods for an exact test.",
                                                flavor.label(),
                                                flavor.label()
                                            ))
                                            .size(10.5)
                                            .color(theme::accent()),
                                        );
                            }
                            if online_mode {
                                ui.label(
                                            RichText::new(
                                                "This server has online-mode=true, so it only accepts a signed-in Microsoft account. Crafthost's offline test client cannot join it: use your own client command in settings, or turn online-mode off for a local test.",
                                            )
                                            .size(10.5)
                                            .color(theme::accent()),
                                        );
                            } else {
                                ui.label(
                                            RichText::new(
                                                "This server allows offline players (online-mode=false), so Crafthost joins as CrafthostTest without a Microsoft account.",
                                            )
                                            .size(10.5)
                                            .color(theme::muted()),
                                        );
                            }
                        }
                    } else if source == JoinSource::Custom {
                        ui.add_space(4.0);
                        if custom_set {
                            ui.label(
                                RichText::new(&self.cfg.join_client_path)
                                    .monospace()
                                    .size(10.5)
                                    .color(theme::text()),
                            );
                            if !self.cfg.join_client_args.trim().is_empty() {
                                ui.label(
                                    RichText::new(&self.cfg.join_client_args)
                                        .monospace()
                                        .size(10.0)
                                        .color(theme::muted()),
                                );
                            }
                            ui.label(
                                        RichText::new(
                                            "Uses {server}, {port}, {address}, {version} and {player}. Crafthost does not sign in; that client owns the account and Minecraft version.",
                                        )
                                        .size(10.0)
                                        .color(theme::muted()),
                                    );
                        } else {
                            ui.label(
                                        RichText::new(
                                            "No client executable is set. Crafthost does not guess another launcher's install location.",
                                        )
                                        .size(11.0)
                                        .color(theme::accent()),
                                    );
                        }
                        if theme::ghost_button(ui, "Open Crafthost settings").clicked() {
                            open_settings = true;
                        }
                        if let Some(official) = &official {
                            ui.label(
                                        RichText::new(format!(
                                            "Detected the official Minecraft Launcher at {}. Crafthost does not read or write that folder and never uses it automatically.",
                                            official.display()
                                        ))
                                        .size(9.8)
                                        .color(theme::muted()),
                                    );
                        }
                    } else if source == JoinSource::Installed {
                        ui.add_space(4.0);
                        let candidate = selected_installed
                            .as_deref()
                            .and_then(|key| installed.iter().find(|client| client.key() == key));
                        if let Some(candidate) = candidate {
                            ui.label(
                                RichText::new(candidate.program.display().to_string())
                                    .monospace()
                                    .size(10.0)
                                    .color(theme::text()),
                            );
                            let note = match (candidate.kind, candidate.join_mode) {
                                (crate::installed::ClientKind::NoRisk, crate::installed::JoinMode::Direct) => {
                                    "NoRisk's own CLI launches the current profile with --server <address>. The client signs in with its account and Minecraft version."
                                }
                                (crate::installed::ClientKind::Lunar, crate::installed::JoinMode::Direct) => {
                                    "Uses Lunar's official lunarclient://play link with the server address and port. The client chooses its signed-in account and version."
                                }
                                (_, crate::installed::JoinMode::Direct) => {
                                    "Starts this client directly with the server address. The client owns the account and version."
                                }
                                (_, crate::installed::JoinMode::OpenOnly) => {
                                    "This launcher has no documented server-launch flag here. Start opens it and copies the address; paste it in Multiplayer -> Direct Connection."
                                }
                            };
                            ui.label(RichText::new(note).size(10.0).color(theme::muted()));
                            if !self.installed_client_enabled(candidate.key()) {
                                ui.label(
                                    RichText::new("This client is switched off above.")
                                        .size(10.0)
                                        .color(theme::accent()),
                                );
                            }
                        } else {
                            ui.label(
                                RichText::new("Choose one of the installed clients above.")
                                    .size(11.0)
                                    .color(theme::accent()),
                            );
                        }
                    }

                    if source == JoinSource::Launcher {
                        if clients.len() > 1 {
                            theme::combo_box(ui, egui::ComboBox::from_label("Launcher")
                                .selected_text(clients[selected_client].label())
                                .width(combo_width)
                                ,
        |ui| {
                                    for (index, choice) in clients.iter().enumerate() {
                                        if ui
                                            .selectable_label(selected_client == index, choice.label())
                                            .clicked()
                                        {
                                            selected_client = index;
                                            selected_instance =
                                                join::choose_instance(&choice.instances, "", &cfg.version)
                                                    .unwrap_or_default();
                                            client_changed = true;
                                        }
                                    }
                                });
                            ui.add_space(2.0);
                        }

                        if let Some(client) = &client {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("Minecraft client").size(13.0).strong());
                                if clients.len() <= 1 {
                                    theme::chip(ui, client.label(), theme::blue());
                                }
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if theme::ghost_button(ui, "Refresh").clicked() {
                                        refresh = true;
                                    }
                                });
                            });
                            ui.add_space(2.0);
                            if client.instances.is_empty() {
                                ui.label(
                                        RichText::new(format!(
                                            "{} is installed, but it has no instances yet. Create one there, then refresh.",
                                            client.label()
                                        ))
                                        .size(11.5)
                                        .color(theme::accent()),
                                    );
                                ui.add_space(4.0);
                                fallback_buttons(
                                    ui,
                                    official.as_deref(),
                                    address.is_some(),
                                    &mut open_official,
                                    &mut open_download,
                                );
                            } else {
                                // The launcher picker above can change the detected
                                // client, so the instance selection is resolved from the
                                // current client rather than a stale id.
                                let current = client
                                    .instances
                                    .iter()
                                    .find(|instance| instance.id == selected_instance)
                                    .map(|instance| instance.label())
                                    .unwrap_or_else(|| "Choose an instance".to_string());
                                theme::combo_box(ui, egui::ComboBox::from_label("Instance")
                                    .selected_text(current)
                                    .width(combo_width)
                                    ,
        |ui| {
                                        for instance in &client.instances {
                                            if ui
                                                .selectable_label(
                                                    selected_instance == instance.id,
                                                    instance.label(),
                                                )
                                                .clicked()
                                            {
                                                selected_instance = instance.id.clone();
                                            }
                                        }
                                    });
                                ui.label(
                                        RichText::new(
                                            "Launches this instance and joins the address above using Minecraft's Quick Play support.",
                                        )
                                        .size(10.5)
                                        .color(theme::muted()),
                                    );
                            }
                        } else {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("Minecraft client").size(13.0).strong());
                                theme::chip(ui, "official launcher", theme::muted());
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if theme::ghost_button(ui, "Refresh").clicked() {
                                        refresh = true;
                                    }
                                });
                            });
                            ui.label(
                                    RichText::new(
                                        "Crafthost can direct-join Prism Launcher and MultiMC. The official launcher has no supported server-launch command, so copy the address and use Multiplayer -> Direct Connection.",
                                    )
                                    .size(11.5)
                                    .color(theme::muted()),
                                );
                            ui.add_space(3.0);
                            fallback_buttons(
                                ui,
                                official.as_deref(),
                                address.is_some(),
                                &mut open_official,
                                &mut open_download,
                            );
                            ui.label(
                                RichText::new(if official.is_some() && address.is_some() {
                                    "Opening the launcher also copies the address."
                                } else if official.is_some() || address.is_none() {
                                    "Set server-port in Settings first; there is no join address to copy."
                                } else {
                                    "Copy the address and paste it into Minecraft's Direct Connection screen."
                                })
                                .size(10.5)
                                .color(theme::muted()),
                            );
                            if official.is_none() && cfg!(windows) {
                                ui.label(
                                        RichText::new(
                                            "Using the Microsoft Store launcher? Open it from the Start menu; Crafthost cannot detect that package.",
                                        )
                                        .size(10.5)
                                        .color(theme::muted()),
                                    );
                            }
                        }
                    }

                    if let Some(error) = &error {
                        ui.add_space(6.0);
                        ui.label(RichText::new(error).size(11.5).color(if pending {
                            theme::accent()
                        } else {
                            theme::red()
                        }));
                    }
                    if job_running {
                        ui.add_space(6.0);
                        theme::inset().show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(RichText::new(&job_step).size(11.0).color(theme::text()));
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    ui.label(
                                        RichText::new(format!(
                                            "{:.0}%",
                                            (job_fraction * 100.0).clamp(0.0, 100.0)
                                        ))
                                        .size(10.5)
                                        .color(theme::muted()),
                                    );
                                });
                            });
                            ui.add(
                                egui::ProgressBar::new(job_fraction.clamp(0.0, 1.0))
                                    .desired_width(ui.available_width()),
                            );
                            if theme::ghost_button(ui, "Cancel download").clicked() {
                                cancel_job = true;
                            }
                        });
                    } else if let Some(job_error) = &job_error {
                        ui.add_space(6.0);
                        ui.label(RichText::new(job_error).size(11.0).color(theme::red()));
                        if theme::ghost_button(ui, "Retry download").clicked() {
                            retry_job = true;
                        }
                    }
                    if let Some(launched) = &launched {
                        ui.add_space(6.0);
                        ui.label(RichText::new(launched).size(11.0).color(theme::accent()));
                    }
                    if client_running {
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            theme::chip(ui, "test client running", theme::accent());
                            if theme::ghost_button(ui, "Stop test client").clicked() {
                                stop_client = true;
                            }
                        });
                    }
                    if pending {
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(
                                RichText::new("Starting the server; the test client opens when it is ready...")
                                    .size(11.5)
                                    .color(theme::accent()),
                            );
                            if theme::ghost_button(ui, "Cancel").clicked() {
                                cancel_pending = true;
                            }
                        });
                    }

                    let action_client = clients.get(selected_client);
                    let action_installed = installed
                        .iter()
                        .find(|client| Some(client.key()) == selected_installed.as_deref());
                    let action_installed_enabled = action_installed.is_some_and(|client| {
                        !disabled_keys
                            .iter()
                            .any(|disabled| disabled == client.key())
                    });
                    let can_launch = join_can_launch(
                        pending,
                        job_running,
                        client_running,
                        address.is_some(),
                        source,
                        &version,
                        &selected_instance,
                        action_client,
                        proxy,
                        catalog_ready,
                        &client_root,
                        custom_set,
                        online_mode,
                        action_installed,
                        action_installed_enabled,
                    );
                    JoinLaunchState {
                        status,
                        source,
                        online_mode,
                        can_launch,
                    }
                },
                Some(|ui: &mut egui::Ui, state: JoinLaunchState| {
                    join_launch_action(ui, state, &mut launch, &mut start_and_join)
                }),
            );
            }
        });

        let version_changed = self.join.version != version;
        let source_changed = self.join.source != source;
        let installed_changed = self.join.selected_installed != selected_installed;
        self.join.selected_client = selected_client;
        self.join.selected_instance = selected_instance;
        self.join.selected_installed = selected_installed;
        self.join.source = source;
        if source_picked {
            self.join.source_auto = false;
        }
        self.join.version = version;
        if let Some((key, enabled)) = installed_toggle {
            self.set_installed_client_enabled(&key, enabled);
        }
        if refresh_clients {
            self.start_installed_scan();
        }
        if version_changed || source_changed || installed_changed {
            self.join.error = None;
            self.join.job.error = None;
            self.join.launched = None;
            // The download belongs to the old choice; it must not launch a
            // client after the owner selected something else.
            if self.join.job.running {
                self.cancel_join_provision();
            }
        }
        if check_status {
            self.check_join_status(&id);
            self.ctx.request_repaint();
        }
        if copy_tunnel {
            if let Some(public) = &tunnel_address {
                ctx.copy_text(public.clone());
                self.toast(format!("Copied {public}."), false);
            }
        }
        if copy_playit_fallback {
            if let Some(address) = playit_server
                .as_ref()
                .and_then(|server| server.fallback.as_ref())
                .map(|fallback| fallback.address.clone())
            {
                ctx.copy_text(address.clone());
                self.toast(format!("Copied fallback {address}."), false);
            }
        }
        if copy_playit_bedrock {
            if let Some(address) = playit_server
                .as_ref()
                .and_then(|server| server.bedrock.as_ref())
                .map(|bedrock| bedrock.address.clone())
            {
                ctx.copy_text(address.clone());
                self.toast(format!("Copied Bedrock address {address}."), false);
            }
        }
        if open_playit_plans {
            if let Err(error) = crate::join::open_url("https://playit.gg/pricing") {
                self.toast(error, true);
            }
        }
        if retry_tunnel {
            self.start_tunnel(&id);
        }
        if use_pinggy {
            self.set_tunnel_provider(&id, crate::model::TunnelProvider::Pinggy);
            self.set_tunnel_fallback(&id, false);
        }
        if use_minecraft_java {
            self.set_playit_tunnel(&id, crate::model::PlayitTunnel::Auto);
            playit_tunnel = crate::model::PlayitTunnel::Auto;
        }
        if bedrock_port_changed && bedrock_port != cfg.bedrock_port {
            self.set_bedrock_port(&id, bedrock_port);
        }
        if playit_tunnel != cfg.playit_tunnel {
            self.set_playit_tunnel(&id, playit_tunnel);
        }
        if tunnel_toggle != cfg.tunnel_enabled {
            self.set_tunnel_enabled(&id, tunnel_toggle);
        }
        if tunnel_provider != cfg.tunnel_provider {
            self.set_tunnel_provider(&id, tunnel_provider);
        }
        if tunnel_fallback != cfg.tunnel_fallback {
            self.set_tunnel_fallback(&id, tunnel_fallback);
        }
        if playit_bedrock != cfg.playit_bedrock {
            self.set_playit_bedrock(&id, playit_bedrock);
        }
        if open_playit_setup {
            self.playit.begin_setup();
        }
        if open_playit_dashboard {
            if let Err(error) = crate::join::open_url("https://playit.gg/account/tunnels") {
                self.toast(error, true);
            }
        }
        if open_playit_verification {
            if let Err(error) = crate::join::open_url("https://playit.gg/account") {
                self.toast(error, true);
            }
        }
        if check_playit_account {
            self.playit.check_account_now();
            if status.is_active() && cfg.tunnel_enabled {
                self.start_tunnel(&id);
            }
        }
        if relink_playit {
            self.relink_playit();
        }
        if allow_firewall {
            if let Some(java) = firewall_java {
                self.firewall_prompt = Some(crate::app::FirewallPrompt {
                    server_id: id.clone(),
                    java,
                });
            }
        }
        if client_changed {
            self.join.error = None;
            self.ctx.request_repaint();
            return;
        }
        if refresh {
            self.refresh_join();
            return;
        }
        if copy {
            if let Some(address) = &address {
                ctx.copy_text(address.clone());
                self.toast(format!("Copied {address}."), false);
            }
        }
        if delete_client {
            let version = self.join.version.clone();
            if let Err(error) = self.delete_join_client(&version) {
                self.join.error = Some(error);
            }
        }
        if retry_versions {
            self.retry_join_versions();
        }
        if cancel_job {
            self.cancel_join_provision();
        }
        if retry_job {
            self.retry_join_provision();
        }
        if stop_client {
            self.stop_test_client();
            self.join.launched = None;
        }
        if open_settings {
            self.update.settings_open = true;
        }
        if cancel_pending {
            self.join.pending = false;
            self.join.error = None;
        }
        if open_official {
            if let Some(path) = &official {
                let copied = if let Some(address) = &address {
                    ctx.copy_text(address.clone());
                    true
                } else {
                    false
                };
                match (self.official_opener)(path) {
                    Ok(()) if copied => self.toast(
                        "Minecraft Launcher opened; the server address is copied. Use Multiplayer -> Direct Connection.",
                        false,
                    ),
                    Ok(()) => self.toast(
                        "Minecraft Launcher opened. Set server-port in Settings to get a copyable join address.",
                        true,
                    ),
                    Err(err) => self.toast(err, true),
                }
            }
        }
        if open_download {
            if let Err(err) = join::open_download_page() {
                self.toast(err, true);
            }
        }
        if start_and_join {
            self.start_server_and_join(&id);
        }
        if launch {
            self.launch_join(&id);
        }
    }

    fn firewall_dialog(&mut self, ctx: &egui::Context) {
        let Some(prompt) = self.firewall_prompt.clone() else {
            return;
        };
        let running = self.firewall.running();
        let mut allow = false;
        let mut without_rule = false;
        let mut cancel = false;
        egui::Window::new("Windows Firewall")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.set_width(theme::dialog_content_width(ui, 460.0));
                ui.label(
                    RichText::new("Stop Windows Firewall from asking about Java?")
                        .size(14.0)
                        .strong(),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new(
                        "Windows asks whether Java may accept connections because no \
                         firewall rule exists for this Java runtime. Crafthost can add a \
                         one-time inbound rule for all network profiles (domain, private, \
                         and public). Windows will ask for administrator approval once.",
                    )
                    .size(11.5)
                    .color(theme::muted()),
                );
                ui.add_space(6.0);
                if running {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(
                            RichText::new("Waiting for administrator approval...")
                                .size(11.5)
                                .color(theme::muted()),
                        );
                    });
                    let response = theme::ghost_button(ui, "Cancel");
                    dialog_auto_focus(ctx, "firewall-running-cancel", &response);
                    if response.clicked() {
                        cancel = true;
                    }
                } else {
                    ui.horizontal(|ui| {
                        let response = theme::primary_button(ui, "Allow Java");
                        dialog_auto_focus(ctx, "firewall-allow", &response);
                        if response.clicked() {
                            allow = true;
                        }
                        if theme::ghost_button(ui, "Start without rule").clicked() {
                            without_rule = true;
                        }
                        if theme::ghost_button(ui, "Cancel").clicked() {
                            cancel = true;
                        }
                    });
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(
                            "Without a rule, Windows may keep showing its firewall prompt.",
                        )
                        .size(10.5)
                        .color(theme::muted()),
                    );
                }
            });
        if allow {
            self.firewall_prompt = None;
            self.firewall_helper_exit = None;
            self.firewall_pending_start = Some(prompt.server_id.clone());
            self.firewall_pending_java = Some(prompt.java.clone());
            let java = PathBuf::from(&prompt.java);
            self.firewall
                .spawn(move || firewall::allow_java(java.as_path()));
        } else if without_rule {
            self.firewall_prompt = None;
            self.firewall_pending_java = None;
            self.firewall_skipped.push(prompt.java.clone());
            self.start_server_with_firewall(&prompt.server_id, false);
        } else if cancel {
            self.firewall_prompt = None;
        }
    }

    fn restore_failure_dialog(&mut self, ctx: &egui::Context) {
        let Some(failure) = self.restore_failures.first().cloned() else {
            return;
        };
        let mut close = false;
        egui::Window::new("Restore failed")
            .collapsible(false)
            .resizable(true)
            .default_width(theme::dialog_width(ctx, 560.0))
            .show(ctx, |ui| {
                ui.set_max_width(560.0);
                ui.label(
                    RichText::new(format!("Could not restore {}.", failure.archive))
                        .size(14.0)
                        .strong(),
                );
                ui.add_space(6.0);
                theme::scroll_area(ui, egui::ScrollArea::vertical().max_height(240.0), |ui| {
                    ui.label(
                        RichText::new(&failure.detail)
                            .size(12.0)
                            .color(theme::text()),
                    );
                });
                let queued = self.restore_failures.len().saturating_sub(1);
                if queued > 0 {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(format!(
                            "{queued} more failed restore{} queued.",
                            if queued == 1 { "" } else { "s" }
                        ))
                        .size(11.0)
                        .color(theme::muted()),
                    );
                }
                ui.add_space(10.0);
                let response = theme::ghost_button(ui, "Close");
                dialog_auto_focus(ctx, "restore-failure-close", &response);
                if response.clicked() {
                    close = true;
                }
            });
        if close && !self.restore_failures.is_empty() {
            self.restore_failures.remove(0);
        }
    }

    fn import_menu_dialog(&mut self, ctx: &egui::Context) {
        if !self.import_menu {
            return;
        }
        if let Some(result) = self.world_scan.take() {
            match result {
                Ok(worlds) => {
                    self.world_scan_result = worlds;
                    self.world_scan_error = None;
                }
                Err(error) => {
                    self.world_scan_result.clear();
                    self.world_scan_error = Some(error);
                }
            }
        }
        let scanning = self.world_scan.running();
        let mut open = true;
        let mut server = false;
        let mut world_folder = false;
        let mut world_zip = false;
        let mut cancel = false;
        let mut chosen = None;
        egui::Window::new("Import Minecraft world")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .anchor(Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .default_width(theme::dialog_width(ctx, 760.0))
            .show(ctx, |ui| {
                ui.set_width(theme::dialog_content_width(ui, 740.0));
                ui.label(
                    RichText::new("Worlds found on this PC")
                        .size(17.0)
                        .strong(),
                );
                ui.label(
                    RichText::new(
                        "Newest first. Click a world to build a new server around it. The original is copied, never moved or written to.",
                    )
                    .size(11.0)
                    .color(theme::muted()),
                );
                ui.add_space(8.0);
                if scanning {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(
                            RichText::new(
                                "Looking in the Minecraft launcher, OneClient, NoRisk, Lunar, Dawn and other .minecraft folders...",
                            )
                            .size(11.0)
                            .color(theme::muted()),
                        );
                    });
                    ui.ctx()
                        .request_repaint_after(std::time::Duration::from_millis(250));
                } else if let Some(error) = &self.world_scan_error {
                    ui.label(RichText::new(error).size(11.0).color(theme::accent()));
                }
                if !scanning && self.world_scan_result.is_empty() {
                    ui.label(
                        RichText::new(
                            "No worlds were found in the usual launcher folders. Choose a world folder or a .zip below.",
                        )
                        .size(11.0)
                        .color(theme::muted()),
                    );
                } else if !self.world_scan_result.is_empty() {
                    egui::ScrollArea::vertical()
                        .max_height(340.0)
                        .show(ui, |ui| {
                            for world in &self.world_scan_result {
                                let version = world.version.as_deref().unwrap_or("unknown");
                                let date = world
                                    .modified
                                    .map(|time| {
                                        chrono::DateTime::<chrono::Local>::from(time)
                                            .format("%Y-%m-%d %H:%M")
                                            .to_string()
                                    })
                                    .unwrap_or_else(|| "unknown date".to_string());
                                let label = format!(
                                    "{}  -  {}  -  MC {}  -  {}  -  {}",
                                    world.level_name,
                                    world.origin,
                                    version,
                                    minecraft::human_bytes(world.size_bytes),
                                    date
                                );
                                let response = ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new(&label).size(12.0).color(theme::text()),
                                        )
                                        .fill(theme::card_color())
                                        .stroke(egui::Stroke::new(1.0_f32, theme::line()))
                                        .corner_radius(egui::CornerRadius::ZERO)
                                        .min_size(egui::vec2(ui.available_width(), 30.0))
                                        .truncate(),
                                    )
                                    .on_hover_text(&label);
                                if response.clicked() {
                                    chosen = Some(world.clone());
                                }
                                ui.add_space(3.0);
                            }
                        });
                }
                ui.add_space(8.0);
                ui.label(
                    RichText::new("Manual pick")
                        .size(11.0)
                        .strong()
                        .color(theme::muted()),
                );
                ui.horizontal(|ui| {
                    if theme::ghost_button(ui, "Choose a world folder...").clicked() {
                        world_folder = true;
                    }
                    if theme::ghost_button(ui, "Choose a world .zip...").clicked() {
                        world_zip = true;
                    }
                    if theme::ghost_button(ui, "Rescan").clicked() {
                        self.start_world_scan();
                    }
                });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if theme::ghost_button(ui, "Minecraft server folder").clicked() {
                        server = true;
                    }
                    let response = theme::ghost_button(ui, "Cancel");
                    dialog_auto_focus(ctx, "import-menu-cancel", &response);
                    if response.clicked() {
                        cancel = true;
                    }
                });
            });
        if let Some(source) = chosen {
            self.import_menu = false;
            self.begin_world_import(source);
        } else if server {
            self.import_menu = false;
            self.import_folder();
        } else if world_folder {
            self.import_menu = false;
            self.pick_world_folder();
        } else if world_zip {
            self.import_menu = false;
            self.pick_world_zip();
        } else if cancel || !open {
            self.import_menu = false;
        }
    }

    fn world_pick_dialog(&mut self, ctx: &egui::Context) {
        if self.import_pick.is_none() {
            return;
        }
        let mut chosen = None;
        let mut cancel = false;
        let mut open = true;
        if let Some(pick) = self.import_pick.as_mut() {
            egui::Window::new("Choose a world")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                .default_width(theme::dialog_width(ctx, 620.0))
                .show(ctx, |ui| {
                    ui.set_width(theme::dialog_content_width(ui, 600.0));
                    ui.label(
                        RichText::new("This pick contains more than one world")
                            .size(16.0)
                            .strong(),
                    );
                    ui.label(
                        RichText::new(pick.path.display().to_string())
                            .size(10.5)
                            .color(theme::muted()),
                    );
                    ui.add_space(6.0);
                    egui::ScrollArea::vertical()
                        .max_height(360.0)
                        .show(ui, |ui| {
                            for (index, world) in pick.worlds.iter().enumerate() {
                                let label = format!(
                                    "{} (level.dat name: {})",
                                    world.folder_name, world.level_name
                                );
                                if ui.selectable_label(pick.selected == index, label).clicked() {
                                    pick.selected = index;
                                }
                            }
                        });
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        let response = theme::primary_button(ui, "Import selected world");
                        dialog_auto_focus(ctx, "world-pick-import", &response);
                        if response.clicked() {
                            chosen = pick.worlds.get(pick.selected).cloned();
                        }
                        if theme::ghost_button(ui, "Cancel").clicked() {
                            cancel = true;
                        }
                    });
                });
        }
        if let Some(source) = chosen {
            self.import_pick = None;
            self.begin_world_import(source);
        } else if cancel || !open {
            self.import_pick = None;
        }
    }

    fn new_server_dialog(&mut self, ctx: &egui::Context) {
        if !self.new.open {
            return;
        }
        self.ensure_source_versions();
        if let Some((label, flavor, progress, staged)) = self.new.pending.as_ref().map(|pending| {
            (
                pending.label.clone(),
                pending.flavor,
                pending.progress.clone(),
                pending.staged,
            )
        }) {
            let (fraction, message) = progress
                .lock()
                .map(|guard| (guard.fraction, guard.message.clone()))
                .unwrap_or((0.0, "Starting".to_string()));
            let mut cancel = false;
            egui::Window::new("New Minecraft server")
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                .default_width(theme::dialog_width(ctx, 520.0))
                .show(ctx, |ui| {
                    ui.set_width(theme::dialog_content_width(ui, 500.0));
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(RichText::new(label).size(13.0).strong());
                    });
                    ui.add_space(4.0);
                    ui.add(
                        egui::ProgressBar::new(fraction)
                            .desired_height(7.0)
                            .fill(theme::accent()),
                    );
                    ui.label(
                        RichText::new(message)
                            .size(11.0)
                            .color(theme::muted()),
                    );
                    ui.label(
                        RichText::new(if staged {
                            format!(
                                "The {} server is prepared in a staging folder: the folder, \
                                 settings and jar are checked before it appears in the sidebar. \
                                 Java installers may download libraries for several minutes.",
                                flavor.label()
                            )
                        } else {
                            format!(
                                "The {} server is prepared in the folder you chose: the jar and \
                                 settings are checked before it appears in the sidebar. Java \
                                 installers may download libraries for several minutes.",
                                flavor.label()
                            )
                        })
                        .size(10.5)
                        .color(theme::muted()),
                    );
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(if staged {
                                "Cancelling removes the staging folder and creates no server."
                            } else {
                                "Cancelling removes the files this attempt added and creates no server."
                            })
                            .size(10.5)
                            .color(theme::muted()),
                        );
                        let response = theme::ghost_button(ui, "Cancel install");
                        dialog_auto_focus(ctx, "new-server-cancel-install", &response);
                        if response.clicked() {
                            cancel = true;
                        }
                    });
                });
            if cancel {
                if let Some(pending) = self.new.pending.as_ref() {
                    pending
                        .cancel
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                    if let Ok(mut progress) = pending.progress.lock() {
                        progress.message = "Cancelling after the current step...".to_string();
                    }
                    self.ctx.request_repaint();
                }
            }
            // Closing the dialog must not abandon a create job that owns the
            // target (or staging) folder; keep it visible until it settles.
            self.new.open = true;
            return;
        }
        let mut open = self.new.open;
        if self.new.port_checked.as_ref().map(|(port, _, _)| *port) != Some(self.new.port) {
            let busy = !minecraft::port_is_available(self.new.port);
            if busy && self.new.port_auto {
                let old = self.new.port;
                let reserved: Vec<u16> = self
                    .cfg
                    .servers
                    .iter()
                    .map(|server| minecraft::Properties::load(&server.dir).port())
                    .collect();
                if let Some(free) = minecraft::choose_free_port(old.saturating_add(1), &reserved) {
                    self.new.port = free;
                    self.new.port_checked = None;
                    self.new.port_note = Some(format!("Port {old} was busy; picked {free}."));
                } else {
                    self.new.port_checked = Some((old, true, minecraft::port_owner(old)));
                }
            } else {
                let owner = if busy {
                    minecraft::port_owner(self.new.port)
                } else {
                    None
                };
                // The tuple stores "busy", not "available"; the warning below is
                // intentionally rendered for true.
                self.new.port_checked = Some((self.new.port, busy, owner));
            }
        }
        let lan = join::lan_address();
        let lan_address = lan
            .as_deref()
            .and_then(|host| join::address_for(host, self.new.port))
            .unwrap_or_else(|| "No LAN address detected".to_string());
        // The persistent error panel grows the window. Reserve its height out
        // of the scroll area so the Create/Cancel row stays on screen even at
        // the minimum window size.
        let error_height = self
            .new
            .error
            .as_ref()
            .map(|error| {
                let lines = (error.chars().count() as f32 / 82.0).ceil().max(1.0);
                lines * 14.0 + 46.0
            })
            .unwrap_or(0.0);
        let scroll_height = (ctx.screen_rect().height() - 170.0 - error_height).clamp(150.0, 620.0);
        let mut create = false;
        let mut cancel = false;
        let mut browse = false;
        let mut pick_modpack = false;
        let mut clear_modpack = false;
        let mut retry_versions = false;
        let mut retry_source_versions = false;
        let mut retry_loader = false;
        let mut alternative_loader: Option<ServerFlavor> = None;
        let mut open_playit_setup = false;
        let mut install_java_major = None;
        let releases = self.releases.clone();
        let flavor_now = self.new.server_type;
        let source_filter_needed = flavor_now.needs_source_catalog();
        let source_versions = self.source_versions_list.clone();
        let source_experimental = self.source_experimental_list.clone();
        // Paper's experimental list also contains release IDs whose only
        // builds are alpha. Those must not masquerade as releases: keep a
        // release only when it has a stable build, while genuine snapshot or
        // pre-release IDs may use the experimental catalog.
        let source_choices: Vec<String> = if self.new.experimental
            && flavor_now == ServerFlavor::Paper
        {
            source_experimental
                .iter()
                .filter(|version| source_versions.contains(version) || !releases.contains(version))
                .cloned()
                .collect()
        } else {
            source_versions.clone()
        };
        let source_cached = self.source_versions_cache.contains_key(&flavor_now);
        let source_ready = !source_filter_needed
            || (self.source_versions_key == Some(flavor_now)
                && self.source_versions_error.is_none()
                && (source_cached
                    || (!self.source_versions.running()
                        && self.source_versions_request.is_none())));
        let source_loading = source_filter_needed && self.source_versions.running();
        let source_error = self
            .source_versions_error
            .clone()
            .map(|error| crate::redact::text(&error));

        egui::Window::new("New Minecraft server")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .default_width(theme::dialog_width(ctx, 720.0))
            .show(ctx, |ui| {
                ui.set_width(theme::dialog_content_width(ui, 700.0));
                // The first-run form intentionally carries Java, port, identity
                // and reachability guidance. Keep the Create/Cancel actions
                // outside the scroll area so they remain visible at 1020x640.
                theme::scroll_area(ui, egui::ScrollArea::vertical()
                    .id_salt("new-server-form")
                    .max_height(scroll_height)
                    ,
        |ui| {
                        ui.set_width(theme::dialog_content_width(ui, 690.0));
                if theme::is_mobile(ui.ctx()) {
                    // Keep the long hint below the button on phones; beside it,
                    // the row made the whole dialog wider than the screen.
                    if theme::ghost_button(ui, "Import modpack (.mrpack)").clicked() {
                        pick_modpack = true;
                    }
                    ui.label(
                        RichText::new("Detect loader and Minecraft version from a Modrinth pack file.")
                            .size(10.0)
                            .color(theme::muted()),
                    );
                } else {
                    ui.horizontal(|ui| {
                        if theme::ghost_button(ui, "Import modpack (.mrpack)").clicked() {
                            pick_modpack = true;
                        }
                        ui.label(
                            RichText::new(
                                "Detect loader and Minecraft version from a Modrinth pack file.",
                            )
                            .size(10.0)
                            .color(theme::muted()),
                        );
                    });
                }
                if let Some(preview) = self.new.mrpack_preview.clone() {
                    theme::inset().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(
                            RichText::new("Modpack import prepared")
                                .size(12.0)
                                .strong(),
                        );
                        let version_id = if preview.version_id.is_empty() {
                            String::new()
                        } else {
                            format!(" {}", preview.version_id)
                        };
                        let loader = if preview.target.loader_version.is_empty() {
                            String::new()
                        } else {
                            format!(" (loader {})", preview.target.loader_version)
                        };
                        let title = format!("{}{}", preview.name, version_id);
                        ui.label(
                            RichText::new(format!(
                                "{}: {} {}{} - {} server file{}, {} client-only skipped.",
                                title,
                                preview.target.flavor.label(),
                                preview.target.game_version,
                                loader,
                                preview.server_files,
                                if preview.server_files == 1 { "" } else { "s" },
                                preview.skipped_client_only
                            ))
                            .size(10.5)
                            .color(theme::text()),
                        );
                        ui.label(
                            RichText::new(
                                "Create server installs this loader and Minecraft version first, then writes a backup and installs the modpack files. Existing files that would be replaced stop the install and are listed.",
                            )
                            .size(10.0)
                            .color(theme::accent()),
                        );
                        ui.add_space(2.0);
                        if theme::ghost_button(ui, "Remove modpack import").clicked() {
                            clear_modpack = true;
                        }
                    });
                    ui.add_space(4.0);
                }
                if let Some(source) = self.new.import_world.clone() {
                    let server_dir = PathBuf::from(self.new.dir.trim());
                    let safe_name = world_import::safe_world_name(&source.folder_name);
                    let effective = world_import::unique_world_name(&server_dir, &safe_name);
                    theme::inset().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(RichText::new("Minecraft world import").size(13.0).strong());
                        ui.label(
                            RichText::new(format!("Source: {}", source.source_text()))
                                .size(10.5)
                                .color(theme::muted()),
                        );
                        ui.label(
                            RichText::new(format!(
                                "World name in level.dat: {}",
                                source.level_name
                            ))
                            .size(10.5)
                            .color(theme::muted()),
                        );
                        if let Some(world_version) = &source.version {
                            ui.label(
                                RichText::new(format!("World version: {world_version}"))
                                    .size(10.5)
                                    .color(theme::muted()),
                            );
                            if world_import::version_is_newer(world_version, &self.new.version) {
                                ui.label(
                                    RichText::new(format!(
                                        "This world was saved by Minecraft {world_version}, but this server will run {}. An older server cannot read newer chunks: they are dropped and regenerated, and the log says 'chunk data will be lost'. Safe path: choose {world_version} for the server and keep the original world untouched.",
                                        self.new.version
                                    ))
                                    .size(10.5)
                                    .color(theme::accent()),
                                );
                            }
                        }
                        ui.label(
                            RichText::new(format!(
                                "Destination: {}",
                                server_dir.join(&effective).display()
                            ))
                            .size(10.5)
                            .color(theme::text()),
                        );
                        if effective != safe_name {
                            ui.label(
                                RichText::new(format!(
                                    "The folder {safe_name} already exists. The world will be renamed {effective} so nothing is overwritten."
                                ))
                                .size(10.5)
                                .color(theme::accent()),
                            );
                        } else if safe_name != source.folder_name {
                            ui.label(
                                RichText::new(format!(
                                    "The world folder name is changed to {safe_name} because Windows does not allow some characters in it."
                                ))
                                .size(10.5)
                                .color(theme::accent()),
                            );
                        }
                        ui.label(
                            RichText::new("The original world is copied, never moved or written to.")
                                .size(10.0)
                                .color(theme::muted()),
                        );
                        ui.label(
                            RichText::new("The server loads the existing terrain.")
                                .size(10.0)
                                .color(theme::muted()),
                        );
                        ui.add_space(4.0);
                        ui.checkbox(
                            &mut self.new.whitelist,
                            "Turn on the whitelist for this server",
                        );
                        if self.new.whitelist {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new("Player name to whitelist")
                                        .size(10.5)
                                        .color(theme::muted()),
                                );
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.new.whitelist_player)
                                        .hint_text("Your Minecraft name")
                                        .desired_width(180.0),
                                );
                            });
                            ui.label(
                                RichText::new(
                                    "The name is added to whitelist.json when the server is created.",
                                )
                                .size(10.0)
                                .color(theme::muted()),
                            );
                        }
                    });
                    ui.add_space(4.0);
                }
                theme::field(ui, "Server name", "My Minecraft server", &mut self.new.name);
                if self.new.dir.trim().is_empty() {
                    self.new.dir = self
                        .suggested_server_dir(&self.new.name)
                        .to_string_lossy()
                        .to_string();
                }

                let folder_label = ui
                    .label(
                        RichText::new("Server folder")
                            .size(12.0)
                            .color(theme::muted()),
                    )
                    .id;
                ui.horizontal(|ui| {
                    let width = (ui.available_width() - 96.0).max(140.0);
                    ui.add_sized([width, 26.0], egui::TextEdit::singleline(&mut self.new.dir))
                        .labelled_by(folder_label);
                    if theme::ghost_button(ui, "Browse").clicked() {
                        browse = true;
                    }
                });

                ui.add_space(4.0);
                let proxy = self.new.server_type.is_proxy();
                if proxy {
                    let choices = self.new.server_type.proxy_versions();
                    if self.new.proxy_version.is_empty() {
                        self.new.proxy_version = choices.first().copied().unwrap_or("latest").to_string();
                    }
                    theme::combo_box(ui, egui::ComboBox::from_label("Proxy version")
                        .selected_text(self.new.proxy_version.clone())
                        .width(360.0)
                        ,
        |ui| {
                            for version in choices {
                                if ui
                                    .selectable_label(self.new.proxy_version == *version, *version)
                                    .clicked()
                                {
                                    self.new.proxy_version = (*version).to_string();
                                }
                            }
                        });
                    ui.label(
                        RichText::new(
                            "Velocity and BungeeCord have their own versions. This creates a proxy, \
                             not a world; add backend servers to its generated config later.",
                        )
                        .size(10.0)
                        .color(theme::accent()),
                    );
                } else if releases.is_empty() {
                    ui.label(
                        RichText::new("Minecraft version")
                            .size(12.0)
                            .color(theme::muted()),
                    );
                    if self.versions.running() {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(
                                RichText::new("Fetching versions from Mojang...")
                                    .size(12.0)
                                    .color(theme::muted()),
                            );
                        });
                    } else {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("Version list unavailable.")
                                    .size(12.0)
                                    .color(theme::muted()),
                            );
                            if theme::ghost_button(ui, "Retry").clicked() {
                                retry_versions = true;
                            }
                        });
                        // Name the real reason instead of leaving a dead
                        // picker: offline, blocked or timed out.
                        if let Some(error) = self.versions_error.as_deref().map(crate::redact::text) {
                            ui.label(
                                RichText::new(format!(
                                    "Mojang's version list could not be loaded: {error}"
                                ))
                                .size(10.5)
                                .color(theme::red()),
                            );
                            ui.label(
                                RichText::new(
                                    "Check your internet connection or antivirus/firewall, then \
                                     press Retry. Nothing is created until a version is chosen.",
                                )
                                .size(10.0)
                                .color(theme::muted()),
                            );
                        }
                    }
                } else {
                    let allows_experimental = matches!(
                        self.new.server_type,
                        ServerFlavor::Vanilla | ServerFlavor::Paper
                    );
                    if allows_experimental {
                        ui.checkbox(
                            &mut self.new.experimental,
                            "Show snapshots and pre-releases (experimental)",
                        );
                        ui.label(
                            RichText::new(
                                "Experimental builds are not recommended for normal worlds. Stable \
                                 releases remain the default.",
                            )
                            .size(9.8)
                            .color(theme::muted()),
                        );
                    }
                    if source_filter_needed && !source_ready {
                        if source_loading || self.source_versions.running() {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(
                                    RichText::new(format!(
                                        "Checking which Minecraft versions {} publishes...",
                                        self.new.server_type.label()
                                    ))
                                    .size(11.0)
                                    .color(theme::muted()),
                                );
                            });
                        } else if let Some(error) = &source_error {
                            ui.label(
                                RichText::new(format!(
                                    "Could not load {} versions: {error}",
                                    self.new.server_type.label()
                                ))
                                .size(10.5)
                                .color(theme::red()),
                            );
                            if theme::ghost_button(ui, "Retry version list").clicked() {
                                retry_source_versions = true;
                            }
                        }
                    } else if source_filter_needed && source_choices.is_empty() {
                        ui.label(
                            RichText::new(format!(
                                "{} publishes no Minecraft versions right now.",
                                self.new.server_type.label()
                            ))
                            .size(10.5)
                            .color(theme::accent()),
                        );
                    } else {
                        let base: Vec<(String, String)> =
                            if self.new.experimental && allows_experimental {
                                self.version_list
                                    .iter()
                                    .map(|entry| {
                                        let label = if entry.kind == "release" {
                                            entry.id.clone()
                                        } else {
                                            format!("{} ({})", entry.id, entry.kind)
                                        };
                                        (entry.id.clone(), label)
                                    })
                                    .collect()
                            } else {
                                releases
                                    .iter()
                                    .map(|version| (version.clone(), version.clone()))
                                    .collect()
                            };
                        let choices: Vec<(String, String)> = base
                            .into_iter()
                            .filter(|(id, _)| {
                                !source_filter_needed
                                    || source_choices.iter().any(|version| version == id)
                            })
                            .collect();
                        if choices.is_empty() {
                            ui.label(
                                RichText::new(format!(
                                    "No Minecraft version published by {} is available for this catalog.",
                                    self.new.server_type.label()
                                ))
                                .size(10.5)
                                .color(theme::accent()),
                            );
                        } else {
                            let current = if self.new.version.is_empty()
                                || !choices.iter().any(|(id, _)| id == &self.new.version)
                            {
                                // The first supported version is the recommended
                                // default, not just a display label: creation and
                                // the Java requirement must use it even if the
                                // user never opens the combo.
                                let first = choices[0].0.clone();
                                if self.new.version != first {
                                    self.new.version = first.clone();
                                    self.reset_loader_choice();
                                }
                                first
                            } else {
                                self.new.version.clone()
                            };
                            let mut chosen_version = None;
                            theme::combo_box(ui, egui::ComboBox::from_label("Minecraft version")
                                .selected_text(
                                    choices
                                        .iter()
                                        .find(|(id, _)| id == &current)
                                        .map(|(_, label)| label.clone())
                                        .unwrap_or(current),
                                )
                                .width(if theme::is_mobile(ui.ctx()) { 200.0 } else { 360.0 })
                                ,
        |ui| {
                                    for (id, label) in &choices {
                                        let selected = self.new.version == *id;
                                        if ui.selectable_label(selected, label).clicked() {
                                            chosen_version = Some(id.clone());
                                        }
                                    }
                                });
                            if let Some(version) = chosen_version {
                                if self.new.version != version {
                                    self.new.version = version;
                                    self.reset_loader_choice();
                                }
                            }
                        }
                    }
                }

                ui.add_space(6.0);
                let mut chosen_type = self.new.server_type;
                theme::combo_box(ui, egui::ComboBox::from_label("Server software")
                    .selected_text(chosen_type.label())
                    .width(if theme::is_mobile(ui.ctx()) { 190.0 } else { 300.0 })
                    ,
        |ui| {
                        for flavor in ServerFlavor::ALL {
                            if self.new.import_world.is_some()
                                && !matches!(
                                    flavor,
                                    ServerFlavor::Paper
                                        | ServerFlavor::Fabric
                                        | ServerFlavor::Forge
                                        | ServerFlavor::NeoForge
                                )
                            {
                                continue;
                            }
                            if ui
                                .selectable_label(chosen_type == flavor, flavor.label())
                                .clicked()
                            {
                                chosen_type = flavor;
                            }
                        }
                    });
                if chosen_type != self.new.server_type {
                    self.new.server_type = chosen_type;
                    if !crate::software::geyser_compatible(chosen_type) {
                        self.new.geyser = false;
                    }
                    if !matches!(chosen_type, ServerFlavor::Vanilla | ServerFlavor::Paper) {
                        self.new.experimental = false;
                    }
                    if chosen_type.is_proxy() {
                        let versions = chosen_type.proxy_versions();
                        if !versions.contains(&self.new.proxy_version.as_str()) {
                            self.new.proxy_version = versions
                                .first()
                                .copied()
                                .unwrap_or("latest")
                                .to_string();
                        }
                    }
                    self.reset_loader_choice();
                }
                ui.label(
                    RichText::new(self.new.server_type.description())
                        .size(10.5)
                        .color(theme::muted()),
                );

                let reploader = self.new.server_type.needs_loader();
                if reploader {
                    ui.add_space(6.0);
                    self.ensure_loader_versions();
                    let flavor = self.new.server_type;
                    let key = crate::loader::LoaderKey {
                        flavor,
                        game: self.new.version.trim().to_string(),
                    };
                    let key_matches = self.loader_key.as_ref() == Some(&key);
                    let versions = self.loader_catalog.versions.clone();
                    if !key_matches
                        || (versions.is_empty() && self.loader_async.running())
                    {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(
                                RichText::new(format!(
                                    "Fetching live {} builds from {} metadata...",
                                    flavor.label(),
                                    flavor.label()
                                ))
                                .size(11.0)
                                .color(theme::muted()),
                            );
                        });
                    } else if let Some(error) = self.loader_error.as_deref().map(crate::redact::text) {
                        let error = &error;
                        ui.label(
                            RichText::new(format!(
                                "Could not load {} builds: {error}",
                                flavor.label()
                            ))
                            .size(10.5)
                            .color(theme::red()),
                        );
                        if theme::ghost_button(ui, "Retry loader list").clicked() {
                            retry_loader = true;
                        }
                    } else if versions.is_empty() {
                        let message = crate::loader::missing_build_detail(flavor, &self.new.version);
                        ui.label(RichText::new(message).size(10.5).color(theme::accent()));
                        if let Some(alternative) = flavor.alternative_loader() {
                            if theme::ghost_button(
                                ui,
                                &format!("Use {}", alternative.label()),
                            )
                            .clicked()
                            {
                                alternative_loader = Some(alternative);
                            }
                        }
                    } else {
                        if !versions
                            .iter()
                            .any(|version| version.id == self.new.loader_version)
                        {
                            self.new.loader_version = versions[0].id.clone();
                        }
                        let selected = versions
                            .iter()
                            .find(|version| version.id == self.new.loader_version)
                            .map(|version| version.label.clone())
                            .unwrap_or_else(|| self.new.loader_version.clone());
                        let mut chosen_loader = None;
                        theme::combo_box(ui, egui::ComboBox::from_label("Loader version")
                            .selected_text(selected)
                            .width(if theme::is_mobile(ui.ctx()) { 190.0 } else { 300.0 })
                            ,
        |ui| {
                                for version in &versions {
                                    if ui
                                        .selectable_label(
                                            self.new.loader_version == version.id,
                                            &version.label,
                                        )
                                        .clicked()
                                    {
                                        chosen_loader = Some(version.id.clone());
                                    }
                                }
                            });
                        if let Some(loader) = chosen_loader {
                            self.new.loader_version = loader;
                        }
                        ui.label(
                            RichText::new(format!(
                                "Live {} build for Minecraft {}.",
                                flavor.label(),
                                self.new.version
                            ))
                            .size(10.0)
                            .color(theme::muted()),
                        );
                    }
                    if flavor.needs_java_installer() && !self.new.version.trim().is_empty() {
                        let required = crate::loader::required_java_for_game(&self.new.version);
                        let exact_java8 = (flavor == ServerFlavor::Forge
                            && !crate::loader::supports_forge_args(&self.new.version))
                            || (flavor.is_buildtools() && required == 8);
                        let requirement = if exact_java8 {
                            "Java 8".to_string()
                        } else {
                            format!("Java {required} or newer")
                        };
                        let compatible = self.java_list.iter().any(|install| {
                            install
                                .major()
                                .map(|major| if exact_java8 { major == 8 } else { major >= required })
                                .unwrap_or(false)
                        });
                        if self.java_list.is_empty() {
                            if self.java.running() {
                                ui.label(
                                    RichText::new("Detecting Java for the installer...")
                                        .size(10.5)
                                        .color(theme::muted()),
                                );
                            } else {
                                ui.label(
                                    RichText::new(format!(
                                        "No Java runtime found. {} needs {requirement} for Minecraft {}.",
                                        flavor.label(),
                                        self.new.version
                                    ))
                                    .size(10.5)
                                    .color(theme::red()),
                                );
                                // A fresh install has no Java at all; offer the
                                // managed install here too, not only when older
                                // runtimes exist.
                                if theme::ghost_button(
                                    ui,
                                    &format!(
                                        "Install Java {} automatically",
                                        if exact_java8 { 8 } else { required }
                                    ),
                                )
                                .clicked()
                                {
                                    install_java_major =
                                        Some(if exact_java8 { 8 } else { required });
                                }
                            }
                        } else if !compatible {
                            ui.label(
                                RichText::new(format!(
                                    "No installed Java meets the {requirement} requirement for Minecraft {}. Install it here; no manual download is needed.",
                                    self.new.version
                                ))
                                .size(10.5)
                                .color(theme::red()),
                            );
                            if !self.java.running()
                                && theme::ghost_button(
                                    ui,
                                    &format!(
                                        "Install Java {} automatically",
                                        if exact_java8 { 8 } else { required }
                                    ),
                                )
                                    .clicked()
                            {
                                install_java_major = Some(if exact_java8 { 8 } else { required });
                            }
                        } else {
                            ui.label(
                                RichText::new(format!(
                                    "Uses the official {} installer; Java {required} or newer is required.",
                                    flavor.label()
                                ))
                                .size(10.0)
                                .color(theme::muted()),
                            );
                        }
                    }
                }

                // Spigot and Bukkit compile through BuildTools, so they need
                // a matching JDK before Create. Their guidance must also show
                // when no loader list is rendered above.
                if self.new.server_type.is_buildtools()
                    && !self.new.version.trim().is_empty()
                {
                    let flavor = self.new.server_type;
                    let required = crate::loader::required_java_for_game(&self.new.version);
                    let exact_java8 = required == 8;
                    let requirement = if exact_java8 {
                        "Java 8".to_string()
                    } else {
                        format!("Java {required} or newer")
                    };
                    let compatible = self.java_list.iter().any(|install| {
                        install
                            .major()
                            .map(|major| if exact_java8 { major == 8 } else { major >= required })
                            .unwrap_or(false)
                    });
                    let auto_major = if exact_java8 { 8 } else { required };
                    if !compatible {
                        let text = if self.java_list.is_empty() {
                            if self.java.running() {
                                "Detecting Java for the installer...".to_string()
                            } else {
                                format!(
                                    "No Java runtime found. {} needs {requirement} for Minecraft {}.",
                                    flavor.label(),
                                    self.new.version
                                )
                            }
                        } else {
                            format!(
                                "No installed Java meets the {requirement} requirement for Minecraft {}. Install it here; no manual download is needed.",
                                self.new.version
                            )
                        };
                        let color = if self.java_list.is_empty() && self.java.running() {
                            theme::muted()
                        } else {
                            theme::red()
                        };
                        ui.label(RichText::new(text).size(10.5).color(color));
                        if !self.java.running()
                            && (self.java_list.is_empty() || !compatible)
                            && theme::ghost_button(
                                ui,
                                &format!("Install Java {auto_major} automatically"),
                            )
                            .clicked()
                        {
                            install_java_major = Some(auto_major);
                        }
                    } else {
                        ui.label(
                            RichText::new(format!(
                                "Uses the official {} installer; {requirement} is required.",
                                flavor.label()
                            ))
                            .size(10.0)
                            .color(theme::muted()),
                        );
                    }
                }

                // Vanilla, Paper and Fabric need Java at launch but do not run
                // an official installer, so give them the same guided runtime
                // path instead of a dead end at Start.
                if !self.new.server_type.needs_java_installer()
                    && !self.new.version.trim().is_empty()
                {
                    let required = crate::loader::required_java_for_game(&self.new.version);
                    let compatible = self.java_list.iter().any(|install| {
                        install
                            .major()
                            .map(|major| major >= required)
                            .unwrap_or(false)
                    });
                    if !compatible {
                        let text = if self.java_list.is_empty() {
                            format!(
                                "Java {required} is required for Minecraft {}. No runtime was found.",
                                self.new.version
                            )
                        } else {
                            format!(
                                "Java {required} or newer is required for Minecraft {}; installed runtimes are older.",
                                self.new.version
                            )
                        };
                        ui.label(RichText::new(text).size(10.5).color(theme::red()));
                        if !self.java.running()
                            && theme::ghost_button(ui, &format!("Install Java {required} automatically"))
                                .clicked()
                        {
                            install_java_major = Some(required);
                        }
                    }
                }

                ui.add_space(6.0);
                if self.new.server_type.is_proxy() {
                    ui.label(
                        RichText::new(
                            "Proxies have no world or gameplay preset; the generated config only \
                             contains the listen port, MOTD and player limit.",
                        )
                        .size(10.5)
                        .color(theme::muted()),
                    );
                } else {
                theme::combo_box(ui, egui::ComboBox::from_label("Gameplay preset")
                    .selected_text(match self.new.preset {
                        Some(preset) => preset.label(),
                        None => "Vanilla defaults",
                    })
                    .width(if theme::is_mobile(ui.ctx()) { 190.0 } else { 300.0 })
                    ,
        |ui| {
                        if ui
                            .selectable_label(self.new.preset.is_none(), "Vanilla defaults")
                            .clicked()
                        {
                            self.new.preset = None;
                            self.new.players = presets::recommended_players(None);
                            if self.new.ram_auto {
                                self.new.ram = presets::recommended_ram_mb(self.new.players);
                            }
                        }
                        for preset in ServerPreset::ALL {
                            let label = format!("{} - {}", preset.label(), preset.tagline());
                            if ui
                                .selectable_label(self.new.preset == Some(preset), label)
                                .clicked()
                            {
                                self.new.preset = Some(preset);
                                self.new.players = presets::recommended_players(Some(preset));
                                if self.new.ram_auto {
                                    self.new.ram = presets::recommended_ram_mb(self.new.players);
                                }
                            }
                        }
                    });
                ui.label(
                    RichText::new(match self.new.preset {
                        Some(preset) => preset.description(),
                        None => {
                            "No gameplay keys are written; the server uses Minecraft's defaults."
                        }
                    })
                    .size(10.5)
                    .color(theme::muted()),
                );
                }

                ui.add_space(6.0);
                let mut port_changed = false;
                let mut find_free = false;
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Port").size(12.0).color(theme::muted()));
                    let response = ui.add(
                        egui::DragValue::new(&mut self.new.port)
                            .range(1024..=65535)
                            .speed(1.0),
                    );
                    port_changed = response.changed();
                    if theme::ghost_button(ui, "Find free port").clicked() {
                        find_free = true;
                    }
                });
                if port_changed {
                    self.new.port_checked = None;
                    self.new.port_auto = false;
                    self.new.port_note = None;
                }
                if find_free {
                    let reserved: Vec<u16> = self
                        .cfg
                        .servers
                        .iter()
                        .map(|server| minecraft::Properties::load(&server.dir).port())
                        .collect();
                    if let Some(port) = minecraft::choose_free_port(self.new.port.saturating_add(1), &reserved) {
                        self.new.port = port;
                        self.new.port_checked = None;
                        self.new.port_auto = true;
                        self.new.port_note = None;
                    }
                }
                let reserved_by = self.cfg.servers.iter().find_map(|server| {
                    (minecraft::Properties::load(&server.dir).port() == self.new.port)
                        .then_some(server.name.clone())
                });
                if let Some(name) = reserved_by {
                    ui.label(
                        RichText::new(format!(
                            "Port {} is already assigned to {name}. Choose another port.",
                            self.new.port
                        ))
                        .size(10.5)
                        .color(theme::red()),
                    );
                } else if let Some(note) = &self.new.port_note {
                    ui.label(RichText::new(note).size(10.5).color(theme::accent()));
                } else if let Some((_, busy, owner)) = self.new.port_checked.as_ref() {
                    if *busy {
                        ui.label(
                            RichText::new(format!(
                                "Port {} is busy{}. Close that process or pick another port.",
                                self.new.port,
                                owner
                                    .as_ref()
                                    .map(|owner| format!(" ({owner})"))
                                    .unwrap_or_default()
                            ))
                            .size(10.5)
                            .color(theme::red()),
                        );
                    } else {
                        ui.label(
                            RichText::new(format!("Port {} is free.", self.new.port))
                                .size(10.0)
                                .color(theme::muted()),
                        );
                    }
                }

                ui.horizontal(|ui| {
                    ui.label(RichText::new("Players").size(12.0).color(theme::muted()));
                    let old_players = self.new.players;
                    ui.add(egui::DragValue::new(&mut self.new.players).range(1..=200));
                    if self.new.players != old_players && self.new.ram_auto {
                        self.new.ram = presets::recommended_ram_mb(self.new.players);
                    }
                    ui.label(
                        RichText::new(format!(
                            "- {} MB recommended for {} players",
                            presets::recommended_ram_mb(self.new.players),
                            self.new.players
                        ))
                        .size(10.0)
                        .color(theme::muted()),
                    );
                });

                ui.add_space(4.0);
                ui.label(
                    RichText::new(format!("Memory - {} MB", self.new.ram))
                        .size(12.0)
                        .color(theme::muted()),
                );
                let old_ram = self.new.ram;
                theme::slider_scope(ui, |ui| {
                    ui.add(
                        egui::Slider::new(&mut self.new.ram, 1024..=16384)
                            .step_by(512.0)
                            .show_value(false),
                    )
                });
                if self.new.ram != old_ram {
                    self.new.ram_auto = false;
                }
                ui.label(
                    RichText::new(match self.new.preset {
                        Some(_) => format!(
                            "{} players at this preset: {} MB covers the world, plugins and view distance. \
                             You can override it above.",
                            self.new.players,
                            presets::recommended_ram_mb(self.new.players)
                        ),
                        None => format!(
                            "{} MB is the starting point for {} players; increase it for large worlds or plugins. \
                             Your choice is saved as the server's -Xmx.",
                            self.new.ram, self.new.players
                        ),
                    })
                    .size(10.0)
                    .color(theme::muted()),
                );

                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    if !self.new.server_type.is_proxy() {
                        ui.label(RichText::new("World name").size(11.0).color(theme::muted()));
                        if let Some(source) = &self.new.import_world {
                            ui.label(
                                RichText::new(source.folder_name.clone())
                                    .size(11.5)
                                    .color(theme::text()),
                            );
                        } else {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.new.world)
                                    .hint_text(presets::suggested_world(&self.new.name))
                                    .desired_width(140.0),
                            );
                        }
                    }
                    ui.label(RichText::new("MOTD").size(11.0).color(theme::muted()));
                    ui.add(
                        egui::TextEdit::singleline(&mut self.new.motd)
                            .hint_text(presets::suggested_motd(&self.new.name))
                            .desired_width(180.0),
                    );
                });
                ui.label(
                    RichText::new(format!(
                        "LAN address: {lan_address} - friends on this network can use it once the server is running."
                    ))
                    .size(10.0)
                    .color(theme::muted()),
                );

                ui.add_space(4.0);
                ui.checkbox(
                    &mut self.new.invite_friends,
                    "Invite friends without port forwarding",
                );
                if self.new.invite_friends {
                    if !crate::tunnel::playit_supported()
                        && self.new.invite_provider == crate::model::TunnelProvider::Playit
                    {
                        self.new.invite_provider = crate::model::TunnelProvider::Pinggy;
                    }
                    ui.horizontal_wrapped(|ui| {
                        if crate::tunnel::playit_supported() {
                            ui.radio_value(
                                &mut self.new.invite_provider,
                                crate::model::TunnelProvider::Playit,
                                "playit.gg (recommended, stays up)",
                            );
                        }
                        if crate::tunnel::pinggy_supported() {
                            ui.radio_value(
                                &mut self.new.invite_provider,
                                crate::model::TunnelProvider::Pinggy,
                                "Pinggy quick tunnel (60 minutes)",
                            );
                        }
                    });
                    if !crate::tunnel::playit_supported() {
                        ui.label(
                            RichText::new(
                                "Pinggy works on this device without an account. playit.gg needs its desktop agent, which is not available on Android.",
                            )
                            .size(9.8)
                            .color(theme::muted()),
                        );
                    }
                    match self.new.invite_provider {
                        crate::model::TunnelProvider::Playit => {
                            let java_server = !self.new.server_type.is_proxy();
                            let mut raw_tcp = self.new.invite_playit_tunnel
                                == crate::model::PlayitTunnel::RawTcp;
                            let mut raw_udp = self.new.invite_playit_tunnel
                                == crate::model::PlayitTunnel::RawUdp;
                            ui.label(
                                RichText::new(format!(
                                    "playit.gg keeps a stable hostname while this server runs. Linking \
                                     is a one-time browser claim; the app stores the result securely for \
                                     your {}.",
                                    crate::platform::account_user()
                                ))
                                .size(9.8)
                                .color(theme::muted()),
                            );
                            if java_server {
                                ui.label(
                                    RichText::new(
                                        if raw_udp {
                                            "Tunnel type: Raw UDP (plan-checked by playit). It exposes one UDP port (for example Geyser's Bedrock listener); the Java TCP address is not exposed while this is selected."
                                        } else if raw_tcp {
                                            "Tunnel type: Raw TCP (Premium). It exposes a TCP port for a non-Java service; the free Minecraft Java tunnel is normally the better fit for a Java game server."
                                        } else {
                                            "Tunnel type: Minecraft Java (free). It uses playit's name.joinmc.link address and needs no public port."
                                        },
                                    )
                                    .size(9.8)
                                    .color(theme::muted()),
                                );
                                if ui
                                    .checkbox(
                                        &mut raw_tcp,
                                        "Use raw TCP instead (Premium; for a custom non-Java TCP port)",
                                    )
                                    .changed()
                                {
                                    self.new.invite_playit_tunnel = if raw_tcp {
                                        crate::model::PlayitTunnel::RawTcp
                                    } else {
                                        crate::model::PlayitTunnel::Auto
                                    };
                                    raw_udp = false;
                                }
                                if ui
                                    .checkbox(
                                        &mut raw_udp,
                                        "Use raw UDP instead (plan-checked by playit; Bedrock/Geyser or another UDP port)",
                                    )
                                    .changed()
                                {
                                    self.new.invite_playit_tunnel = if raw_udp {
                                        crate::model::PlayitTunnel::RawUdp
                                    } else {
                                        crate::model::PlayitTunnel::Auto
                                    };
                                    raw_tcp = false;
                                    if raw_udp {
                                        self.new.invite_playit_bedrock = false;
                                    }
                                }
                                if !raw_udp {
                                    ui.checkbox(
                                        &mut self.new.invite_playit_bedrock,
                                        "Also add a raw UDP Bedrock/Geyser companion (plan-checked by playit)",
                                    );
                                    if self.new.invite_playit_bedrock {
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                RichText::new("Bedrock/Geyser UDP port")
                                                    .size(10.0)
                                                    .color(theme::muted()),
                                            );
                                            ui.add(
                                                egui::DragValue::new(&mut self.new.bedrock_port)
                                                    .range(1024..=65535)
                                                    .speed(1.0),
                                            );
                                        });
                                    }
                                }
                                if raw_udp {
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new("UDP service or Geyser Bedrock port")
                                                .size(10.0)
                                                .color(theme::muted()),
                                        );
                                        ui.add(
                                            egui::DragValue::new(&mut self.new.bedrock_port)
                                                .range(1024..=65535)
                                                .speed(1.0),
                                        );
                                    });
                                    ui.label(
                                        RichText::new(
                                            "This is an explicit raw UDP tunnel. The free Minecraft Java address is not exposed at the same time.",
                                        )
                                        .size(9.8)
                                        .color(theme::muted()),
                                    );
                                }
                            } else {
                                ui.label(
                                    RichText::new(
                                        "This is a proxy, not a standard Java game server. Crafthost will not silently give it the free Minecraft Java tunnel.",
                                    )
                                    .size(9.8)
                                    .color(theme::accent()),
                                );
                                if ui
                                    .checkbox(
                                        &mut raw_tcp,
                                        "Use raw TCP (Premium; exposes this server's TCP port)",
                                    )
                                    .changed()
                                {
                                    self.new.invite_playit_tunnel = if raw_tcp {
                                        crate::model::PlayitTunnel::RawTcp
                                    } else {
                                        crate::model::PlayitTunnel::Auto
                                    };
                                    raw_udp = false;
                                }
                                if ui
                                    .checkbox(
                                        &mut raw_udp,
                                        "Use raw UDP (plan-checked by playit; exposes this server's UDP port)",
                                    )
                                    .changed()
                                {
                                    self.new.invite_playit_tunnel = if raw_udp {
                                        crate::model::PlayitTunnel::RawUdp
                                    } else {
                                        crate::model::PlayitTunnel::Auto
                                    };
                                    raw_tcp = false;
                                }
                                if raw_udp {
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new("UDP port")
                                                .size(10.0)
                                                .color(theme::muted()),
                                        );
                                        ui.add(
                                            egui::DragValue::new(&mut self.new.bedrock_port)
                                                .range(1024..=65535)
                                                .speed(1.0),
                                        );
                                    });
                                }
                                if !raw_tcp && !raw_udp {
                                    ui.label(
                                        RichText::new(if crate::tunnel::pinggy_supported() {
                                            "Choose raw TCP, raw UDP, or switch this invite to Pinggy. Create server stays disabled until you choose."
                                        } else {
                                            "Choose raw TCP or raw UDP. Create server stays disabled until you choose."
                                        })
                                        .size(9.8)
                                        .color(theme::accent()),
                                    );
                                    if crate::tunnel::pinggy_supported()
                                        && theme::ghost_button(ui, "Use Pinggy quick tunnel").clicked()
                                    {
                                        self.new.invite_provider =
                                            crate::model::TunnelProvider::Pinggy;
                                        self.new.invite_fallback = false;
                                    }
                                }
                            }
                            if (!self.playit.linked() || !self.playit.agent_installed())
                                && theme::ghost_button(ui, "Set up playit.gg").clicked()
                            {
                                open_playit_setup = true;
                            }
                            if java_server || raw_tcp || raw_udp {
                                ui.checkbox(
                                    &mut self.new.invite_fallback,
                                    if java_server && !raw_tcp && !raw_udp {
                                        "Also create a second Minecraft Java address (same agent and network)"
                                    } else {
                                        "Also create a second raw address (same agent and network)"
                                    },
                                );
                            } else {
                                self.new.invite_fallback = false;
                            }
                        }
                        crate::model::TunnelProvider::Pinggy => {
                            self.new.invite_fallback = false;
                            ui.label(
                                RichText::new(
                                    "Opt-in: starts a free public Pinggy TCP relay through Crafthost's built-in SSH client while \
                                     this server runs. The address is visible to anyone who has it, the relay is not a \
                                     private VPN, and the free session expires after about 60 minutes. Crafthost warns first, then reconnects automatically with a new address.",
                                )
                                .size(9.8)
                                .color(theme::accent()),
                            );
                        }
                    }
                }
                ui.checkbox(
                    &mut self.new.start_after_create,
                    "Start the server automatically when it is ready",
                );

                ui.add_space(6.0);
                if !self.new.server_type.is_proxy() {
                    ui.checkbox(
                        &mut self.new.accept_eula,
                        "I accept the Minecraft EULA (https://aka.ms/MinecraftEULA)",
                    );
                }
                ui.add_space(4.0);
                let geyser_ok = crate::software::geyser_compatible(self.new.server_type);
                ui.add_enabled_ui(geyser_ok, |ui| {
                    ui.checkbox(
                        &mut self.new.geyser,
                        "Add Geyser for Bedrock clients (plugin or mod)",
                    );
                });
                if geyser_ok {
                    if self.new.geyser {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("Bedrock UDP port")
                                    .size(10.5)
                                    .color(theme::muted()),
                            );
                            ui.add(
                                egui::DragValue::new(&mut self.new.bedrock_port)
                                    .range(1024..=65535)
                                    .speed(1.0),
                            );
                        });
                        ui.label(
                            RichText::new(
                                "Geyser is placed in plugins/ (or mods/ on Fabric, Forge and \
                                 NeoForge) with its Bedrock port set. Java clients keep using \
                                 the main server port; Bedrock clients use UDP.",
                            )
                            .size(9.8)
                            .color(theme::muted()),
                        );
                        if self.new.invite_friends {
                            if self.new.invite_playit_tunnel
                                == crate::model::PlayitTunnel::RawUdp
                            {
                                ui.label(
                                    RichText::new(
                                        "The raw UDP invite above exposes this Bedrock port. It replaces the Java TCP address while selected; Java players need a separate address or the free Java tunnel after you finish.",
                                    )
                                    .size(9.8)
                                    .color(theme::accent()),
                                );
                            } else {
                                ui.label(
                                    RichText::new(if self.new.invite_playit_bedrock
                                        && self.new.invite_provider
                                            == crate::model::TunnelProvider::Playit
                                    {
                                        if self.new.invite_playit_tunnel
                                            == crate::model::PlayitTunnel::RawTcp
                                        {
                                            "The raw TCP invite stays primary and the raw UDP companion exposes this Bedrock port. A refusal keeps the TCP address live and shows playit's exact answer in Test join."
                                        } else {
                                            "The Java invite stays primary and the raw UDP companion exposes this Bedrock port. A refusal keeps the Java address live and shows playit's exact answer in Test join."
                                        }
                                    } else {
                                        "The invite above is the Minecraft Java TCP tunnel. It does not expose Geyser's UDP Bedrock port; tick the raw UDP companion above if Bedrock players need it."
                                    })
                                    .size(9.8)
                                    .color(theme::accent()),
                                );
                            }
                        }
                    }
                } else {
                    ui.label(
                        RichText::new(
                            "Geyser needs a plugin- or mod-capable server (Paper family, \
                             Spigot/Bukkit, Fabric/Forge/NeoForge, Velocity or BungeeCord). \
                             Vanilla cannot load it.",
                        )
                        .size(9.8)
                        .color(theme::muted()),
                    );
                }
                let installer_java = crate::loader::required_java_for_game(&self.new.version);
                ui.label(
                    RichText::new(match self.new.server_type {
                        ServerFlavor::Vanilla => {
                            "The official server jar is downloaded into the new folder. \
                             Java is provided by the runtime picked in the header."
                                .to_string()
                        }
                        ServerFlavor::Paper => {
                            "The current stable Paper build is downloaded into the new folder; it \
                             provides plugin support and fetches its server on first start."
                                .to_string()
                        }
                        ServerFlavor::Fabric => {
                            "The official Fabric server launcher is downloaded into the new folder; \
                             it fetches Minecraft on first start."
                                .to_string()
                        }
                        ServerFlavor::Quilt => format!(
                            "The official Quilt installer creates the server in a staging folder. \
                             Java {installer_java} or newer is required."
                        ),
                        ServerFlavor::Forge => {
                            let requirement = if crate::loader::supports_forge_args(&self.new.version) {
                                format!("Java {installer_java} or newer")
                            } else {
                                "Java 8".to_string()
                            };
                            format!(
                                "The official Forge installer creates the server in a staging folder. \
                                 {requirement} is required."
                            )
                        }
                        ServerFlavor::NeoForge => format!(
                            "The official NeoForge installer creates the server in a staging folder. \
                             Java {installer_java} or newer is required."
                        ),
                        ServerFlavor::Spigot | ServerFlavor::Bukkit => format!(
                            "The official BuildTools compiles this server in a staging folder with \
                             Java {installer_java}. Git and a matching JDK must be installed; the \
                             finished jar is cached for later servers."
                        ),
                        ServerFlavor::Purpur => "Purpur is downloaded from its official API into a staging folder and verified before it appears in the sidebar.".to_string(),
                        ServerFlavor::Pufferfish => "Pufferfish is downloaded from its official build service into a staging folder and verified before it appears in the sidebar.".to_string(),
                        ServerFlavor::Leaf => "Leaf is downloaded from its official API into a staging folder and verified before it appears in the sidebar.".to_string(),
                        ServerFlavor::Folia => "Folia is downloaded from PaperMC's official API into a staging folder and verified before it appears in the sidebar.".to_string(),
                        ServerFlavor::Velocity | ServerFlavor::BungeeCord => format!(
                            "This creates a {} with its own config and no world or server.properties. \
                             Add backend servers to the proxy config after creation.",
                            self.new.server_type.label()
                        ),
                        ServerFlavor::SpongeVanilla => {
                            "The official SpongeVanilla server JAR is downloaded and verified before \
                             the server appears in the sidebar. Sponge plugins go into plugins/."
                                .to_string()
                        }
                        ServerFlavor::Pumpkin => {
                            "Pumpkin is a standalone server binary and needs no Java. It uses \
                             pumpkin.toml for settings; its plugins use the .wasm format."
                                .to_string()
                        }
                    })
                    .size(10.5)
                    .color(theme::muted()),
                );

                    });

                ui.add_space(6.0);
                ui.separator();
                // Persistent failure/refusal. This sits outside the scroll area
                // and above the buttons so it cannot be missed or scrolled away.
                if let Some(error) = self
                    .new
                    .error
                    .clone()
                    .map(|error| crate::redact::text(&error))
                {
                    ui.add_space(4.0);
                    egui::Frame::new()
                        .fill(theme::red().gamma_multiply(0.12))
                        .stroke(egui::Stroke::new(1.0_f32, theme::red().gamma_multiply(0.55)))
                        .corner_radius(egui::CornerRadius::ZERO)
                        .inner_margin(egui::Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(RichText::new(&error).size(10.8).color(theme::text()));
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if theme::ghost_button(ui, "Dismiss").clicked() {
                                        // Dismiss means dismiss: do not resurrect the
                                        // same failure in the global banner.
                                        self.new.error = None;
                                        self.action_error = None;
                                    }
                                },
                            );
                        });
                }
                let version_ready = if self.new.server_type.is_proxy() {
                    !self.new.proxy_version.trim().is_empty()
                } else {
                    !self.new.version.trim().is_empty()
                        && self
                            .version_list
                            .iter()
                            .any(|version| version.id == self.new.version)
                        && (!source_filter_needed
                            || (source_ready
                                && source_choices
                                    .iter()
                                    .any(|version| version == &self.new.version)))
                };
                let loader_ready = !self.new.server_type.needs_loader()
                    || !self.loader_catalog.versions.is_empty();
                let invite_ready = !self.new.invite_friends
                    || self.new.invite_provider == crate::model::TunnelProvider::Pinggy
                    || !self.new.server_type.is_proxy()
                    || matches!(
                        self.new.invite_playit_tunnel,
                        crate::model::PlayitTunnel::RawTcp
                            | crate::model::PlayitTunnel::RawUdp
                    );
                let can_create = version_ready && loader_ready && invite_ready;
                let needs_source_list = self.new.server_type.needs_source_catalog();
                let disabled_reason = if !version_ready && needs_source_list && source_loading {
                    Some(
                        "Waiting for this server software's version list before Create server is \
                         enabled.",
                    )
                } else if !version_ready && needs_source_list && source_error.is_some() {
                    Some(
                        "This server software's version list could not be loaded. Press Retry next \
                         to the version picker, then choose a version.",
                    )
                } else if !version_ready {
                    Some("Choose an available Minecraft version to enable Create server.")
                } else if !loader_ready {
                    Some("This loader has no build for the chosen Minecraft version. Choose another version or use the offered loader.")
                } else if !invite_ready {
                    Some(
                        "Choose raw TCP, raw UDP (plan-checked by playit), or Pinggy for this \
                         proxy to enable Create server.",
                    )
                } else {
                    None
                };
                ui.horizontal(|ui| {
                    let response = ui
                        .add_enabled_ui(can_create, |ui| {
                            theme::primary_button(ui, "Create server")
                        })
                        .inner;
                    if can_create {
                        dialog_auto_focus(ctx, "new-server-create", &response);
                    }
                    if response.clicked() {
                        create = true;
                    }
                    let cancel_response = theme::ghost_button(ui, "Cancel");
                    if !can_create {
                        dialog_auto_focus(ctx, "new-server-cancel", &cancel_response);
                    }
                    if cancel_response.clicked() {
                        cancel = true;
                    }
                    if let Some(reason) = disabled_reason {
                        response.on_disabled_hover_text(reason);
                    }
                });
                if let Some(reason) = disabled_reason {
                    ui.label(RichText::new(reason).size(10.0).color(theme::accent()));
                }
            });

        if browse {
            if let Some(dir) = self.pick_folder_for(
                crate::rfd::FileDialog::new().set_title("Choose a folder for the server"),
                true,
                crate::rfd::PickAction::NewServerFolder,
            ) {
                self.new.dir = dir.to_string_lossy().to_string();
            }
        }
        if pick_modpack {
            self.pick_modpack_file();
        }
        if clear_modpack {
            self.new.mrpack_preview = None;
            self.new.mrpack_path = None;
        }
        if cancel || !open {
            if self.new.import_world.is_some() {
                self.new = crate::app::NewServerForm::default();
            } else {
                self.new.open = false;
            }
        }
        if retry_versions {
            self.retry_versions();
        }
        if retry_source_versions {
            self.retry_source_versions();
        }
        if let Some(alternative) = alternative_loader {
            self.new.server_type = alternative;
            if !crate::software::geyser_compatible(alternative) {
                self.new.geyser = false;
            }
            self.reset_loader_choice();
            self.source_versions_key = None;
            self.source_versions_list.clear();
            self.source_experimental_list.clear();
            self.source_versions_error = None;
        }
        if retry_loader {
            self.retry_loader_versions();
        }
        if open_playit_setup {
            self.playit.begin_setup();
        }
        if let Some(major) = install_java_major {
            // The server does not exist yet; download the one shared JDK copy
            // now and let the first Start place it into the server folder.
            self.install_java_shared(major);
        }
        if create {
            self.create_server();
        }
    }

    pub fn create_server(&mut self) {
        if self.new.pending.is_some() {
            self.new_server_failure(
                "A server creation is already running. Wait for it to finish before starting another.",
            );
            return;
        }
        // A new attempt replaces the explanation from the previous one.
        self.new.error = None;
        self.action_error = None;

        let name = self.new.name.trim().to_string();
        let dir = PathBuf::from(self.new.dir.trim());
        let preset = self.new.preset;
        if name.is_empty() {
            self.new_server_failure("Give the server a name, then press Create server.");
            return;
        }
        if self.new.invite_friends
            && self.new.invite_provider == crate::model::TunnelProvider::Playit
            && self.new.server_type.is_proxy()
            && !matches!(
                self.new.invite_playit_tunnel,
                crate::model::PlayitTunnel::RawTcp | crate::model::PlayitTunnel::RawUdp
            )
        {
            self.new_server_failure(
                "This proxy needs a tunnel choice before it can be created: tick raw TCP or raw UDP \
                 (plan-checked by playit), or switch the invite to Pinggy. Crafthost will not \
                 silently use a Java tunnel for a proxy.",
            );
            return;
        }
        if dir.as_os_str().is_empty() {
            self.new_server_failure(
                "Choose a server folder, then press Create server. The folder must be empty or not \
                 exist yet.",
            );
            return;
        }
        let flavor = self.new.server_type;
        let software = flavor.software();
        if self.new.import_world.is_some()
            && !matches!(
                flavor,
                ServerFlavor::Paper
                    | ServerFlavor::Fabric
                    | ServerFlavor::Forge
                    | ServerFlavor::NeoForge
            )
        {
            self.new_server_failure(
                "Choose Paper, Fabric, Forge or NeoForge for an imported world. The other server types do not load a Java world.",
            );
            return;
        }
        if let Some(source) = &self.new.import_world {
            if let crate::world_import::WorldKind::Folder(world_dir) = &source.kind {
                if dir.starts_with(world_dir) {
                    self.new_server_failure(format!(
                        "The server folder {} is inside the world folder {}. Choose a server folder outside the original world so it stays untouched.",
                        dir.display(),
                        world_dir.display()
                    ));
                    return;
                }
            }
        }
        if self.new.whitelist
            && !crate::world_import::valid_player_name(self.new.whitelist_player.trim())
        {
            self.new_server_failure(
                "The whitelist is on. Enter the player name to add (1 to 16 letters, digits or underscores), or turn the whitelist off.",
            );
            return;
        }
        // Direct Vanilla/Paper creation checks the folder in its worker, so a
        // slow or offline target cannot freeze this frame. Loaders/proxies are
        // staged in a sibling folder and keep their preflight here.
        let staged_create = flavor.needs_loader() || flavor.uses_staged_create();
        if staged_create {
            let occupied = std::fs::read_dir(&dir)
                .map(|mut entries| entries.next().is_some())
                .unwrap_or(false);
            if occupied {
                self.new_server_failure(format!(
                    "The folder {} already has files in it, and Crafthost will not overwrite \
                     them. Choose an empty folder or a new folder name, then press Create \
                     server again.",
                    dir.display()
                ));
                return;
            }
        }
        let mut port = self.new.port;
        if port < 1024 {
            self.new_server_failure("Choose a port between 1024 and 65535, then try again.");
            return;
        }
        let reserved: Vec<u16> = self
            .cfg
            .servers
            .iter()
            .map(|server| minecraft::Properties::load(&server.dir).port())
            .collect();
        if self.new.port_auto && (reserved.contains(&port) || !minecraft::port_is_available(port)) {
            if let Some(free) = minecraft::choose_free_port(port.saturating_add(1), &reserved) {
                port = free;
                self.new.port = free;
                self.new.port_checked = None;
            }
        }
        if reserved.contains(&port) || !minecraft::port_is_available(port) {
            let owner = minecraft::port_owner(port)
                .map(|owner| format!(" ({owner})"))
                .unwrap_or_default();
            self.new_server_failure(format!(
                "Port {port} is already in use{owner}. Pick another port or press Find free port, \
                 then press Create server again."
            ));
            return;
        }
        // Loaders are prepared in a sibling staging folder and only renamed
        // into place after every artifact and the installer have succeeded.
        // In particular, a missing Java runtime must not create this folder.
        if flavor.is_proxy() {
            if self.new.proxy_version.trim().is_empty() {
                self.new_server_failure("Choose a proxy version, then press Create server again.");
                return;
            }
        } else if self.new.version.trim().is_empty()
            || !self
                .version_list
                .iter()
                .any(|version| version.id == self.new.version)
        {
            self.new_server_failure(
                "Choose an available Minecraft version (or press Retry next to the version list), \
                 then press Create server again.",
            );
            return;
        }
        // Loaders/proxies need to know whether the target existed before they
        // rename their staging folder into place. Direct create measures this
        // in the worker, immediately before creating the folder.
        let created_dir = staged_create && !dir.exists();
        if flavor.needs_loader() {
            self.start_loader_create(&name, dir, created_dir);
            return;
        }
        if flavor.uses_staged_create() {
            self.start_software_create(&name, dir, port, created_dir);
            return;
        }
        // The DirectCreate worker creates and owns the folder; nothing here
        // touches the disk, so a slow or offline target cannot freeze the UI
        // before the progress dialog appears.
        let mut cfg = ServerConfig::new(&name, dir.clone());
        cfg.memory_max_mb = self.new.ram;
        cfg.memory_min_mb = (self.new.ram / 2).max(512);
        cfg.tunnel_enabled = self.new.invite_friends;
        cfg.tunnel_provider = self.new.invite_provider;
        cfg.playit_tunnel = self.new.invite_playit_tunnel;
        cfg.tunnel_fallback = self.new.invite_fallback;
        cfg.geyser = self.new.geyser && crate::software::geyser_compatible(flavor);
        cfg.playit_bedrock = self.new.invite_playit_bedrock
            && cfg.playit_tunnel != crate::model::PlayitTunnel::RawUdp;
        cfg.bedrock_port = self.new.bedrock_port;
        cfg.software = software.to_string();
        let auto_start = self.new.start_after_create;
        let geyser_port = (self.new.geyser && crate::software::geyser_compatible(flavor))
            .then_some(self.new.bedrock_port);
        let experimental = self.new.experimental;
        let entry = if flavor.is_paper() {
            cfg.version = self.new.version.trim().to_string();
            None
        } else {
            let entry = self
                .version_list
                .iter()
                .find(|v| v.id == self.new.version)
                .cloned();
            match entry {
                Some(entry) => {
                    cfg.version = entry.id.clone();
                    Some(entry)
                }
                None => {
                    self.new_server_failure(format!(
                        "Minecraft {} is no longer in the version list. Press Retry next to the \
                         version list, choose a version again, then press Create server.",
                        self.new.version.trim()
                    ));
                    return;
                }
            }
        };
        let players = self.new.players;
        let motd = if self.new.motd.trim().is_empty() {
            presets::suggested_motd(&name)
        } else {
            self.new.motd.trim().to_string()
        };
        let world = if self.new.world.trim().is_empty() {
            presets::suggested_world(&name)
        } else {
            self.new.world.trim().to_string()
        };
        let accept_eula = self.new.accept_eula;
        let import_world = self.new.import_world.clone();
        let whitelist_player = self
            .new
            .whitelist
            .then(|| self.new.whitelist_player.trim().to_string());
        self.start_direct_create(DirectCreateRequest {
            config: cfg,
            entry,
            paper: flavor.is_paper(),
            geyser_port,
            experimental,
            accept_eula,
            preset,
            port,
            players,
            motd,
            world,
            import_world,
            whitelist_player,
            auto_start,
        });
    }

    fn eula_dialog(&mut self, ctx: &egui::Context) {
        let Some(id) = self.eula_prompt.clone() else {
            return;
        };
        let Some(cfg) = self.cfg.find(&id).cloned() else {
            self.eula_prompt = None;
            return;
        };
        let mut accept = false;
        let mut cancel = false;
        egui::Window::new("Minecraft EULA")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .default_width(theme::dialog_width(ctx, 470.0))
            .show(ctx, |ui| {
                ui.set_width(theme::dialog_content_width(ui, 450.0));
                ui.label(
                    RichText::new(format!(
                        "\"{}\" cannot start until the Minecraft EULA is accepted.",
                        cfg.name
                    ))
                    .size(13.0),
                );
                ui.add_space(4.0);
                ui.hyperlink_to(
                    RichText::new("Read the Minecraft EULA")
                        .color(theme::accent())
                        .underline(),
                    "https://aka.ms/MinecraftEULA",
                );
                ui.add_space(8.0);
                let agree = ui.checkbox(
                    &mut self.eula_agree,
                    "I have read and accept the Minecraft End User License Agreement",
                );
                if !self.eula_agree {
                    dialog_auto_focus(ctx, "eula-agree", &agree);
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let ready = self.eula_agree;
                    let response = ui.add_enabled(
                        ready,
                        egui::Button::new(
                            RichText::new("Accept and start")
                                .color(if ready {
                                    theme::on_accent()
                                } else {
                                    theme::muted()
                                })
                                .strong(),
                        )
                        .fill(if ready {
                            theme::accent()
                        } else {
                            theme::accent_dim()
                        })
                        .corner_radius(egui::CornerRadius::ZERO)
                        .min_size(egui::vec2(0.0, 30.0)),
                    );
                    if ready {
                        dialog_auto_focus(ctx, "eula-accept", &response);
                    }
                    if response.clicked() {
                        accept = true;
                    }
                    if theme::ghost_button(ui, "Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        if accept {
            match minecraft::accept_eula(&cfg.dir) {
                Ok(()) => {
                    self.eula_prompt = None;
                    self.start_server(&id);
                }
                Err(err) => self.toast(format!("Could not write eula.txt: {err}"), true),
            }
        }
        if cancel {
            self.eula_prompt = None;
        }
    }

    fn remove_dialog(&mut self, ctx: &egui::Context) {
        let Some(id) = self.show_remove.clone() else {
            return;
        };
        let Some(cfg) = self.cfg.find(&id).cloned() else {
            self.show_remove = None;
            return;
        };
        let mut delete_files = false;
        let mut keep_files = false;
        let mut cancel = false;
        egui::Window::new("Delete server")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.set_width(theme::dialog_content_width(ui, 470.0));
                ui.label(
                    RichText::new(format!("Delete \"{}\"?", cfg.name)).size(13.0),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new(
                        "The server is stopped first (graceful, then forced if needed) and its \
                         invite tunnel is closed. Its firewall rule is removed.",
                    )
                    .size(11.5)
                    .color(theme::muted()),
                );
                ui.label(
                    RichText::new(
                        "Active folder jobs are cancelled or allowed to finish their current step \
                         before files are removed. A firewall approval must finish first.",
                    )
                    .size(11.0)
                    .color(theme::muted()),
                );
                ui.label(
                    RichText::new(format!(
                        "This deletes {} and everything in it: worlds, logs, backups, plugin \
                         configs, mods and downloaded jars.",
                        cfg.dir.display()
                    ))
                    .size(11.5)
                    .color(theme::muted()),
                );
                ui.label(
                    RichText::new(format!(
                        "If an older Crafthost install stored backups for this server outside the \
                         folder, that backup folder is deleted too. Scheduled tasks and job records \
                         are removed.{}",
                        if crate::platform::automatic_firewall_supported() {
                            " Windows may ask for administrator approval for the firewall rule."
                        } else {
                            ""
                        }
                    ))
                    .size(11.5)
                    .color(theme::muted()),
                );
                ui.label(
                    RichText::new("This cannot be undone.")
                        .size(11.5)
                        .color(theme::red()),
                );
                ui.add_space(7.0);
                ui.horizontal_wrapped(|ui| {
                    let response = theme::danger_button(ui, "Delete server and files");
                    dialog_auto_focus(ctx, "remove-delete", &response);
                    if response.clicked() {
                        delete_files = true;
                    }
                    if theme::ghost_button(ui, "Remove from app, keep files").clicked() {
                        keep_files = true;
                    }
                    if theme::ghost_button(ui, "Cancel").clicked() {
                        cancel = true;
                    }
                });
                ui.add_space(3.0);
                ui.label(
                    RichText::new(
                        "Remove from app keeps the folder, its backups and the Java firewall rule \
                         untouched; it only forgets the server in Crafthost.",
                    )
                    .size(10.5)
                    .color(theme::muted()),
                );
            });
        if delete_files || keep_files {
            match self.delete_server(&id, keep_files) {
                Ok(outcome) => {
                    for warning in outcome.warnings {
                        self.toast(warning, true);
                    }
                    if keep_files {
                        self.toast(
                            format!(
                                "Removed \"{}\" from Crafthost. Its folder and backups were left untouched.",
                                cfg.name
                            ),
                            false,
                        );
                    } else {
                        self.toast(
                            format!("Deleted \"{}\", its files and its backups.", cfg.name),
                            false,
                        );
                    }
                }
                Err(error) => {
                    self.toast(format!("Could not delete \"{}\": {error}", cfg.name), true);
                }
            }
        }
        if cancel {
            self.show_remove = None;
        }
    }

    fn restore_dialog(&mut self, ctx: &egui::Context) {
        let Some(id) = self.selected.clone() else {
            return;
        };
        let Some(path) = self
            .server_ui
            .get(&id)
            .and_then(|u| u.confirm_restore.clone())
        else {
            return;
        };
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let server_name = self
            .cfg
            .find(&id)
            .map(|cfg| cfg.name.clone())
            .unwrap_or_else(|| "this server".to_string());
        let mut restore = false;
        let mut cancel = false;
        egui::Window::new("Restore backup")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.set_width(theme::dialog_content_width(ui, 430.0));
                ui.label(
                    RichText::new(format!(
                        "This replaces the current world of {server_name}. Continue?"
                    ))
                    .size(13.0)
                    .strong(),
                );
                ui.label(
                    RichText::new(format!(
                        "{name} will replace the world folders in the server folder. Crafthost \
                         first saves the current world as a before-restore backup, so you can \
                         undo this restore once."
                    ))
                    .size(11.5)
                    .color(theme::muted()),
                );
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let response = theme::primary_button(ui, "Restore now");
                    dialog_auto_focus(ctx, "restore-now", &response);
                    if response.clicked() {
                        restore = true;
                    }
                    if theme::ghost_button(ui, "Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        if restore {
            // Re-checks that the server is still stopped, refuses a duplicate or
            // conflicting job, and moves the actual work off the UI thread.
            self.request_restore(&id, path.clone());
            if let Some(state) = self.server_ui.get_mut(&id) {
                state.confirm_restore = None;
            }
        }
        if cancel {
            if let Some(state) = self.server_ui.get_mut(&id) {
                state.confirm_restore = None;
            }
        }
    }

    fn delete_backup_dialog(&mut self, ctx: &egui::Context) {
        let Some(id) = self.selected.clone() else {
            return;
        };
        let Some(path) = self
            .server_ui
            .get(&id)
            .and_then(|u| u.confirm_backup_delete.clone())
        else {
            return;
        };
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let mut delete = false;
        let mut cancel = false;
        egui::Window::new("Delete backup")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.set_width(theme::dialog_content_width(ui, 380.0));
                ui.label(RichText::new(format!("Delete {name} from disk?")).size(13.0));
                ui.label(
                    RichText::new("This cannot be undone.")
                        .size(11.5)
                        .color(theme::red()),
                );
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let response = theme::danger_button(ui, "Delete");
                    dialog_auto_focus(ctx, "delete-backup-delete", &response);
                    if response.clicked() {
                        delete = true;
                    }
                    if theme::ghost_button(ui, "Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        if delete {
            // The list hides Delete while a job owns the folder, but a dialog
            // opened before that job started must not slip past the guard.
            if !self.can_control_server(&id) {
                self.toast("You have view-only access to this server.", true);
            } else if let Some(reason) = self.server_offline_reason(&id) {
                self.toast(reason, true);
            } else if self.job_in_flight(&id) {
                self.toast(
                    "Wait for the running background job to finish before deleting a backup.",
                    true,
                );
            } else {
                let node = match self.node_for_server(&id) {
                    Ok(node) => node,
                    Err(error) => {
                        self.toast(error, true);
                        return;
                    }
                };
                match node.delete_backup(&path) {
                    Ok(()) => {
                        let server_name = self
                            .cfg
                            .find(&id)
                            .map(|cfg| cfg.name.clone())
                            .unwrap_or_else(|| id.clone());
                        self.log_audit(
                            crate::audit::action::BACKUP_DELETE,
                            server_name,
                            format!("Deleted backup {name}"),
                        );
                        self.toast("Backup deleted.", false);
                        self.refresh_backups(&id);
                    }
                    Err(err) => self.toast(format!("Could not delete: {err}"), true),
                }
                if let Some(state) = self.server_ui.get_mut(&id) {
                    state.confirm_backup_delete = None;
                }
            }
        }
        if cancel {
            if let Some(state) = self.server_ui.get_mut(&id) {
                state.confirm_backup_delete = None;
            }
        }
    }
}

struct JoinInviteAddress<'a> {
    provider: crate::model::TunnelProvider,
    playit: Option<&'a playit::ServerTunnels>,
    tunnel_address: Option<&'a str>,
    status: Status,
    java_server: bool,
    playit_tunnel: crate::model::PlayitTunnel,
}

fn join_public_box(
    ui: &mut egui::Ui,
    eyebrow: &str,
    address: &str,
    copy_label: &str,
    copy: &mut bool,
) {
    theme::inset().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(
            RichText::new(eyebrow)
                .size(10.0)
                .strong()
                .color(theme::muted()),
        );
        ui.label(
            RichText::new(address)
                .monospace()
                .size(17.0)
                .strong()
                .color(theme::accent()),
        );
        ui.horizontal(|ui| {
            if theme::ghost_button(ui, copy_label).clicked() {
                *copy = true;
            }
        });
    });
}

fn join_public_row(ui: &mut egui::Ui, label: String, copy_label: &str, copy: &mut bool) {
    ui.label(
        RichText::new(label)
            .monospace()
            .size(11.5)
            .color(theme::text()),
    );
    ui.horizontal(|ui| {
        if theme::ghost_button(ui, copy_label).clicked() {
            *copy = true;
        }
    });
}

/// The invite address is the primary content, so it comes before the raw
/// tunnel controls. The provider radios stay above it, as in the mockup.
fn join_invite_address(
    ui: &mut egui::Ui,
    info: &JoinInviteAddress<'_>,
    copy_primary: &mut bool,
    copy_fallback: &mut bool,
    copy_bedrock: &mut bool,
) {
    match info.provider {
        crate::model::TunnelProvider::Playit => {
            let raw_tcp = info.playit_tunnel == crate::model::PlayitTunnel::RawTcp;
            let raw_udp = info.playit_tunnel == crate::model::PlayitTunnel::RawUdp;
            if let Some(primary) = info.playit.and_then(|server| server.primary.as_ref()) {
                let eyebrow = if info.java_server && !raw_tcp && !raw_udp {
                    "MINECRAFT JAVA ADDRESS"
                } else if raw_udp {
                    "PLAYIT UDP ADDRESS"
                } else {
                    "PLAYIT ADDRESS"
                };
                join_public_box(
                    ui,
                    eyebrow,
                    &primary.address,
                    "Copy playit address",
                    copy_primary,
                );
                if let Some(fallback) = info.playit.and_then(|server| server.fallback.as_ref()) {
                    join_public_row(
                        ui,
                        format!("FALLBACK ADDRESS - {}", fallback.address),
                        "Copy fallback address",
                        copy_fallback,
                    );
                }
                if let Some(bedrock) = info.playit.and_then(|server| server.bedrock.as_ref()) {
                    join_public_row(
                        ui,
                        format!("BEDROCK UDP ADDRESS - {}", bedrock.address),
                        "Copy Bedrock address",
                        copy_bedrock,
                    );
                }
            } else if info.status.is_active() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(
                        RichText::new(
                            "playit.gg is creating the tunnel and waiting for an address...",
                        )
                        .size(10.5)
                        .color(theme::muted()),
                    );
                });
            } else if let Some(last) = info.tunnel_address {
                theme::inset().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new("LAST KNOWN PLAYIT ADDRESS")
                            .size(10.0)
                            .strong()
                            .color(theme::muted()),
                    );
                    ui.label(
                        RichText::new(last)
                            .monospace()
                            .size(15.0)
                            .color(theme::muted()),
                    );
                    ui.horizontal(|ui| {
                        if theme::ghost_button(ui, "Copy last playit address").clicked() {
                            *copy_primary = true;
                        }
                    });
                    ui.label(
                        RichText::new(
                            "The server is stopped. Crafthost keeps this address and reuses the same playit.gg tunnel on the next start. Free playit addresses can change; if playit gives a new one, the new address is shown when it is live.",
                        )
                        .size(9.8)
                        .color(theme::muted()),
                    );
                });
            } else {
                ui.label(
                    RichText::new("The playit.gg address appears when the server starts.")
                        .size(10.5)
                        .color(theme::muted()),
                );
            }
        }
        crate::model::TunnelProvider::Pinggy => {
            if let Some(public) = info.tunnel_address {
                join_public_box(
                    ui,
                    "PINGGY ADDRESS",
                    public,
                    "Copy Pinggy address",
                    copy_primary,
                );
            } else if info.status.is_active() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(
                        RichText::new("Connecting the 60-minute Pinggy tunnel...")
                            .size(10.5)
                            .color(theme::muted()),
                    );
                });
            } else {
                ui.label(
                    RichText::new("The Pinggy address appears when the server starts.")
                        .size(10.5)
                        .color(theme::muted()),
                );
            }
        }
    }
}

/// The join body owns one column split. Every card uses this width, so the
/// columns fill the panel without a cap or per-call maximum-width calls.
fn join_column_width(ui: &egui::Ui) -> f32 {
    let gap = ui.spacing().item_spacing.x;
    ((ui.available_width() - gap) / 2.0).max(260.0)
}

fn join_card_content_width(width: f32) -> f32 {
    (width - f32::from(theme::CARD_MARGIN) * 2.0).max(120.0)
}

/// The picker and its visible label share the card body. Measure the longest
/// label instead of reserving a fixed slice of the column.
fn join_picker_width(ui: &egui::Ui, label: &str) -> f32 {
    let label = ui.painter().layout_no_wrap(
        label.to_string(),
        egui::TextStyle::Body.resolve(ui.style()),
        theme::text(),
    );
    (ui.available_width() - label.size().x - ui.spacing().item_spacing.x).max(180.0)
}

#[derive(Clone, Copy)]
struct JoinLaunchState {
    status: Status,
    source: JoinSource,
    online_mode: bool,
    can_launch: bool,
}

#[allow(clippy::too_many_arguments)]
fn join_can_launch(
    pending: bool,
    job_running: bool,
    client_running: bool,
    address_available: bool,
    source: JoinSource,
    version: &str,
    selected_instance: &str,
    client: Option<&join::Client>,
    proxy: bool,
    catalog_ready: bool,
    client_root: &Path,
    custom_set: bool,
    online_mode: bool,
    installed_client: Option<&crate::installed::InstalledClient>,
    installed_enabled: bool,
) -> bool {
    if pending || job_running || client_running || !address_available {
        return false;
    }
    match source {
        JoinSource::Crafthost => {
            // A version already provisioned stays usable even when the catalog
            // cannot be fetched.
            !proxy
                && (catalog_ready || client_provision::is_ready(client_root, version))
                && !version.trim().is_empty()
                && !online_mode
                && client_provision::launchable_version(version)
        }
        JoinSource::Custom => custom_set,
        JoinSource::Launcher => client.is_some_and(|client| {
            client
                .instances
                .iter()
                .any(|instance| instance.id == selected_instance)
        }),
        JoinSource::Installed => installed_client.is_some() && installed_enabled,
    }
}

/// One card in the Test join tab. This wrapper owns the frame, the column width
/// and the spacing. The header slot owns the note and the optional action. Its
/// row is reserved first, the body runs, then the whole header paints into that
/// saved rect. The Test client action therefore uses this frame's selection
/// without a fixed header height.
fn join_card<State>(
    ui: &mut egui::Ui,
    width: f32,
    title: &str,
    note: impl FnOnce(&State) -> String,
    body: impl FnOnce(&mut egui::Ui) -> State,
    head: Option<impl FnOnce(&mut egui::Ui, State)>,
) {
    let content_width = join_card_content_width(width);
    theme::card().show(ui, |ui| {
        ui.set_width(content_width);
        ui.set_max_width(content_width);

        let header_height = ui.spacing().interact_size.y + ui.spacing().button_padding.y;
        let header_rect =
            egui::Rect::from_min_size(ui.cursor().min, egui::vec2(content_width, header_height));
        ui.add_space(header_height + 6.0);

        let state = body(ui);
        let note = note(&state);
        let mut header_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(header_rect)
                .layout(egui::Layout::top_down(egui::Align::Min)),
        );
        card_header(&mut header_ui, title, &note, |ui| {
            if let Some(head) = head {
                head(ui, state);
            }
        });
    });
    ui.add_space(10.0);
}

/// The launch action lives in the Test client card head, as in the approved
/// layout. Keeping the state rules here means the button and its status labels
/// cannot drift from the launch path.
fn join_launch_action(
    ui: &mut egui::Ui,
    state: JoinLaunchState,
    launch: &mut bool,
    start_and_join: &mut bool,
) {
    if state.status == Status::Running && state.can_launch {
        if theme::ghost_button(ui, "Test join now").clicked() {
            *launch = true;
        }
    } else if state.status == Status::Stopped && state.can_launch {
        if theme::primary_button(ui, "Start & test join").clicked() {
            *start_and_join = true;
        }
    } else if state.status == Status::Starting && state.can_launch {
        ui.label(
            RichText::new("Server is starting...")
                .size(11.5)
                .color(theme::accent()),
        );
    } else if state.status == Status::Stopping {
        ui.label(
            RichText::new("Wait for the server to stop.")
                .size(11.5)
                .color(theme::muted()),
        );
    } else if state.status == Status::Running
        && state.source == JoinSource::Crafthost
        && state.online_mode
    {
        ui.label(
            RichText::new("Account required for this server")
                .size(11.0)
                .color(theme::accent()),
        );
    }
}
