//! "Connect as node" on Android and desktop: enter the short code from the
//! main computer, pair over pinned TLS and run the outbound node agent.

use std::time::Duration;

use egui::{Align2, RichText};

use crate::app::App;
use crate::app::Async;
use crate::node;
use crate::theme;

#[derive(Default)]
pub struct NodeConnectUi {
    pub open: bool,
    pub code: String,
    pub name: String,
    /// Manual setup: panel address and node token typed from the main computer.
    pub manual_panel_url: String,
    pub manual_token: String,
    pub error: Option<String>,
    pub notice: Option<String>,
    pub pair_task: Async<node::NodePairingResult>,
    /// Saved connection read at startup or set after a successful pairing.
    pub paired: Option<node::NodeAgentSettings>,
}

fn labelled_field(
    ui: &mut egui::Ui,
    label: &str,
    value: &mut String,
    width: f32,
) -> egui::Response {
    let label = ui.label(RichText::new(label).size(10.5).color(theme::muted()));
    let edit = egui::TextEdit::singleline(value)
        .desired_width(width)
        .margin(egui::Margin::symmetric(7, 5));
    ui.add(edit).labelled_by(label.id)
}

impl App {
    /// Opens the "Connect as node" dialog with a friendly default device name.
    pub fn open_node_connect(&mut self) {
        self.node_connect.open = true;
        self.node_connect.error = None;
        self.node_connect.notice = None;
        if self.node_connect.name.trim().is_empty() {
            self.node_connect.name = node::default_device_name();
        }
        if self.node_connect.paired.is_none() && self.identity_persisted {
            if let Ok(Some(settings)) = node::NodeAgentSettings::load(&crate::model::data_dir()) {
                self.node_connect.paired = Some(settings);
            }
        }
    }

    /// Starts the saved outbound node agent at app start when this device was
    /// paired earlier and identity storage is available.
    pub fn resume_node_agent(&mut self) {
        if !self.identity_persisted || self.node_agent.is_some() {
            return;
        }
        let dir = crate::model::data_dir();
        let Ok(Some(settings)) = node::NodeAgentSettings::load(&dir) else {
            return;
        };
        self.node_connect.paired = Some(settings.clone());
        match node::start_pairing_agent(&settings, &dir) {
            Ok(agent) => self.node_agent = Some(agent),
            Err(error) => {
                self.node_connect.error = Some(format!(
                    "The saved node connection could not start: {error}"
                ));
            }
        }
    }

    /// Polls the background pairing task. Called once per frame outside the
    /// dialog draw path.
    pub fn poll_node_connect(&mut self) {
        let Some(result) = self.node_connect.pair_task.take() else {
            return;
        };
        match result {
            Ok(paired) => {
                let dir = crate::model::data_dir();
                // Dropping the old handle stops a previous agent before the
                // new connection replaces it.
                self.node_agent = None;
                match node::start_pairing_agent(&paired.settings, &dir) {
                    Ok(agent) => {
                        self.node_agent = Some(agent);
                        self.node_connect.paired = Some(paired.settings.clone());
                        self.node_connect.code.clear();
                        self.node_connect.error = None;
                        self.node_connect.notice = Some(format!(
                            "Connected as {} to {}. This device now reports its load to the main computer.",
                            paired.name, paired.panel_url
                        ));
                    }
                    Err(error) => {
                        self.node_connect.paired = Some(paired.settings.clone());
                        self.node_connect.error = Some(format!(
                            "Paired, but the node agent could not start: {error}"
                        ));
                    }
                }
            }
            Err(error) => {
                self.node_connect.error = Some(error);
                self.node_connect.notice = None;
            }
        }
    }

    /// Settings card: shows the node connection state and opens the dialog.
    pub(crate) fn node_connect_card(&mut self, ui: &mut egui::Ui) {
        let connected = self.node_connect.paired.is_some();
        crate::ui::common::card_header(
            ui,
            "Connect as node",
            "Use this Android phone or computer as a node for your main Crafthost computer.",
            |ui| {
                if connected {
                    theme::chip(ui, "Connected", theme::accent());
                }
            },
        );
        if let Some(paired) = &self.node_connect.paired {
            ui.horizontal_wrapped(|ui| {
                theme::chip(ui, "Node", theme::accent());
                ui.label(
                    RichText::new(format!("Connected as {}", paired.name))
                        .size(11.5)
                        .color(theme::text_strong()),
                );
            });
            ui.label(
                RichText::new(format!("Main computer: {}", paired.panel_url))
                    .size(10.5)
                    .color(theme::muted()),
            );
            ui.label(
                RichText::new(
                    "This device sends its load outbound to the main computer. It opens no port.",
                )
                .size(10.5)
                .color(theme::muted()),
            );
        } else {
            ui.label(
                RichText::new("This device is not connected as a node yet.")
                    .size(11.0)
                    .color(theme::muted()),
            );
            ui.label(
                RichText::new(
                    "On the main computer open Settings > Nodes and create a pairing code. Enter that code here.",
                )
                .size(10.5)
                .color(theme::muted()),
            );
        }
        if let Some(error) = &self.node_connect.error {
            ui.label(RichText::new(error).size(10.5).color(theme::red()));
        }
        ui.add_space(4.0);
        let label = if self.node_connect.paired.is_some() {
            "Change node connection"
        } else {
            "Connect as node"
        };
        if theme::primary_button(ui, label).clicked() {
            self.open_node_connect();
        }
    }

    /// Connects with the typed panel address and node token, starts the
    /// outbound agent and keeps the connection for later starts.
    pub fn connect_node_with_token(&mut self) {
        self.node_connect.error = None;
        self.node_connect.notice = None;
        let dir = crate::model::data_dir();
        match node::connect_manual(
            &self.node_connect.manual_panel_url,
            &self.node_connect.manual_token,
            &self.node_connect.name,
            &dir,
        ) {
            Ok(connected) => {
                self.node_agent = None;
                match node::start_pairing_agent(&connected.settings, &dir) {
                    Ok(agent) => {
                        self.node_agent = Some(agent);
                        self.node_connect.paired = Some(connected.settings.clone());
                        self.node_connect.manual_token.clear();
                        self.node_connect.notice = Some(format!(
                            "Connected as {} to {}. This device now reports its load to the main computer.",
                            connected.name, connected.panel_url
                        ));
                    }
                    Err(error) => {
                        self.node_connect.paired = Some(connected.settings.clone());
                        self.node_connect.error = Some(format!(
                            "Connected, but the node agent could not start: {error}"
                        ));
                    }
                }
            }
            Err(error) => self.node_connect.error = Some(error),
        }
    }

    /// The "Connect as node" dialog with code field, device name and clear
    /// wrong/expired/used messages.
    pub fn node_connect_dialog(&mut self, ctx: &egui::Context) {
        if !self.node_connect.open {
            return;
        }
        let running = self.node_connect.pair_task.running();
        if running {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        let mut open = self.node_connect.open;
        let mut code = self.node_connect.code.clone();
        let mut name = self.node_connect.name.clone();
        let mut manual_panel_url = self.node_connect.manual_panel_url.clone();
        let mut manual_token = self.node_connect.manual_token.clone();
        let mut connect_clicked = false;
        let mut manual_connect_clicked = false;
        let mut close_clicked = false;
        let error = self.node_connect.error.clone();
        let notice = self.node_connect.notice.clone();
        let paired = self.node_connect.paired.clone();

        egui::Window::new("Connect as node")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .default_width(theme::dialog_width(ctx, 480.0))
            .show(ctx, |ui| {
                ui.set_width(theme::dialog_content_width(ui, 460.0));
                ui.label(
                    RichText::new("Pair this device with your main Crafthost computer.")
                        .size(12.0)
                        .color(theme::text_strong()),
                );
                ui.label(
                    RichText::new(
                        "On the main computer open Settings > Nodes > Pair a node and create a code. The code works once for 10 minutes. This device connects out to the main computer and opens no port.",
                    )
                    .size(10.5)
                    .color(theme::muted()),
                );
                ui.add_space(8.0);
                if let Some(paired) = &paired {
                    ui.label(
                        RichText::new(format!(
                            "Currently connected as {} to {}",
                            paired.name, paired.panel_url
                        ))
                        .size(10.5)
                        .color(theme::accent()),
                    );
                    ui.add_space(4.0);
                }
                ui.label(RichText::new("Pairing code").size(10.5).color(theme::muted()));
                let code_response = ui.add(
                    egui::TextEdit::singleline(&mut code)
                        .hint_text("ABCD-EFGH")
                        .font(egui::TextStyle::Monospace)
                        .desired_width(220.0)
                        .margin(egui::Margin::symmetric(7, 5)),
                );
                code_response.labelled_by(
                    ui.label(RichText::new("Pairing code input").size(0.1).color(theme::muted()))
                        .id,
                );
                ui.add_space(4.0);
                labelled_field(ui, "Device name", &mut name, 260.0);
                ui.label(
                    RichText::new(
                        "The name shown in the node list of the main computer. Leave it as is to use this device's name.",
                    )
                    .size(10.0)
                    .color(theme::muted()),
                );
                ui.add_space(8.0);
                if running {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(
                            RichText::new(
                                "Looking for the main computer and pairing over the local network...",
                            )
                            .size(11.0)
                            .color(theme::accent()),
                        );
                    });
                }
                if let Some(error) = &error {
                    ui.label(RichText::new(error).size(11.0).color(theme::red()));
                }
                if let Some(notice) = &notice {
                    ui.label(RichText::new(notice).size(11.0).color(theme::accent()));
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let can_connect = !running && !code.trim().is_empty();
                    ui.add_enabled_ui(can_connect, |ui| {
                        if theme::primary_button(ui, "Connect").clicked() {
                            connect_clicked = true;
                        }
                    });
                    if theme::ghost_button(ui, "Close").clicked() {
                        close_clicked = true;
                    }
                    if running {
                        ui.label(
                            RichText::new("This can take a few seconds.").size(10.5).color(theme::muted()),
                        );
                    }
                });
                ui.add_space(8.0);
                ui.separator();
                egui::CollapsingHeader::new("Set up by hand")
                    .default_open(false)
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(
                                "Use this when the main computer is not found by code. On the main computer open Settings > Nodes > Add node by token, copy the token and copy the panel address. No port or firewall rule is needed: this device connects out to the main computer.",
                            )
                            .size(10.5)
                            .color(theme::muted()),
                        );
                        ui.add_space(4.0);
                        labelled_field(
                            ui,
                            "Main computer address",
                            &mut manual_panel_url,
                            280.0,
                        );
                        ui.label(
                            RichText::new(
                                "For example https://127.0.0.1:8443 on this same computer, or the https:// address of the main computer.",
                            )
                            .size(10.0)
                            .color(theme::muted()),
                        );
                        ui.add_space(4.0);
                        labelled_field(ui, "Node token", &mut manual_token, 280.0);
                        ui.add_space(6.0);
                        let can_manual = !running
                            && !manual_panel_url.trim().is_empty()
                            && !manual_token.trim().is_empty();
                        ui.add_enabled_ui(can_manual, |ui| {
                            if theme::primary_button(ui, "Connect with token").clicked() {
                                manual_connect_clicked = true;
                            }
                        });
                    });
            });

        if close_clicked {
            open = false;
        }
        self.node_connect.open = open;
        self.node_connect.code = code;
        self.node_connect.name = name;
        self.node_connect.manual_panel_url = manual_panel_url;
        self.node_connect.manual_token = manual_token;
        if manual_connect_clicked {
            self.connect_node_with_token();
        }
        if connect_clicked && !self.node_connect.pair_task.running() {
            self.node_connect.error = None;
            self.node_connect.notice = None;
            let submit_code = self.node_connect.code.clone();
            let submit_name = self.node_connect.name.clone();
            let dir = crate::model::data_dir();
            self.node_connect
                .pair_task
                .spawn(move || node::pair_with_code(&submit_code, &submit_name, &dir));
        }
    }
}
