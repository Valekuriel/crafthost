//! Local account management, server sharing, the local sign-in window and the
//! audit table. Flat, dense rows in the app's dark grey and amber style.

use egui::{Align, Align2, Layout, RichText};

use super::common::{card_header, dialog_auto_focus, help_text};
use crate::app::App;
use crate::audit;
use crate::theme;
use crate::users::{
    self, Role, ServerInvite, ServerMember, ServerRole, ServerShare, ShareLevel, UserAccount,
};

enum UserAction {
    Create {
        username: String,
        role: Role,
        password: String,
    },
    DeleteAccount(String),
    Rename {
        user_id: String,
        username: String,
    },
    ChangeRole(String, Role),
    SaveResetPassword(String, String),
    SaveOwnPassword(String, String),
    Share {
        server_id: String,
        user_id: String,
        access: ShareLevel,
    },
    RemoveShare {
        server_id: String,
        user_id: String,
    },
    TransferOwnership {
        server_id: String,
        user_id: String,
    },
    InviteMember {
        server_id: String,
        username: String,
        role: ServerRole,
        ttl_secs: i64,
    },
    AcceptInvite(String),
    ChangeMemberRole {
        server_id: String,
        user_id: String,
        role: ServerRole,
    },
    RemoveMember {
        server_id: String,
        user_id: String,
    },
    SetDisabled(String, bool),
    SignOut,
}

fn role_color(role: Role) -> egui::Color32 {
    match role {
        Role::Owner => theme::accent(),
        Role::Admin => theme::blue(),
        Role::User => theme::muted(),
    }
}

fn labelled_input(
    ui: &mut egui::Ui,
    label: &str,
    value: &mut String,
    width: f32,
    password: bool,
) -> egui::Response {
    let label = ui.label(RichText::new(label).size(10.5).color(theme::muted()));
    let edit = egui::TextEdit::singleline(value)
        .password(password)
        .desired_width(width)
        .margin(egui::Margin::symmetric(7, 5));
    ui.add(edit).labelled_by(label.id)
}

impl App {
    pub fn users_dialog(&mut self, ctx: &egui::Context) {
        if !self.users_ui.open {
            return;
        }
        let Some(actor) = self.current_user().cloned() else {
            self.users_ui.open = false;
            return;
        };
        let users = self.users.users.clone();
        let servers = self.cfg.servers.clone();
        let shares = self.cfg.shares.clone();
        let members = self.cfg.members.clone();
        let invites = self.cfg.invites.clone();
        let manageable: Vec<_> = servers
            .iter()
            .filter(|server| {
                users::server_access(&actor, &server.id, &server.owner, &shares, &members)
                    .can_manage()
            })
            .cloned()
            .collect();
        if self
            .users_ui
            .share_server
            .as_ref()
            .is_none_or(|id| !manageable.iter().any(|server| &server.id == id))
        {
            self.users_ui.share_server = manageable.first().map(|server| server.id.clone());
        }

        let mut open = self.users_ui.open;
        let mut action: Option<UserAction> = None;
        let can_change_roles = users::can_change_roles(&actor);
        let can_create_any = Role::ALL
            .iter()
            .any(|role| users::can_create_role(&actor, *role));
        let actor_has_password = actor.has_password();
        let state = &mut self.users_ui;

        egui::Window::new("Users & access")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .default_width(theme::dialog_width(ctx, 780.0))
            .show(ctx, |ui| {
                ui.set_width(theme::dialog_content_width(ui, 750.0));
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "Signed in as {} ({})",
                            actor.username,
                            actor.role.label()
                        ))
                        .size(12.5)
                        .strong(),
                    );
                    theme::chip(ui, actor.role.label(), role_color(actor.role));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let sign_out = theme::ghost_button(ui, "Sign out");
                        dialog_auto_focus(ctx, "users-sign-out", &sign_out);
                        if sign_out.clicked() {
                            action = Some(UserAction::SignOut);
                        }
                        if !actor_has_password {
                            sign_out.on_disabled_hover_text(
                                "Set a password for this account before signing out.",
                            );
                        }
                    });
                });
                ui.label(
                    RichText::new(actor.role.description())
                        .size(10.5)
                        .color(theme::muted()),
                );
                if let Some(error) = &state.error {
                    ui.label(RichText::new(error).size(11.0).color(theme::red()));
                }
                if let Some(notice) = &state.notice {
                    ui.label(RichText::new(notice).size(11.0).color(theme::accent()));
                }
                ui.add_space(6.0);

                theme::scroll_area(
                    ui,
                    egui::ScrollArea::vertical()
                        .max_height(560.0)
                        .auto_shrink([false, true]),
                    |ui| {
                        accounts_section(
                            ui,
                            state,
                            &actor,
                            &users,
                            can_change_roles,
                            can_create_any,
                            &mut action,
                        );
                        ui.add_space(10.0);
                        own_password_section(ui, state, &actor, &mut action);
                        ui.add_space(10.0);
                        members_section(
                            ui,
                            state,
                            &actor,
                            &users,
                            &servers,
                            &shares,
                            &members,
                            &invites,
                            &mut action,
                        );
                        ui.add_space(10.0);
                        sharing_section(
                            ui,
                            state,
                            &actor,
                            &users,
                            &shares,
                            &manageable,
                            &mut action,
                        );
                    },
                );
            });

        if !open {
            self.users_ui.open = false;
        }
        if let Some(action) = action {
            self.apply_users_action(action);
        }
    }

    fn apply_users_action(&mut self, action: UserAction) {
        self.users_ui.error = None;
        self.users_ui.notice = None;
        match action {
            UserAction::Create {
                username,
                role,
                password,
            } => match self.create_user_account(&username, role, &password) {
                Ok(()) => {
                    let name = username.trim().to_string();
                    self.users_ui.new_username.clear();
                    self.users_ui.new_password.clear();
                    self.users_ui.notice = Some(format!("Created {name} as {}.", role.label()));
                }
                Err(error) => self.users_ui.error = Some(error),
            },
            UserAction::DeleteAccount(id) => {
                if let Err(error) = self.delete_user_account(&id) {
                    self.users_ui.error = Some(error);
                } else {
                    self.users_ui.confirm_delete = None;
                    self.users_ui.password_for = None;
                    self.users_ui.rename_for = None;
                    self.users_ui.rename_value.clear();
                    self.users_ui.notice = Some("Account deleted.".to_string());
                }
            }
            UserAction::Rename { user_id, username } => {
                let old = self
                    .users
                    .find(&user_id)
                    .map(|user| user.username.clone())
                    .unwrap_or_default();
                match self.rename_user_account(&user_id, &username) {
                    Ok(()) => {
                        let new = self
                            .users
                            .find(&user_id)
                            .map(|user| user.username.clone())
                            .unwrap_or_default();
                        self.users_ui.rename_for = None;
                        self.users_ui.rename_value.clear();
                        self.users_ui.notice = Some(if old == new {
                            "Name unchanged.".to_string()
                        } else {
                            format!("Renamed {old} to {new}.")
                        });
                    }
                    Err(error) => self.users_ui.error = Some(error),
                }
            }
            UserAction::ChangeRole(id, role) => match self.change_user_role(&id, role) {
                Ok(()) => {
                    self.users_ui.notice = Some(format!("Role changed to {}.", role.label()));
                }
                Err(error) => self.users_ui.error = Some(error),
            },
            UserAction::SetDisabled(id, disabled) => match self.set_user_disabled(&id, disabled) {
                Ok(()) => {
                    self.users_ui.notice = Some(if disabled {
                        "Account disabled.".to_string()
                    } else {
                        "Account enabled.".to_string()
                    });
                }
                Err(error) => self.users_ui.error = Some(error),
            },
            UserAction::SaveResetPassword(id, password) => {
                match self.reset_user_password(&id, &password) {
                    Ok(()) => {
                        self.users_ui.password_for = None;
                        self.users_ui.password_value.clear();
                        self.users_ui.notice = Some(
                            "Password saved. The user must change it at the next sign-in."
                                .to_string(),
                        );
                    }
                    Err(error) => self.users_ui.error = Some(error),
                }
            }
            UserAction::SaveOwnPassword(password, confirm) => {
                if password != confirm {
                    self.users_ui.error = Some("The two passwords do not match.".to_string());
                } else {
                    match self.change_own_password(&password) {
                        Ok(()) => {
                            self.users_ui.own_password.clear();
                            self.users_ui.own_password_confirm.clear();
                            self.users_ui.notice = Some("Your password is saved.".to_string());
                        }
                        Err(error) => self.users_ui.error = Some(error),
                    }
                }
            }
            UserAction::Share {
                server_id,
                user_id,
                access,
            } => match self.set_server_share(&server_id, &user_id, access) {
                Ok(()) => {
                    self.users_ui.share_user = None;
                    self.users_ui.notice = Some(format!("Sharing saved: {}.", access.label()));
                }
                Err(error) => self.users_ui.error = Some(error),
            },
            UserAction::RemoveShare { server_id, user_id } => {
                match self.remove_server_share(&server_id, &user_id) {
                    Ok(()) => self.users_ui.notice = Some("Share removed.".to_string()),
                    Err(error) => self.users_ui.error = Some(error),
                }
            }
            UserAction::TransferOwnership { server_id, user_id } => {
                let name = self
                    .users
                    .find(&user_id)
                    .map(|user| user.username.clone())
                    .unwrap_or_default();
                match self.transfer_server_ownership(&server_id, &user_id) {
                    Ok(()) => {
                        self.users_ui.confirm_transfer = None;
                        self.users_ui.transfer_user = None;
                        self.users_ui.share_user = None;
                        self.users_ui.notice =
                            Some(format!("Server ownership transferred to {name}."));
                    }
                    Err(error) => self.users_ui.error = Some(error),
                }
            }
            UserAction::InviteMember {
                server_id,
                username,
                role,
                ttl_secs,
            } => match self.invite_server_member(&server_id, &username, role, ttl_secs) {
                Ok(code) => {
                    let name = username.trim().to_string();
                    let server_name = self
                        .cfg
                        .find(&server_id)
                        .map(|server| server.name.clone())
                        .unwrap_or_else(|| "server".to_string());
                    self.users_ui.member_invite_name.clear();
                    self.users_ui.member_invite_result = Some(format!(
                        "Invite for {name} as {} on {server_name}. Code (shown once, expires in {} minutes): {code}",
                        role.label(),
                        ttl_secs / 60
                    ));
                    self.users_ui.notice = Some(format!("Invite created for {name}."));
                }
                Err(error) => self.users_ui.error = Some(error),
            },
            UserAction::AcceptInvite(code) => match self.accept_server_invite(&code) {
                Ok((server, role)) => {
                    self.users_ui.accept_code.clear();
                    self.users_ui.notice = Some(format!("Joined {server} as {}.", role.label()));
                }
                Err(error) => self.users_ui.error = Some(error),
            },
            UserAction::ChangeMemberRole {
                server_id,
                user_id,
                role,
            } => match self.change_server_member_role(&server_id, &user_id, role) {
                Ok(()) => {
                    self.users_ui.confirm_member_role = None;
                    self.users_ui.notice = Some(format!("Member role saved: {}.", role.label()));
                }
                Err(error) => self.users_ui.error = Some(error),
            },
            UserAction::RemoveMember { server_id, user_id } => {
                match self.remove_server_member(&server_id, &user_id) {
                    Ok(()) => {
                        self.users_ui.confirm_member_remove = None;
                        self.users_ui.notice = Some("Member removed.".to_string());
                    }
                    Err(error) => self.users_ui.error = Some(error),
                }
            }
            UserAction::SignOut => match self.sign_out() {
                Ok(()) => {
                    self.users_ui.notice = None;
                }
                Err(error) => self.users_ui.error = Some(error),
            },
        }
    }

    /// The audit table. It shows the newest 500 entries from the central
    /// panel store (or the in-memory log in tests).
    pub fn audit_dialog(&mut self, ctx: &egui::Context) {
        if !self.users_ui.audit_open {
            return;
        }
        if self.current_user().is_none() {
            self.users_ui.audit_open = false;
            return;
        }
        if !self.users_ui.audit_loaded {
            self.refresh_audit();
        }
        let now = audit::unix_now();
        let mut filter_user = self.users_ui.audit_user.clone();
        let mut filter_action = self.users_ui.audit_action.clone();
        let mut filter_range = self.users_ui.audit_range;
        let mut filter_changed = false;
        let entries_count = self.users_ui.audit_entries.len();
        self.users_ui.audit_cache.refresh(
            &self.users_ui.audit_entries,
            self.users_ui.audit_revision,
            &filter_user,
            &filter_action,
            filter_range,
            now,
        );
        let cache = &self.users_ui.audit_cache;
        let users = &cache.users;
        let actions = &cache.actions;
        let filtered = &cache.rows;
        let filtering = !filter_user.is_empty()
            || !filter_action.is_empty()
            || filter_range != audit::TimeRange::All;
        let mut open = self.users_ui.audit_open;
        let mut refresh = false;
        let mut close = false;
        let mut export_csv = false;
        let mut export_json = false;
        let mut apply_retention = false;
        let mut retention_days = self.cfg.audit_retention_days;
        egui::Window::new("Audit log")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .default_width(theme::dialog_width(ctx, 880.0))
            .show(ctx, |ui| {
                ui.set_width(theme::dialog_content_width(ui, 850.0));
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Who did what").size(14.0).strong());
                    let count = if filtering {
                        format!("{} of {} entries", filtered.len(), entries_count)
                    } else {
                        format!("{} entries", entries_count)
                    };
                    theme::chip(ui, &count, theme::muted());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let response = theme::ghost_button(ui, "Close");
                        dialog_auto_focus(ctx, "audit-close", &response);
                        if response.clicked() {
                            close = true;
                        }
                        if theme::ghost_button(ui, "Refresh").clicked() {
                            refresh = true;
                        }
                        if theme::ghost_button(ui, "Export JSON").clicked() {
                            export_json = true;
                        }
                        if theme::ghost_button(ui, "Export CSV").clicked() {
                            export_csv = true;
                        }
                    });
                });
                ui.label(
                    RichText::new(
                        "Local log of server start and stop, config changes, file edits, user and role changes and sharing. Newest first. Filters apply to the newest 500 entries; audit.jsonl keeps the full log.",
                    )
                    .size(10.5)
                    .color(theme::muted()),
                );
                help_text(
                    ui,
                    "User, Action and Time narrow the list. Clear filters shows all entries again. Refresh loads new entries from the local log.",
                );
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    let user_label =
                        ui.label(RichText::new("User").size(10.5).color(theme::muted()));
                    let mut chosen_user = filter_user.clone();
                    let combo = theme::combo_box(
                        ui,
                        egui::ComboBox::from_id_salt("audit-filter-user")
                            .selected_text(if filter_user.is_empty() {
                                "All users".to_string()
                            } else {
                                filter_user.clone()
                            })
                            .width(130.0),
                        |ui| {
                            ui.selectable_value(&mut chosen_user, String::new(), "All users");
                            for user in users {
                                ui.selectable_value(&mut chosen_user, user.clone(), user);
                            }
                        },
                    )
                    .response
                    .labelled_by(user_label.id);
                    combo.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::WidgetType::ComboBox, true, "User")
                    });
                    if chosen_user != filter_user {
                        filter_user = chosen_user;
                        filter_changed = true;
                    }
                    let action_label =
                        ui.label(RichText::new("Action").size(10.5).color(theme::muted()));
                    let mut chosen_action = filter_action.clone();
                    let combo = theme::combo_box(
                        ui,
                        egui::ComboBox::from_id_salt("audit-filter-action")
                            .selected_text(if filter_action.is_empty() {
                                "All actions".to_string()
                            } else {
                                audit::action_label(&filter_action).to_string()
                            })
                            .width(150.0),
                        |ui| {
                            ui.selectable_value(
                                &mut chosen_action,
                                String::new(),
                                "All actions",
                            );
                            for action in actions {
                                ui.selectable_value(
                                    &mut chosen_action,
                                    action.clone(),
                                    audit::action_label(action),
                                );
                            }
                        },
                    )
                    .response
                    .labelled_by(action_label.id);
                    combo.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::WidgetType::ComboBox, true, "Action")
                    });
                    if chosen_action != filter_action {
                        filter_action = chosen_action;
                        filter_changed = true;
                    }
                    let range_label =
                        ui.label(RichText::new("Time").size(10.5).color(theme::muted()));
                    let mut chosen_range = filter_range;
                    let combo = theme::combo_box(
                        ui,
                        egui::ComboBox::from_id_salt("audit-filter-range")
                            .selected_text(filter_range.label())
                            .width(120.0),
                        |ui| {
                            for range in audit::TimeRange::ALL {
                                ui.selectable_value(&mut chosen_range, range, range.label());
                            }
                        },
                    )
                    .response
                    .labelled_by(range_label.id);
                    combo.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::WidgetType::ComboBox, true, "Time")
                    });
                    if chosen_range != filter_range {
                        filter_range = chosen_range;
                        filter_changed = true;
                    }
                    if filtering && theme::ghost_button(ui, "Clear filters").clicked() {
                        filter_user.clear();
                        filter_action.clear();
                        filter_range = audit::TimeRange::All;
                        filter_changed = true;
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    let label = ui.label(
                        RichText::new("Keep audit entries")
                            .size(10.5)
                            .color(theme::muted()),
                    );
                    theme::combo_box(
                        ui,
                        egui::ComboBox::from_id_salt("audit-retention")
                            .selected_text(match retention_days {
                                0 => "All entries".to_string(),
                                days => format!("{days} days"),
                            })
                            .width(130.0),
                        |ui| {
                            ui.selectable_value(&mut retention_days, 0, "All entries");
                            ui.selectable_value(&mut retention_days, 30, "30 days");
                            ui.selectable_value(&mut retention_days, 90, "90 days");
                            ui.selectable_value(&mut retention_days, 365, "365 days");
                        },
                    )
                    .response
                    .labelled_by(label.id);
                    if theme::ghost_button(ui, "Apply retention").clicked() {
                        apply_retention = true;
                    }
                });
                ui.add_space(6.0);
                let widths = [128.0_f32, 84.0, 100.0, 132.0, 280.0];
                ui.horizontal(|ui| {
                    for (width, title) in widths
                        .iter()
                        .zip(["TIME", "USER", "ACTION", "TARGET", "DETAIL"])
                    {
                        audit_cell(ui, *width, title, true, theme::muted(), title);
                    }
                });
                ui.add_space(2.0);
                const AUDIT_ROW_HEIGHT: f32 = 25.0;
                theme::inset().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    if entries_count == 0 {
                        ui.label(
                            RichText::new("No actions logged yet.")
                                .size(12.0)
                                .color(theme::muted()),
                        );
                    } else if filtered.is_empty() {
                        ui.label(
                            RichText::new("No entries match these filters.")
                                .size(12.0)
                                .color(theme::muted()),
                        );
                    } else {
                        // Only the rows inside the viewport are laid out, so a
                        // full 500-entry log does not build every row per frame.
                        theme::scroll_area_rows(
                            ui,
                            egui::ScrollArea::vertical()
                                .max_height(460.0)
                                .auto_shrink([false, true]),
                            AUDIT_ROW_HEIGHT,
                            filtered.len(),
                            |ui, row_range| {
                            for row in &filtered[row_range] {
                                let entry = &row.entry;
                                let color = if entry.action == audit::action::SERVER_STOP
                                    || entry.action == audit::action::SERVER_KILL
                                    || entry.action == audit::action::USER_DELETE
                                    || entry.action == audit::action::SERVER_DELETE
                                {
                                    theme::red()
                                } else {
                                    theme::accent()
                                };
                                ui.horizontal(|ui| {
                                    audit_cell(
                                        ui,
                                        widths[0],
                                        &row.time_label,
                                        false,
                                        theme::muted(),
                                        &row.time_label,
                                    );
                                    audit_cell(
                                        ui,
                                        widths[1],
                                        &entry.actor,
                                        true,
                                        theme::text(),
                                        &entry.actor,
                                    );
                                    audit_cell(
                                        ui,
                                        widths[2],
                                        &row.action_label,
                                        false,
                                        color,
                                        &entry.action,
                                    );
                                    audit_cell(
                                        ui,
                                        widths[3],
                                        &entry.target,
                                        false,
                                        theme::text(),
                                        &entry.target,
                                    );
                                    audit_cell(
                                        ui,
                                        widths[4],
                                        &entry.detail,
                                        false,
                                        theme::text(),
                                        &entry.detail,
                                    );
                                });
                                ui.separator();
                            }
                            },
                        );
                    }
                });
            });
        if filter_changed {
            self.users_ui.audit_user = filter_user;
            self.users_ui.audit_action = filter_action;
            self.users_ui.audit_range = filter_range;
        }
        if !open || close {
            self.users_ui.audit_open = false;
        }
        if refresh {
            self.refresh_audit();
        }
        if export_csv {
            self.export_audit(false);
        }
        if export_json {
            self.export_audit(true);
        }
        if apply_retention {
            self.apply_audit_retention(retention_days);
        }
    }

    /// The blocking window shown after the idle timer locked the session. It
    /// asks for the signed-in account's password again. Background jobs keep
    /// running while this is open.
    pub fn lock_dialog(&mut self, ctx: &egui::Context) {
        if !self.session_locked {
            return;
        }
        let Some(user) = self.current_user().cloned() else {
            return;
        };
        let mut attempt = false;
        let mut sign_out = false;
        let state = &mut self.users_ui;
        egui::Window::new("Crafthost is locked")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .default_width(theme::dialog_width(ctx, 400.0))
            .show(ctx, |ui| {
                ui.set_width(theme::dialog_content_width(ui, 380.0));
                ui.label(
                    RichText::new("Session locked after inactivity")
                        .size(14.0)
                        .strong(),
                );
                ui.label(
                    RichText::new(format!(
                        "Enter the password for {} to continue.",
                        user.username
                    ))
                    .size(11.0)
                    .color(theme::muted()),
                );
                ui.add_space(6.0);
                let password =
                    labelled_input(ui, "Password", &mut state.lock_password, 360.0, true);
                dialog_auto_focus(ctx, "lock-password", &password);
                let entered =
                    password.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
                if let Some(error) = &state.lock_error {
                    ui.label(RichText::new(error).size(11.0).color(theme::red()));
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if theme::primary_button(ui, "Unlock").clicked() || entered {
                        attempt = true;
                    }
                    if theme::ghost_button(ui, "Sign out").clicked() {
                        sign_out = true;
                    }
                });
            });
        if attempt {
            let password = self.users_ui.lock_password.clone();
            if self.unlock_session(&password).is_err() {
                self.users_ui.lock_password.clear();
            }
        }
        if sign_out {
            let _ = self.sign_out();
        }
    }

    /// Blocking dialog after an administrator reset. The signed-in account
    /// must choose a new password before the server workspace is available.
    pub fn forced_password_change_dialog(&mut self, ctx: &egui::Context) {
        let Some(user) = self.current_user().cloned() else {
            return;
        };
        if !user.needs_password_change() {
            return;
        }
        let mut save = false;
        let mut sign_out = false;
        let state = &mut self.users_ui;
        egui::Window::new("Change your password")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .default_width(theme::dialog_width(ctx, 420.0))
            .show(ctx, |ui| {
                ui.set_width(theme::dialog_content_width(ui, 400.0));
                ui.label(
                    RichText::new(format!(
                        "An administrator reset the password for {}. Choose a new password before continuing.",
                        user.username
                    ))
                    .size(11.5)
                    .color(theme::text()),
                );
                ui.add_space(6.0);
                let new_password = labelled_input(
                    ui,
                    "New password",
                    &mut state.own_password,
                    380.0,
                    true,
                );
                dialog_auto_focus(ctx, "forced-password", &new_password);
                let confirm = labelled_input(
                    ui,
                    "Confirm new password",
                    &mut state.own_password_confirm,
                    380.0,
                    true,
                );
                let entered =
                    confirm.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
                if let Some(error) = &state.error {
                    ui.label(RichText::new(error).size(11.0).color(theme::red()));
                }
                label_password_rule(ui);
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if theme::primary_button(ui, "Save new password").clicked() || entered {
                        save = true;
                    }
                    if theme::ghost_button(ui, "Sign out").clicked() {
                        sign_out = true;
                    }
                });
            });
        if save {
            let password = self.users_ui.own_password.clone();
            let confirm = self.users_ui.own_password_confirm.clone();
            if password != confirm {
                self.users_ui.error = Some("The two passwords do not match.".to_string());
            } else {
                match self.change_own_password(&password) {
                    Ok(()) => {
                        self.users_ui.own_password.clear();
                        self.users_ui.own_password_confirm.clear();
                        self.users_ui.error = None;
                        self.users_ui.notice = Some("Your password is saved.".to_string());
                    }
                    Err(error) => self.users_ui.error = Some(error),
                }
            }
        }
        if sign_out {
            let _ = self.sign_out();
        }
    }

    /// The blocking local sign-in window shown after Sign out or when no valid
    /// local session exists. It draws only the title bar and this window.
    pub fn login_dialog(&mut self, ctx: &egui::Context) {
        let mut attempt = false;
        let state = &mut self.users_ui;
        egui::Window::new("Sign in to Crafthost")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .default_width(theme::dialog_width(ctx, 400.0))
            .show(ctx, |ui| {
                ui.set_width(theme::dialog_content_width(ui, 380.0));
                ui.label(
                    RichText::new("Local accounts on this computer. Sessions stay on this device.")
                        .size(10.5)
                        .color(theme::muted()),
                );
                ui.add_space(6.0);
                let user = labelled_input(ui, "User name", &mut state.login_username, 360.0, false);
                dialog_auto_focus(ctx, "login-user", &user);
                let password =
                    labelled_input(ui, "Password", &mut state.login_password, 360.0, true);
                let entered =
                    password.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
                if let Some(error) = &state.login_error {
                    ui.label(RichText::new(error).size(11.0).color(theme::red()));
                }
                ui.add_space(4.0);
                if theme::primary_button(ui, "Sign in").clicked() || entered {
                    attempt = true;
                }
            });
        if attempt {
            let username = self.users_ui.login_username.clone();
            let password = self.users_ui.login_password.clone();
            if let Err(error) = self.sign_in(&username, &password) {
                self.users_ui.login_error = Some(error);
                self.users_ui.login_password.clear();
            }
        }
    }
}

fn accounts_section(
    ui: &mut egui::Ui,
    state: &mut crate::app::UsersUi,
    actor: &UserAccount,
    users: &[UserAccount],
    can_change_roles: bool,
    can_create_any: bool,
    action: &mut Option<UserAction>,
) {
    theme::card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        card_header(
            ui,
            "Accounts",
            "Local users on this computer. Passwords are stored as Argon2id hashes.",
            |_| {},
        );
        help_text(
            ui,
            "Owner manages every user and server. Admin manages normal user accounts. User sees only servers it owns or that are shared with it.",
        );
        if users.is_empty() {
            ui.label(
                RichText::new("No accounts yet.")
                    .size(12.0)
                    .color(theme::muted()),
            );
        }
        for user in users {
            egui::Frame::new()
                .inner_margin(egui::Margin::symmetric(0, 5))
                .show(ui, |ui| {
                    let rect = ui.max_rect();
                    ui.painter().hline(
                        rect.x_range(),
                        rect.bottom() - 0.5,
                        egui::Stroke::new(1.0_f32, theme::line()),
                    );
                    ui.horizontal(|ui| {
                        ui.allocate_ui_with_layout(
                            egui::vec2(190.0, 24.0),
                            Layout::left_to_right(Align::Center),
                            |ui| {
                                ui.label(
                                    RichText::new(&user.username)
                                        .size(12.0)
                                        .strong()
                                        .color(theme::text_strong()),
                                );
                                if user.id == actor.id {
                                    theme::chip(ui, "you", theme::accent());
                                }
                                if user.disabled {
                                    theme::chip(ui, "Disabled", theme::red());
                                }
                                if user.needs_password_change() {
                                    theme::chip(ui, "Must change password", theme::accent());
                                }
                            },
                        );
                        let can_manage = users::can_manage_user(actor, user);
                        if can_change_roles && user.id != actor.id {
                            let mut picked = user.role;
                            theme::combo_box(
                                ui,
                                egui::ComboBox::from_id_salt(("account-role", &user.id))
                                    .selected_text(picked.label())
                                    .width(82.0),
                                |ui| {
                                    for role in Role::ALL {
                                        ui.selectable_value(&mut picked, role, role.label())
                                            .on_hover_text(role.description());
                                    }
                                },
                            )
                            .response
                            .on_hover_text(format!("Role for {}", user.username));
                            if picked != user.role {
                                *action = Some(UserAction::ChangeRole(user.id.clone(), picked));
                            }
                        } else {
                            theme::chip(ui, user.role.label(), role_color(user.role));
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if can_manage {
                                let toggle = if user.disabled { "Enable" } else { "Disable" };
                                if theme::ghost_button(ui, toggle).clicked() {
                                    *action =
                                        Some(UserAction::SetDisabled(user.id.clone(), !user.disabled));
                                }
                                if state.confirm_delete.as_deref() == Some(user.id.as_str()) {
                                    if theme::danger_button(ui, "Delete account").clicked() {
                                        *action = Some(UserAction::DeleteAccount(user.id.clone()));
                                    }
                                    if theme::ghost_button(ui, "Cancel delete").clicked() {
                                        state.confirm_delete = None;
                                    }
                                } else if theme::ghost_button(ui, "Delete").clicked() {
                                    state.confirm_delete = Some(user.id.clone());
                                    state.password_for = None;
                                    state.rename_for = None;
                                    state.rename_value.clear();
                                }
                                if state.password_for.as_deref() == Some(user.id.as_str()) {
                                    if theme::primary_button(ui, "Save password").clicked() {
                                        *action = Some(UserAction::SaveResetPassword(
                                            user.id.clone(),
                                            state.password_value.clone(),
                                        ));
                                    }
                                    if theme::ghost_button(ui, "Cancel password").clicked() {
                                        state.password_for = None;
                                        state.password_value.clear();
                                    }
                                } else if theme::ghost_button(ui, "Set password").clicked() {
                                    state.password_for = Some(user.id.clone());
                                    state.password_value.clear();
                                    state.confirm_delete = None;
                                    state.rename_for = None;
                                    state.rename_value.clear();
                                }
                            }
                            if (user.id == actor.id || can_manage)
                                && state.rename_for.as_deref() != Some(user.id.as_str())
                                && theme::ghost_button(ui, &format!("Rename {}", user.username))
                                    .clicked()
                            {
                                state.rename_for = Some(user.id.clone());
                                state.rename_value = user.username.clone();
                                state.confirm_delete = None;
                                state.password_for = None;
                                state.password_value.clear();
                            }
                        });
                    });
                    if state.confirm_delete.as_deref() == Some(user.id.as_str()) {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!(
                                    "Delete {}? Its shares are removed. Its servers stay owned by the account id until an owner reassigns them.",
                                    user.username
                                ))
                                .size(10.5)
                                .color(theme::red()),
                            );
                        });
                    }
                    if state.password_for.as_deref() == Some(user.id.as_str()) {
                        ui.horizontal(|ui| {
                            labelled_input(
                                ui,
                                &format!("New password for {}", user.username),
                                &mut state.password_value,
                                220.0,
                                true,
                            );
                            label_password_rule(ui);
                        });
                    }
                    if state.rename_for.as_deref() == Some(user.id.as_str()) {
                        ui.horizontal(|ui| {
                            labelled_input(
                                ui,
                                &format!("New name for {}", user.username),
                                &mut state.rename_value,
                                220.0,
                                false,
                            );
                            if theme::primary_button(ui, "Save name").clicked() {
                                *action = Some(UserAction::Rename {
                                    user_id: user.id.clone(),
                                    username: state.rename_value.clone(),
                                });
                            }
                            if theme::ghost_button(ui, "Cancel rename").clicked() {
                                state.rename_for = None;
                                state.rename_value.clear();
                            }
                        });
                    }
                });
        }

        help_text(
            ui,
            "Role changes take effect at once. Set password replaces that account's password. Rename changes the sign-in name. Delete removes the account and its shares after confirmation.",
        );
        ui.add_space(4.0);
        theme::separator(ui);
        if !can_create_any {
            ui.label(
                RichText::new("Your role cannot add accounts.")
                    .size(11.0)
                    .color(theme::muted()),
            );
            return;
        }
        theme::section_title(ui, "ADD ACCOUNT", "A new user can sign in here with its own password");
        if !actor.has_password() {
            ui.label(
                RichText::new(
                    "Set your own password below first. Then you can add other people.",
                )
                .size(11.0)
                .color(theme::accent()),
            );
            return;
        }
        ui.horizontal_wrapped(|ui| {
            labelled_input(
                ui,
                "New user name",
                &mut state.new_username,
                170.0,
                false,
            );
            labelled_input(
                ui,
                "New account password",
                &mut state.new_password,
                190.0,
                true,
            );
            if actor.role == Role::Owner {
                ui.label(
                    RichText::new("New account role")
                        .size(10.5)
                        .color(theme::muted()),
                );
                theme::combo_box(
                    ui,
                    egui::ComboBox::from_id_salt("new-account-role")
                        .selected_text(state.new_role.label())
                        .width(82.0),
                    |ui| {
                        for role in Role::ALL {
                            ui.selectable_value(&mut state.new_role, role, role.label())
                                .on_hover_text(role.description());
                        }
                    },
                );
            } else {
                theme::chip(ui, Role::User.label(), role_color(Role::User));
            }
            if theme::primary_button(ui, "Create user").clicked() {
                *action = Some(UserAction::Create {
                    username: state.new_username.clone(),
                    role: state.new_role,
                    password: state.new_password.clone(),
                });
            }
        });
        help_text(
            ui,
            "New user name is the sign-in name. Role sets what the account can manage. The password must meet the rule below.",
        );
        label_password_rule(ui);
    });
}

fn label_password_rule(ui: &mut egui::Ui) {
    ui.label(
        RichText::new(format!(
            "At least {} characters. The password is never stored as text.",
            users::MIN_PASSWORD_CHARS
        ))
        .size(10.0)
        .color(theme::muted()),
    );
}

fn own_password_section(
    ui: &mut egui::Ui,
    state: &mut crate::app::UsersUi,
    actor: &UserAccount,
    action: &mut Option<UserAction>,
) {
    theme::card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        let title = if actor.has_password() {
            "Your password"
        } else {
            "Set the owner password"
        };
        let note = if actor.has_password() {
            "Change the password for the signed-in account"
        } else {
            "The first local owner starts without a password"
        };
        card_header(ui, title, note, |_| {});
        if !actor.has_password() {
            ui.label(
                RichText::new(
                    "This account signs in automatically until a password is set. Set one before you add other users or share servers.",
                )
                .size(11.0)
                .color(theme::accent()),
            );
            ui.add_space(2.0);
        }
        ui.horizontal_wrapped(|ui| {
            labelled_input(
                ui,
                "Your new password",
                &mut state.own_password,
                190.0,
                true,
            );
            labelled_input(
                ui,
                "Confirm your password",
                &mut state.own_password_confirm,
                190.0,
                true,
            );
            if theme::primary_button(ui, "Save your password").clicked() {
                *action = Some(UserAction::SaveOwnPassword(
                    state.own_password.clone(),
                    state.own_password_confirm.clone(),
                ));
            }
        });
        help_text(
            ui,
            "Used to sign in on the desktop, in the web panel and after the idle lock. Type the new password twice.",
        );
        label_password_rule(ui);
    });
}

#[allow(clippy::too_many_arguments)]
fn members_section(
    ui: &mut egui::Ui,
    state: &mut crate::app::UsersUi,
    actor: &UserAccount,
    users: &[UserAccount],
    servers: &[crate::model::ServerConfig],
    shares: &[ServerShare],
    members: &[ServerMember],
    invites: &[ServerInvite],
    action: &mut Option<UserAction>,
) {
    theme::card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        card_header(
            ui,
            "Server users and roles",
            "Owner, Admin, Operator and Viewer per server",
            |_| {},
        );
        help_text(
            ui,
            "Invite an existing account by name and role. The invite is a one-time code that expires; no email is sent. Owner manages everything, Admin adds settings and users, Operator runs the server, commands and files, Viewer can only look.",
        );
        ui.horizontal_wrapped(|ui| {
            let label = ui.label(RichText::new("Invite code").size(10.5).color(theme::muted()));
            let edit = ui.add(
                egui::TextEdit::singleline(&mut state.accept_code)
                    .hint_text("Paste the one-time code")
                    .desired_width(220.0),
            );
            edit.labelled_by(label.id);
            if ui
                .add_enabled(
                    !state.accept_code.trim().is_empty(),
                    egui::Button::new(RichText::new("Accept invite").size(11.0)),
                )
                .clicked()
            {
                *action = Some(UserAction::AcceptInvite(state.accept_code.clone()));
            }
        });
        ui.add_space(8.0);

        let visible_servers: Vec<_> = servers
            .iter()
            .filter(|server| {
                users::server_access(actor, &server.id, &server.owner, shares, members).can_view()
            })
            .collect();
        if visible_servers.is_empty() {
            ui.label(
                RichText::new("No server is visible to this account yet.")
                    .size(11.5)
                    .color(theme::muted()),
            );
            return;
        }
        let selected_id = state
            .member_server
            .clone()
            .filter(|id| visible_servers.iter().any(|server| &server.id == id))
            .unwrap_or_else(|| visible_servers[0].id.clone());
        let Some(server) = visible_servers.iter().find(|server| server.id == selected_id) else {
            return;
        };
        let access = users::server_access(actor, &server.id, &server.owner, shares, members);
        let can_manage_users = access.can_manage_users();
        ui.horizontal_wrapped(|ui| {
            let label = ui.label(RichText::new("Server").size(10.5).color(theme::muted()));
            let mut picked = server.id.clone();
            theme::combo_box(
                ui,
                egui::ComboBox::from_id_salt("member-server")
                    .selected_text(server.name.clone())
                    .width(220.0),
                |ui| {
                    for item in &visible_servers {
                        ui.selectable_value(&mut picked, item.id.clone(), &item.name);
                    }
                },
            )
            .response
            .labelled_by(label.id);
            if picked != server.id {
                state.member_server = Some(picked);
                state.member_invite_result = None;
                state.confirm_member_role = None;
                state.confirm_member_remove = None;
            }
        });
        ui.add_space(4.0);

        let owners = users::owner_count(&server.owner, members, &server.id);
        let mut rows: Vec<(&UserAccount, ServerRole, bool)> = Vec::new();
        if let Some(owner) = users.iter().find(|user| user.id == server.owner) {
            rows.push((owner, ServerRole::Owner, true));
        }
        for member in members.iter().filter(|member| member.server_id == server.id) {
            if let Some(user) = users.iter().find(|user| user.id == member.user_id) {
                if !rows.iter().any(|(existing, _, _)| existing.id == user.id) {
                    rows.push((user, member.role, false));
                }
            }
        }
        for share in shares.iter().filter(|share| share.server_id == server.id) {
            if let Some(user) = users.iter().find(|user| user.id == share.user_id) {
                if !rows.iter().any(|(existing, _, _)| existing.id == user.id) {
                    if let Some(role) = share.access.access().role() {
                        rows.push((user, role, false));
                    }
                }
            }
        }
        if rows.is_empty() {
            ui.label(
                RichText::new("No account has access to this server yet.")
                    .size(11.0)
                    .color(theme::muted()),
            );
        }
        for (user, role, is_server_owner) in rows {
            let last_owner = role == ServerRole::Owner && owners <= 1 && !is_server_owner;
            ui.horizontal(|ui| {
                ui.allocate_ui_with_layout(
                    egui::vec2(190.0, 24.0),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.label(
                            RichText::new(&user.username)
                                .size(12.0)
                                .strong()
                                .color(theme::text_strong()),
                        );
                        if is_server_owner {
                            theme::chip(ui, "Server owner", theme::accent());
                        }
                    },
                );
                let can_change = users::can_change_member(
                    &actor.id,
                    access,
                    &user.id,
                    Some(role),
                    Some(if role == ServerRole::Owner {
                        ServerRole::Admin
                    } else {
                        ServerRole::Viewer
                    }),
                    is_server_owner,
                    owners,
                );
                let mut next_role = role;
                let combo = ui.add_enabled_ui(can_change.is_ok(), |ui| {
                    theme::combo_box(
                        ui,
                        egui::ComboBox::from_id_salt(("member-role", &server.id, &user.id))
                            .selected_text(role.label())
                            .width(100.0),
                        |ui| {
                            for option in ServerRole::ALL {
                                if option != role && users::can_assign_role(access, option).is_err() {
                                    continue;
                                }
                                ui.selectable_value(&mut next_role, option, option.label());
                            }
                        },
                    );
                });
                if let Err(reason) = &can_change {
                    combo.response.on_disabled_hover_text(reason);
                }
                if next_role != role {
                    state.confirm_member_role = Some((server.id.clone(), user.id.clone(), next_role));
                }
                if let Some((pending_server, pending_user, pending_role)) =
                    &state.confirm_member_role
                {
                    if pending_server == &server.id && pending_user == &user.id {
                        if actor.id == user.id {
                            state.confirm_member_role = None;
                        } else {
                            ui.label(
                                RichText::new(format!("Change to {}?", pending_role.label()))
                                    .size(11.0)
                                    .color(theme::text()),
                            );
                            if ui
                                .add(egui::Button::new(RichText::new("Confirm").size(11.0)))
                                .clicked()
                            {
                                *action = Some(UserAction::ChangeMemberRole {
                                    server_id: server.id.clone(),
                                    user_id: user.id.clone(),
                                    role: *pending_role,
                                });
                            }
                            if ui.button(RichText::new("Cancel").size(11.0)).clicked() {
                                state.confirm_member_role = None;
                            }
                        }
                    }
                }
                if !is_server_owner {
                    let can_remove = users::can_change_member(
                        &actor.id,
                        access,
                        &user.id,
                        Some(role),
                        None,
                        is_server_owner,
                        owners,
                    );
                    let remove = ui.add_enabled(
                        can_remove.is_ok(),
                        egui::Button::new(RichText::new("Remove").size(11.0)),
                    );
                    let remove_clicked = remove.clicked();
                    if let Err(reason) = &can_remove {
                        remove.on_disabled_hover_text(reason);
                    }
                    if remove_clicked {
                        state.confirm_member_remove = Some((server.id.clone(), user.id.clone()));
                    }
                    if last_owner {
                        ui.label(
                            RichText::new("Last owner")
                                .size(10.0)
                                .color(theme::muted()),
                        );
                    }
                }
                if let Some((pending_server, pending_user)) = &state.confirm_member_remove {
                    if pending_server == &server.id && pending_user == &user.id {
                        ui.label(
                            RichText::new(format!("Remove {} from {}?", user.username, server.name))
                                .size(11.0)
                                .color(theme::text()),
                        );
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("Confirm remove").size(11.0).color(theme::red()),
                                ),
                            )
                            .clicked()
                        {
                            *action = Some(UserAction::RemoveMember {
                                server_id: server.id.clone(),
                                user_id: user.id.clone(),
                            });
                        }
                        if ui.button(RichText::new("Cancel").size(11.0)).clicked() {
                            state.confirm_member_remove = None;
                        }
                    }
                }
            });
        }

        let pending: Vec<&ServerInvite> = invites
            .iter()
            .filter(|invite| invite.server_id == server.id)
            .collect();
        if !pending.is_empty() {
            ui.add_space(4.0);
            ui.label(
                RichText::new("Pending invites")
                    .size(10.5)
                    .color(theme::muted()),
            );
            for invite in pending {
                ui.label(
                    RichText::new(format!(
                        "{} as {} - expires {}",
                        invite.username,
                        invite.role.label(),
                        crate::schedule::format_time(invite.expires_at)
                    ))
                    .size(11.0)
                    .color(theme::text()),
                );
            }
        }
        ui.add_space(6.0);
        if can_manage_users {
            ui.horizontal_wrapped(|ui| {
                let name_label =
                    ui.label(RichText::new("Invite account").size(10.5).color(theme::muted()));
                ui.add(
                    egui::TextEdit::singleline(&mut state.member_invite_name)
                        .hint_text("Existing account name")
                        .desired_width(160.0),
                )
                .labelled_by(name_label.id);
                let role_label =
                    ui.label(RichText::new("Role").size(10.5).color(theme::muted()));
                theme::combo_box(
                    ui,
                    egui::ComboBox::from_id_salt("member-invite-role")
                        .selected_text(state.member_invite_role.label())
                        .width(100.0),
                    |ui| {
                        for role in ServerRole::ALL {
                            if users::can_assign_role(access, role).is_ok() {
                                ui.selectable_value(
                                    &mut state.member_invite_role,
                                    role,
                                    role.label(),
                                );
                            }
                        }
                    },
                )
                .response
                .labelled_by(role_label.id);
                let minutes_label =
                    ui.label(RichText::new("Expires in minutes").size(10.5).color(theme::muted()));
                ui.add(
                    egui::DragValue::new(&mut state.member_invite_minutes)
                        .range(5..=10_080)
                        .speed(5.0),
                )
                .labelled_by(minutes_label.id);
                let trimmed = state.member_invite_name.trim().to_string();
                if ui
                    .add_enabled(
                        !trimmed.is_empty(),
                        egui::Button::new(RichText::new("Create invite").size(11.0)),
                    )
                    .clicked()
                {
                    *action = Some(UserAction::InviteMember {
                        server_id: server.id.clone(),
                        username: trimmed,
                        role: state.member_invite_role,
                        ttl_secs: state.member_invite_minutes * 60,
                    });
                }
            });
        }
        if let Some(result) = &state.member_invite_result {
            ui.add_space(4.0);
            ui.label(
                RichText::new(result)
                    .size(11.0)
                    .color(theme::accent()),
            );
        }
    });
}

fn sharing_section(
    ui: &mut egui::Ui,
    state: &mut crate::app::UsersUi,
    actor: &UserAccount,
    users: &[UserAccount],
    shares: &[ServerShare],
    manageable: &[crate::model::ServerConfig],
    action: &mut Option<UserAction>,
) {
    theme::card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        card_header(
            ui,
            "Server sharing",
            "View or control for one server at a time",
            |_| {},
        );
        help_text(
            ui,
            "Pick a server and a user, then choose View or Control. View can look but not change; Control can manage the server. Only the server owner or an Owner account can share.",
        );
        if manageable.is_empty() {
            ui.label(
                RichText::new(
                    "No server is yours to share yet. The server owner or an owner-role account can share a server.",
                )
                .size(11.5)
                .color(theme::muted()),
            );
            return;
        }
        let selected_id = state
            .share_server
            .clone()
            .filter(|id| manageable.iter().any(|server| &server.id == id))
            .unwrap_or_else(|| {
                manageable
                    .first()
                    .map(|server| server.id.clone())
                    .unwrap_or_default()
            });
        let Some(selected) = manageable
            .iter()
            .find(|server| server.id == selected_id)
        else {
            return;
        };
        ui.horizontal_wrapped(|ui| {
            let label = ui.label(RichText::new("Server to share").size(10.5).color(theme::muted()));
            let mut picked = selected_id.clone();
            theme::combo_box(
                ui,
                egui::ComboBox::from_id_salt("share-server")
                    .selected_text(selected.name.clone())
                    .width(220.0),
                |ui| {
                    for server in manageable {
                        ui.selectable_value(&mut picked, server.id.clone(), &server.name);
                    }
                },
            )
            .response
            .labelled_by(label.id);
            if picked != selected_id {
                state.share_server = Some(picked);
                state.share_user = None;
                state.transfer_user = None;
                state.confirm_transfer = None;
            }
            let owner = users
                .iter()
                .find(|user| user.id == selected.owner)
                .map(|user| user.username.as_str())
                .unwrap_or("Unassigned");
            ui.label(
                RichText::new(format!("Owner: {owner}"))
                    .size(10.5)
                    .color(theme::muted()),
            );
        });
        ui.add_space(4.0);

        let server_shares: Vec<&ServerShare> = shares
            .iter()
            .filter(|share| share.server_id == selected.id)
            .filter(|share| {
                users.iter().any(|user| {
                    user.id == share.user_id
                        && user.role != Role::Owner
                        && user.id != selected.owner
                })
            })
            .collect();
        if server_shares.is_empty() {
            ui.label(
                RichText::new("This server is not shared with anyone.")
                    .size(11.0)
                    .color(theme::muted()),
            );
        }
        for share in &server_shares {
            let Some(target) = users.iter().find(|user| user.id == share.user_id) else {
                continue;
            };
            ui.horizontal(|ui| {
                ui.allocate_ui_with_layout(
                    egui::vec2(190.0, 24.0),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.label(
                            RichText::new(&target.username)
                                .size(12.0)
                                .strong()
                                .color(theme::text_strong()),
                        );
                        theme::chip(ui, share.access.label(), theme::blue());
                    },
                );
                let next = match share.access {
                    ShareLevel::View => ShareLevel::Control,
                    ShareLevel::Control => ShareLevel::View,
                };
                let change_label = match next {
                    ShareLevel::View => "Change to View",
                    ShareLevel::Control => "Change to Control",
                };
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if theme::danger_button(ui, &format!("Remove {}", target.username)).clicked() {
                        *action = Some(UserAction::RemoveShare {
                            server_id: selected.id.clone(),
                            user_id: target.id.clone(),
                        });
                    }
                    if theme::ghost_button(ui, change_label).clicked() {
                        *action = Some(UserAction::Share {
                            server_id: selected.id.clone(),
                            user_id: target.id.clone(),
                            access: next,
                        });
                    }
                });
            });
            ui.separator();
        }

        let eligible: Vec<&UserAccount> = users
            .iter()
            .filter(|user| {
                user.id != actor.id
                    && user.id != selected.owner
                    && user.role != Role::Owner
                    && !server_shares.iter().any(|share| share.user_id == user.id)
            })
            .collect();
        if eligible.is_empty() {
            ui.label(
                RichText::new("Every other account already has access to this server.")
                    .size(11.0)
                    .color(theme::muted()),
            );
        } else {
            if state
                .share_user
                .as_ref()
                .is_none_or(|id| !eligible.iter().any(|user| &user.id == id))
            {
                state.share_user = eligible.first().map(|user| user.id.clone());
            }
            let picked_user = state
                .share_user
                .clone()
                .unwrap_or_else(|| eligible[0].id.clone());
            let picked_name = users
                .iter()
                .find(|user| user.id == picked_user)
                .map(|user| user.username.clone())
                .unwrap_or_default();
            ui.horizontal_wrapped(|ui| {
                let mut chosen_user = picked_user.clone();
                let label = ui.label(RichText::new("Share with").size(10.5).color(theme::muted()));
                theme::combo_box(
                    ui,
                    egui::ComboBox::from_id_salt("share-user")
                        .selected_text(picked_name)
                        .width(150.0),
                    |ui| {
                        for user in &eligible {
                            ui.selectable_value(&mut chosen_user, user.id.clone(), &user.username);
                        }
                    },
                )
                .response
                .labelled_by(label.id);
                if chosen_user != picked_user {
                    state.share_user = Some(chosen_user);
                }
                ui.label(
                    RichText::new("Share access")
                        .size(10.5)
                        .color(theme::muted()),
                );
                theme::combo_box(
                    ui,
                    egui::ComboBox::from_id_salt("share-access")
                        .selected_text(state.share_level.label())
                        .width(96.0),
                    |ui| {
                        for level in [ShareLevel::View, ShareLevel::Control] {
                            ui.selectable_value(&mut state.share_level, level, level.label())
                                .on_hover_text(level.description());
                        }
                    },
                );
                if theme::primary_button(ui, "Share server").clicked() {
                    *action = Some(UserAction::Share {
                        server_id: selected.id.clone(),
                        user_id: picked_user,
                        access: state.share_level,
                    });
                }
            });
        }
        if actor.role == Role::Owner {
            ui.add_space(6.0);
            ui.separator();
            ui.add_space(4.0);
            ui.label(
                RichText::new("Transfer ownership")
                    .size(12.0)
                    .strong()
                    .color(theme::text_strong()),
            );
            ui.label(
                RichText::new(
                    "Owner-role only. The new owner gets full control of this server. The current owner loses access unless the new owner shares it again.",
                )
                .size(10.0)
                .color(theme::muted()),
            );
            let candidates: Vec<&UserAccount> = users
                .iter()
                .filter(|user| user.id != selected.owner)
                .collect();
            if candidates.is_empty() {
                ui.label(
                    RichText::new("Add another local account before transferring this server.")
                        .size(10.5)
                        .color(theme::muted()),
                );
            } else {
                if state
                    .transfer_user
                    .as_ref()
                    .is_none_or(|id| !candidates.iter().any(|user| &user.id == id))
                {
                    state.transfer_user = candidates.first().map(|user| user.id.clone());
                    state.confirm_transfer = None;
                }
                let picked = state
                    .transfer_user
                    .clone()
                    .unwrap_or_else(|| candidates[0].id.clone());
                let picked_name = users
                    .iter()
                    .find(|user| user.id == picked)
                    .map(|user| user.username.clone())
                    .unwrap_or_default();
                ui.horizontal_wrapped(|ui| {
                    let label = ui.label(
                        RichText::new("New owner")
                            .size(10.5)
                            .color(theme::muted()),
                    );
                    let mut chosen = picked.clone();
                    theme::combo_box(
                        ui,
                        egui::ComboBox::from_id_salt("transfer-owner")
                            .selected_text(picked_name.clone())
                            .width(180.0),
                        |ui| {
                            for user in &candidates {
                                ui.selectable_value(&mut chosen, user.id.clone(), &user.username);
                            }
                        },
                    )
                    .response
                    .labelled_by(label.id);
                    if chosen != picked {
                        state.transfer_user = Some(chosen);
                        state.confirm_transfer = None;
                    }
                    let confirming = state.confirm_transfer.as_deref() == Some(&selected.id);
                    if confirming {
                        if theme::danger_button(ui, "Confirm transfer").clicked() {
                            *action = Some(UserAction::TransferOwnership {
                                server_id: selected.id.clone(),
                                user_id: picked.clone(),
                            });
                        }
                        if theme::ghost_button(ui, "Cancel").clicked() {
                            state.confirm_transfer = None;
                        }
                    } else if theme::ghost_button(ui, "Transfer ownership...").clicked() {
                        state.confirm_transfer = Some(selected.id.clone());
                    }
                });
                if state.confirm_transfer.as_deref() == Some(&selected.id) {
                    ui.label(
                        RichText::new(format!(
                            "Transfer {} to {picked_name}? This cannot be undone without another owner-role transfer.",
                            selected.name
                        ))
                        .size(10.5)
                        .color(theme::accent()),
                    );
                }
            }
        }
        ui.label(
            RichText::new(
                "View can see status, console and files but cannot change anything. Control can start and stop the server, send commands, and edit files, settings and backups. Only the server owner or an owner-role account can share or delete a server.",
            )
            .size(10.0)
            .color(theme::muted()),
        );
    });
}

fn audit_cell(
    ui: &mut egui::Ui,
    width: f32,
    text: &str,
    strong: bool,
    color: egui::Color32,
    hover: &str,
) {
    ui.allocate_ui_with_layout(
        egui::vec2(width, 18.0),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.set_width(width);
            let mut rich = RichText::new(text).size(10.5).color(color);
            if strong {
                rich = rich.strong();
            }
            ui.add(egui::Label::new(rich).truncate())
                .on_hover_text(hover);
        },
    );
}
