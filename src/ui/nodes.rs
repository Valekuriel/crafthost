//! The Nodes screen: the local node, enrolled remote records, join tokens and
//! role-gated add, test, disable and remove actions.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use egui::{Align2, RichText, Sense};

use super::common::{card_header, dialog_auto_focus, help_text};
use crate::app::App;
use crate::audit;
use crate::node::{
    self, IssuedJoinToken, JoinTokens, NodeRecord, NodeRegistry, NodeStats, NodeStatus, NodeToken,
    PairingLimiter,
};
use crate::node_overview::{self, NodeOverviewRow, NodeServerRow};
use crate::schedule;
use crate::theme;
use crate::users;

#[derive(Default)]
pub struct NodesUi {
    pub open: bool,
    pub error: Option<String>,
    pub notice: Option<String>,
    pub pairing_code: String,
    pub pairing_limiter: PairingLimiter,
    pub new_name: String,
    pub new_address: String,
    pub new_fingerprint: String,
    pub join_token: String,
    pub issued_join_token: Option<IssuedJoinToken>,
    /// Simple token-node form: address and optional name. The panel creates
    /// the node record and shows the raw token once.
    pub token_name: String,
    pub token_address: String,
    pub token_port: String,
    pub token_secret: String,
    pub token_total_ram: String,
    pub token_total_disk: String,
    pub token_max_servers: String,
    pub editing_id: Option<String>,
    pub issued_node_token: Option<IssuedNodeToken>,
    pub test_result: Option<String>,
    pub pending_remove: Option<String>,
    /// Last capacity sample per node id. The local node uses `LOCAL_NODE_ID`.
    pub stats: HashMap<String, NodeStats>,
    pub stats_at: Option<Instant>,
    /// Node rows whose server list is open. The local row uses `local`.
    pub expanded_nodes: HashSet<String>,
    /// Pairing code shown to the owner on this main computer. The raw code
    /// lives only in memory and in the storage file as a hash.
    pub pairing_offer: Option<node::IssuedPanelPairing>,
    pub pairing_status: Option<node::PanelPairingStatus>,
    pub pairing_poll_at: Option<Instant>,
}

/// Modal state for moving one server to another node from Settings.
#[derive(Default)]
pub struct MoveServerUi {
    pub server_id: Option<String>,
    pub target_node_id: String,
    pub folder: String,
    pub error: Option<String>,
}

impl MoveServerUi {
    pub fn open(&mut self, server_id: &str) {
        self.server_id = Some(server_id.to_string());
        self.target_node_id.clear();
        self.folder.clear();
        self.error = None;
    }
}

/// Raw token shown once after adding a simple token node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssuedNodeToken {
    pub node_id: String,
    pub name: String,
    pub token: String,
}

enum NodesAction {
    CreatePairingCode,
    CreateToken,
    SaveNode,
    RotateToken(String),
    RefreshStats,
    AddPairing,
    Add,
    Test(String),
    Reconnect(String),
    Disable(String),
    Remove(String),
}

fn last_seen_label(unix: i64) -> String {
    if unix <= 0 {
        return "Never tested".to_string();
    }
    chrono::DateTime::from_timestamp(unix, 0)
        .map(|utc| {
            utc.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_else(|| format!("Seen at {unix}"))
}

/// One compact capacity line for a node card or the wizard node picker.
pub(crate) fn stats_line(stats: Option<&NodeStats>) -> String {
    let Some(stats) = stats else {
        return "Capacity not sampled yet".to_string();
    };
    let cpu = stats
        .cpu_percent
        .map(|value| format!("{value:.0}%"))
        .unwrap_or_else(|| "n/a".to_string());
    let memory = match (stats.memory_used_bytes, stats.memory_total_bytes) {
        (Some(used), Some(total)) => format!(
            "{} / {}",
            node_overview::format_bytes(used),
            node_overview::format_bytes(total)
        ),
        (None, Some(total)) => format!("? / {}", node_overview::format_bytes(total)),
        _ => "n/a".to_string(),
    };
    let disk = stats
        .disk_free_bytes
        .map(node_overview::format_bytes)
        .unwrap_or_else(|| "n/a".to_string());
    format!("CPU {cpu} | Memory {memory} | Disk free {disk}")
}

fn short_hash(hash: &str) -> String {
    let trimmed = hash.trim();
    if trimmed.len() <= 12 {
        return trimmed.to_string();
    }
    format!("{}...", &trimmed[..12])
}

fn valid_node_address(address: &str) -> bool {
    if address.is_empty()
        || address.len() > 255
        || address
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
    {
        return false;
    }
    let rest = address
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(address);
    let host_port = rest.split('/').next().unwrap_or_default();
    let Some((host, port)) = host_port.rsplit_once(':') else {
        return false;
    };
    !host.trim().is_empty() && port.parse::<u16>().is_ok_and(|port| port != 0)
}

fn node_name_from_address(address: &str) -> String {
    let rest = address
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(address);
    let host_port = rest.split('/').next().unwrap_or(rest);
    let host = host_port
        .rsplit_once(':')
        .map(|(host, _)| host)
        .unwrap_or(host_port);
    if host.trim().is_empty() {
        "Node".to_string()
    } else {
        format!("Node {host}")
    }
}

fn record_stats(record: &NodeRecord) -> NodeStats {
    NodeStats {
        cpu_percent: record.cpu_percent,
        memory_used_bytes: record.memory_used_bytes,
        memory_total_bytes: record.memory_total_bytes,
        disk_free_bytes: record.disk_free_bytes,
        disk_total_bytes: record.disk_total_bytes,
        cpu_cores: Some(
            std::thread::available_parallelism()
                .map(|c| c.get() as u32)
                .unwrap_or(1),
        ),
    }
}

/// Values shown by the Nodes dialog, collected before the window is drawn so
/// the draw closure never queries the node registry or samples capacity.
pub struct NodesDialogData {
    pub can_manage: bool,
    pub local_name: String,
    pub local_id: String,
    pub records: Vec<NodeRecord>,
    pub issued: Option<IssuedJoinToken>,
    pub stats: HashMap<String, NodeStats>,
    /// Configured servers assigned to each remote node id.
    pub assigned: HashMap<String, u32>,
}

enum OverviewAction {
    Test(String),
    Reconnect(String),
    Disable(String),
    RotateToken(String),
    Remove(String),
    Edit(String),
}

fn overview_status_color(row: &NodeOverviewRow) -> egui::Color32 {
    if row.online {
        theme::accent()
    } else if row.status == "Disabled" || row.status == "Not tested" {
        theme::muted()
    } else {
        theme::red()
    }
}

fn server_status_color(status: &str, running: bool) -> egui::Color32 {
    if running {
        theme::accent()
    } else if status == "Offline" || status == "Crashed" {
        theme::red()
    } else {
        theme::muted()
    }
}

/// The Node overview: a table on Windows and Linux, cards on phones and
/// Android. Clicking a node name opens its server list with status.
fn node_overview_section(
    ui: &mut egui::Ui,
    rows: &[NodeOverviewRow],
    expanded: &mut HashSet<String>,
    can_manage: bool,
    pending_remove: Option<&str>,
    assigned: &HashMap<String, u32>,
) -> Option<OverviewAction> {
    let mut result = None;
    let is_phone = cfg!(target_os = "android") || theme::is_mobile(ui.ctx());
    ui.label(
        RichText::new("Node overview")
            .size(13.0)
            .strong()
            .color(theme::text_strong()),
    );
    ui.add(
        egui::Label::new(
            RichText::new("Click a node name to show its servers. This computer is local; all other nodes are remote.")
                .size(10.5)
                .color(theme::muted()),
        )
        .wrap(),
    );
    ui.add_space(4.0);
    if is_phone {
        for row in rows {
            let open = expanded.contains(&row.id);
            egui::Frame::new()
                .fill(theme::card_color())
                .stroke(egui::Stroke::new(1.0_f32, theme::line()))
                .corner_radius(egui::CornerRadius::ZERO)
                .inner_margin(10)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let clicked = node_name_button(ui, row, open);
                    if clicked {
                        toggle_expanded(expanded, &row.id);
                    }
                    if row.local {
                        ui.label(
                            RichText::new("Cannot be removed")
                                .size(9.5)
                                .color(theme::muted()),
                        );
                    }
                    ui.add_space(4.0);
                    let metrics = [
                        ("SERVERS", server_count_text(row.server_count)),
                        ("CPU", row.cpu.clone()),
                        ("RAM", row.ram.clone()),
                        ("DISK", row.disk.clone()),
                        ("LAST ANSWER", row.last_answer.clone()),
                    ];
                    for chunk in metrics.chunks(2) {
                        ui.columns(2, |cols| {
                            for (column, (label, value)) in cols.iter_mut().zip(chunk) {
                                column.label(
                                    RichText::new(*label)
                                        .size(8.5)
                                        .strong()
                                        .color(theme::muted()),
                                );
                                column.add(
                                    egui::Label::new(
                                        RichText::new(value)
                                            .monospace()
                                            .size(10.5)
                                            .color(theme::text()),
                                    )
                                    .wrap(),
                                );
                            }
                        });
                        ui.add_space(3.0);
                    }
                    if open {
                        if let Some(next) =
                            expanded_node_panel(ui, row, can_manage, pending_remove, assigned)
                        {
                            result = Some(next);
                        }
                    }
                });
            ui.add_space(6.0);
        }
        return result;
    }

    let widths = [190.0_f32, 78.0, 86.0, 66.0, 155.0, 150.0, 150.0];
    let headers = [
        "NODE",
        "STATUS",
        "SERVERS",
        "CPU",
        "RAM",
        "DISK",
        "LAST ANSWER",
    ];
    ui.horizontal_top(|ui| {
        for (width, header) in widths.iter().zip(headers) {
            table_cell(ui, *width, |ui| {
                ui.label(
                    RichText::new(header)
                        .size(9.0)
                        .strong()
                        .color(theme::muted()),
                );
            });
        }
    });
    ui.separator();
    for row in rows {
        let open = expanded.contains(&row.id);
        ui.horizontal_top(|ui| {
            table_cell(ui, widths[0], |ui| {
                let clicked = node_name_button(ui, row, open);
                if clicked {
                    toggle_expanded(expanded, &row.id);
                }
                if row.local {
                    ui.label(
                        RichText::new("Cannot be removed")
                            .size(9.5)
                            .color(theme::muted()),
                    );
                }
            });
            table_cell(ui, widths[1], |ui| {
                theme::chip(ui, &row.status, overview_status_color(row));
            });
            table_cell(ui, widths[2], |ui| {
                ui.label(
                    RichText::new(server_count_text(row.server_count))
                        .monospace()
                        .size(11.0)
                        .color(theme::text()),
                );
            });
            table_cell(ui, widths[3], |ui| {
                table_value(ui, &row.cpu);
            });
            table_cell(ui, widths[4], |ui| {
                table_value(ui, &row.ram);
            });
            table_cell(ui, widths[5], |ui| {
                table_value(ui, &row.disk);
            });
            table_cell(ui, widths[6], |ui| {
                ui.add(
                    egui::Label::new(
                        RichText::new(&row.last_answer)
                            .size(10.0)
                            .color(theme::muted()),
                    )
                    .wrap(),
                );
            });
        });
        if open {
            if let Some(next) = expanded_node_panel(ui, row, can_manage, pending_remove, assigned) {
                result = Some(next);
            }
        }
        ui.separator();
    }
    result
}

fn server_count_text(count: u32) -> String {
    if count == 1 {
        "1 server".to_string()
    } else {
        format!("{count} servers")
    }
}

fn toggle_expanded(expanded: &mut HashSet<String>, id: &str) {
    if !expanded.remove(id) {
        expanded.insert(id.to_string());
    }
}

fn table_cell(ui: &mut egui::Ui, width: f32, add: impl FnOnce(&mut egui::Ui)) {
    ui.allocate_ui_with_layout(
        egui::vec2(width, 0.0),
        egui::Layout::top_down(egui::Align::LEFT),
        |ui| {
            ui.set_width(width);
            add(ui);
        },
    );
}

fn table_value(ui: &mut egui::Ui, value: &str) {
    ui.add(
        egui::Label::new(
            RichText::new(value)
                .monospace()
                .size(10.5)
                .color(theme::text()),
        )
        .wrap(),
    );
}

fn node_name_button(ui: &mut egui::Ui, row: &NodeOverviewRow, open: bool) -> bool {
    let mut clicked = false;
    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new(if open { "▾" } else { "▸" })
                .size(11.0)
                .color(theme::accent()),
        );
        let label = egui::Label::new(
            RichText::new(&row.name)
                .size(12.5)
                .strong()
                .color(theme::text_strong()),
        )
        .sense(Sense::click())
        .wrap();
        if ui.add(label).clicked() {
            clicked = true;
        }
    });
    ui.horizontal_wrapped(|ui| {
        if row.local {
            theme::chip(ui, "This computer", theme::accent());
        } else {
            theme::chip(ui, "Remote", theme::muted());
        }
    });
    clicked
}

fn expanded_node_panel(
    ui: &mut egui::Ui,
    row: &NodeOverviewRow,
    can_manage: bool,
    pending_remove: Option<&str>,
    assigned: &HashMap<String, u32>,
) -> Option<OverviewAction> {
    let mut result = None;
    ui.add_space(4.0);
    egui::Frame::new()
        .fill(theme::panel())
        .stroke(egui::Stroke::new(1.0_f32, theme::line()))
        .inner_margin(10)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(
                egui::Label::new(
                    RichText::new(format!("Servers on {}", row.name))
                        .size(11.0)
                        .strong()
                        .color(theme::text_strong()),
                )
                .wrap(),
            );
            if row.servers.is_empty() {
                ui.label(
                    RichText::new(if row.local {
                        "No servers on this computer."
                    } else {
                        "No servers on this node."
                    })
                    .size(10.5)
                    .color(theme::muted()),
                );
            }
            for server in &row.servers {
                ui.horizontal_wrapped(|ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new(&server.name).size(11.5).color(theme::text()),
                        )
                        .wrap(),
                    );
                    theme::chip(
                        ui,
                        &server.status,
                        server_status_color(&server.status, server.running),
                    );
                });
            }
            if !row.detail.is_empty() {
                ui.add_space(3.0);
                ui.add(
                    egui::Label::new(RichText::new(&row.detail).size(10.0).color(theme::muted()))
                        .wrap(),
                );
            }
            if !row.local {
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.add_enabled_ui(can_manage, |ui| {
                        let servers_here = assigned.get(&row.id).copied().unwrap_or(0);
                        if theme::ghost_button(ui, "Test").clicked() {
                            result = Some(OverviewAction::Test(row.id.clone()));
                        }
                        if matches!(row.status.as_str(), "Offline" | "Not tested")
                            && theme::ghost_button(ui, "Reconnect").clicked()
                        {
                            result = Some(OverviewAction::Reconnect(row.id.clone()));
                        }
                        if theme::ghost_button(ui, "Edit").clicked() {
                            result = Some(OverviewAction::Edit(row.id.clone()));
                        }
                        if theme::ghost_button(ui, "Rotate token").clicked() {
                            result = Some(OverviewAction::RotateToken(row.id.clone()));
                        }
                        if theme::ghost_button(ui, "Disable").clicked() {
                            result = Some(OverviewAction::Disable(row.id.clone()));
                        }
                        ui.add_enabled_ui(servers_here == 0, |ui| {
                            if theme::ghost_button(ui, "Remove").clicked()
                                && pending_remove != Some(row.id.as_str())
                            {
                                result = Some(OverviewAction::Remove(row.id.clone()));
                            }
                        });
                    });
                });
            }
        });
    result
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
    pub fn can_manage_nodes(&self) -> bool {
        self.current_user().is_some_and(users::can_manage_nodes)
    }

    pub(crate) fn require_node_manager(&self) -> Result<(), String> {
        let actor = self
            .current_user()
            .ok_or_else(|| "Sign in first.".to_string())?;
        if users::can_manage_nodes(actor) {
            Ok(())
        } else {
            Err("Only an owner or admin can manage nodes.".to_string())
        }
    }

    pub fn open_nodes(&mut self) {
        if self.current_user().is_none() {
            return;
        }
        self.nodes_ui.open = true;
        self.nodes_ui.error = None;
        self.nodes_ui.notice = None;
        self.nodes_ui.test_result = None;
        self.nodes_ui.pending_remove = None;
        if self.nodes_ui.token_port.trim().is_empty() {
            self.nodes_ui.token_port = "38412".to_string();
        }
        if self.nodes_ui.token_total_ram.trim().is_empty() {
            self.nodes_ui.token_total_ram = "8192".to_string();
        }
        if self.nodes_ui.token_total_disk.trim().is_empty() {
            self.nodes_ui.token_total_disk = "102400".to_string();
        }
        if self.nodes_ui.token_max_servers.trim().is_empty() {
            self.nodes_ui.token_max_servers = "4".to_string();
        }
        self.refresh_node_stats();
    }

    /// Builds the rows of the Node overview from the live server runtimes, the
    /// configured servers and the capacity samples. Local comes first, then
    /// every enrolled remote node, including offline and disabled ones.
    pub fn node_overview_rows(&self) -> Vec<NodeOverviewRow> {
        let now = if self.schedule_now > 0 {
            self.schedule_now
        } else {
            schedule::unix_now()
        };
        let local_id = self.node_identity.id.clone();
        let server_row = |server: &crate::model::ServerConfig| {
            let status = self.status_of(&server.id);
            NodeServerRow {
                name: server.name.clone(),
                status: status.label().to_string(),
                running: status.is_active(),
                reported_only: false,
            }
        };
        let mut rows = Vec::new();
        let local_servers: Vec<NodeServerRow> = self
            .cfg
            .servers
            .iter()
            .filter(|server| server.is_local_node(&local_id))
            .map(&server_row)
            .collect();
        rows.push(node_overview::build_row(node_overview::NodeOverviewInput {
            id: node::LOCAL_NODE_ID.to_string(),
            name: self.node_identity.name.clone(),
            local: true,
            status: NodeStatus::Online,
            disabled: false,
            servers: local_servers,
            reported_count: 0,
            stats: self.nodes_ui.stats.get(node::LOCAL_NODE_ID).cloned(),
            last_answer_unix: now,
            now,
            detail: String::new(),
        }));
        for record in &self.nodes.nodes {
            let status = record.effective_status(now);
            let disabled = record.is_disabled();
            let mut servers: Vec<NodeServerRow> = self
                .cfg
                .servers
                .iter()
                .filter(|server| {
                    !server.is_local_node(&local_id)
                        && server.routing_node_id(&local_id) == record.id.trim()
                })
                .map(&server_row)
                .collect();
            for reported in &record.servers {
                if !servers
                    .iter()
                    .any(|server| server.name.eq_ignore_ascii_case(reported.trim()))
                {
                    servers.push(NodeServerRow {
                        name: reported.clone(),
                        status: "Reported by node".to_string(),
                        running: false,
                        reported_only: true,
                    });
                }
            }
            let stats = if disabled || status != NodeStatus::Online {
                None
            } else {
                self.nodes_ui.stats.get(&record.id).cloned().or_else(|| {
                    (record.cpu_percent.is_some()
                        || record.memory_used_bytes.is_some()
                        || record.memory_total_bytes.is_some())
                    .then(|| record_stats(record))
                })
            };
            let health_last = self
                .node_health
                .contact(&record.id)
                .map(|contact| contact.last_contact)
                .unwrap_or(0);
            let detail = format!(
                "Agent {} | Platform {} | Node id {}",
                if record.agent_version.trim().is_empty() {
                    "unknown"
                } else {
                    record.agent_version.trim()
                },
                if record.platform.trim().is_empty() {
                    "Unknown"
                } else {
                    record.platform.trim()
                },
                short_hash(&record.id)
            );
            rows.push(node_overview::build_row(node_overview::NodeOverviewInput {
                id: record.id.clone(),
                name: record.name.clone(),
                local: false,
                status,
                disabled,
                servers,
                reported_count: record.server_count,
                stats,
                last_answer_unix: record.last_seen.max(health_last),
                now,
                detail,
            }));
        }
        rows
    }

    /// Samples disk, memory and CPU for the local node and every reachable
    /// remote node. Offline or disabled nodes are skipped; their cards show
    /// that capacity is unavailable.
    pub fn refresh_node_stats(&mut self) {
        if self.identity_persisted {
            if let Ok(registry) = crate::panel::load_nodes_from(&crate::model::data_dir()) {
                self.nodes = registry;
            }
        }
        let mut stats = HashMap::new();
        let local_id = node::LOCAL_NODE_ID.to_string();
        if let Ok(node) = self.node_client_for_id(&local_id) {
            stats.insert(local_id, node.node_stats());
        }
        for record in self.nodes.nodes.clone() {
            if record.is_disabled() || record.certificate_fingerprint.trim().is_empty() {
                // Token-only nodes report their load in the heartbeat.
                continue;
            }
            if let Ok(node) = self.node_client_for_id(&record.id) {
                stats.insert(record.id.clone(), node.node_stats());
            }
        }
        self.nodes_ui.stats = stats;
        self.nodes_ui.stats_at = Some(Instant::now());
    }

    pub(crate) fn panel_token(&self) -> Result<NodeToken, String> {
        if self.identity_persisted {
            NodeToken::load_or_create_named(
                &crate::model::data_dir(),
                node::token::PANEL_TOKEN_FILE,
            )
        } else {
            Ok(NodeToken::from_value(&node::token::generate()))
        }
    }

    fn panel_certificate_fingerprint(&self) -> Result<String, String> {
        let identity = if self.identity_persisted {
            node::TlsIdentity::load_or_create(
                &crate::model::data_dir(),
                "panel",
                "crafthost-panel",
            )?
        } else {
            node::TlsIdentity::generate("crafthost-panel")?
        };
        Ok(identity.fingerprint)
    }

    fn save_node_state(&self) -> Result<(), String> {
        if !self.identity_persisted {
            return Ok(());
        }
        let dir = crate::model::data_dir();
        self.nodes.save(&dir)?;
        self.join_tokens.save(&dir)
    }

    fn is_local_node(&self, id: &str) -> bool {
        id == node::LOCAL_NODE_ID || id == self.node_identity.id
    }

    /// Stops the pairing gateway and expires the unused code when the owner
    /// closes the Nodes dialog. No pairing listener stays open after close.
    pub fn stop_node_pairing(&mut self) {
        self.node_gateway = None;
        let Some(offer) = self.nodes_ui.pairing_offer.take() else {
            self.nodes_ui.pairing_status = None;
            return;
        };
        let dir = crate::model::data_dir();
        let now = schedule::unix_now();
        if let Ok(mut codes) = node::PanelPairingCodes::load(&dir) {
            codes.expire(&offer.code, now);
            let _ = codes.save(&dir);
        }
        self.nodes_ui.pairing_status = None;
        self.nodes_ui.pairing_poll_at = None;
    }

    /// Creates a short single-use pairing code on this main computer and,
    /// when identity is persisted, starts the pairing gateway (loopback plus
    /// LAN HTTPS on the fixed pairing port and the UDP discovery responder).
    /// Unused older codes stop working at once. Only hashes are stored.
    pub fn create_node_pairing_code(&mut self) -> Result<node::IssuedPanelPairing, String> {
        self.require_node_manager()?;
        let dir = crate::model::data_dir();
        if self.identity_persisted && self.node_gateway.is_none() {
            self.node_gateway = Some(node::PairingGateway::start(
                dir.clone(),
                node::PAIR_GATEWAY_PORT,
            )?);
        }
        let now = schedule::unix_now();
        let mut codes = node::PanelPairingCodes::load(&dir)?;
        let issued = codes.issue(now, node::PAIRING_TTL_SECS)?;
        codes.save(&dir)?;
        self.nodes_ui.pairing_offer = Some(issued.clone());
        self.nodes_ui.pairing_status = Some(node::PanelPairingStatus::Active {
            remaining_secs: issued.remaining_secs(now),
        });
        self.nodes_ui.pairing_poll_at = Some(Instant::now());
        self.nodes_ui.notice = Some(
            "Pairing code created. Enter it on the other device under Connect as node.".to_string(),
        );
        Ok(issued)
    }

    /// Creates a one-time join token. The raw value is returned once and kept
    /// only in the Nodes form; panel storage keeps each token hash.
    pub fn create_join_token(&mut self) -> Result<IssuedJoinToken, String> {
        self.require_node_manager()?;
        let previous = self.join_tokens.clone();
        let issued = self
            .join_tokens
            .issue(schedule::unix_now(), node::DEFAULT_JOIN_TTL_SECS)?;
        if let Err(error) = self.save_node_state() {
            self.join_tokens = previous;
            return Err(error);
        }
        self.nodes_ui.issued_join_token = Some(issued.clone());
        self.nodes_ui.join_token = issued.token.clone();
        self.nodes_ui.notice = Some(
            "Join token created. It works once, expires in 15 minutes, and is shown only here."
                .to_string(),
        );
        self.log_audit(
            audit::action::NODE_JOIN_TOKEN,
            "Join token",
            format!("Expires at {}", issued.expires_at),
        );
        Ok(issued)
    }

    /// Enrolls a remote node by connecting to the address the admin typed in.
    pub fn add_node(
        &mut self,
        name: &str,
        address: &str,
        fingerprint: &str,
        join_token: &str,
    ) -> Result<NodeRecord, String> {
        self.require_node_manager()?;
        let previous_nodes = self.nodes.clone();
        let previous_tokens = self.join_tokens.clone();
        let panel_token = self.panel_token()?;
        let panel_fingerprint = self.panel_certificate_fingerprint()?;
        let transport = std::sync::Arc::clone(&self.node_transport);
        let record = node::enroll_panel_to_node(
            transport.as_ref(),
            &mut self.nodes,
            &mut self.join_tokens,
            &panel_token,
            &panel_fingerprint,
            name,
            address,
            fingerprint,
            join_token,
            schedule::unix_now(),
        )?;
        if let Err(error) = self.save_node_state() {
            self.nodes = previous_nodes;
            self.join_tokens = previous_tokens;
            return Err(error);
        }
        self.nodes_ui.new_name.clear();
        self.nodes_ui.new_address.clear();
        self.nodes_ui.new_fingerprint.clear();
        self.nodes_ui.join_token.clear();
        self.nodes_ui.issued_join_token = None;
        self.nodes_ui.notice = Some(format!("Node {} added.", record.name));
        self.log_audit(
            audit::action::NODE_ADD,
            record.name.clone(),
            format!("{} at {}", record.id, record.address),
        );
        Ok(record)
    }

    /// Adds a simple token node. The panel generates the node record and a
    /// fresh 64-character token; the raw token is returned and kept in the
    /// dialog once, while storage keeps only its hash.
    pub fn add_token_node(
        &mut self,
        name: &str,
        address: &str,
    ) -> Result<(NodeRecord, String), String> {
        self.require_node_manager()?;
        let address = address.trim();
        if !valid_node_address(address) {
            return Err(
                "Enter the node address with its port, for example 192.168.1.20:38412 or https://node.example:38412."
                    .to_string(),
            );
        }
        let name = if name.trim().is_empty() {
            node_name_from_address(address)
        } else {
            name.trim().to_string()
        };
        let previous = self.nodes.clone();
        let id = loop {
            let candidate = format!("node-{}", &node::token::generate()[..12]);
            if self.nodes.find(&candidate).is_none() && !self.is_local_node(&candidate) {
                break candidate;
            }
        };
        let (record, token) = NodeRecord::new_token_node(&id, &name, address);
        self.nodes.add(record.clone())?;
        if let Err(error) = self.save_node_state() {
            self.nodes = previous;
            return Err(error);
        }
        self.nodes_ui.token_name.clear();
        self.nodes_ui.token_address.clear();
        self.nodes_ui.issued_node_token = Some(IssuedNodeToken {
            node_id: record.id.clone(),
            name: record.name.clone(),
            token: token.clone(),
        });
        self.nodes_ui.notice = Some(format!(
            "Node {} added. Copy its token to the node now; it is shown only here.",
            record.name
        ));
        self.log_audit(
            audit::action::NODE_ADD,
            record.name.clone(),
            format!("{} at {} (token)", record.id, record.address),
        );
        Ok((record, token))
    }

    /// Creates a remote node record with separate address, port, optional
    /// access token and capacity settings. A generated token is returned once.
    #[allow(clippy::too_many_arguments)]
    pub fn create_node(
        &mut self,
        name: &str,
        address: &str,
        port: u16,
        token: &str,
        total_ram_mb: u64,
        total_disk_mb: u64,
        max_servers: u32,
    ) -> Result<(NodeRecord, Option<String>), String> {
        self.require_node_manager()?;
        let name = name.trim();
        let address = address.trim();
        let endpoint = node::endpoint_for(address, port);
        if !valid_node_address(&endpoint) {
            return Err(
                "Enter the node address and a port between 1 and 65535, for example 192.168.1.20 with port 38412."
                    .to_string(),
            );
        }
        let name = if name.is_empty() {
            node_name_from_address(&endpoint)
        } else {
            name.to_string()
        };
        if name.chars().count() > 80 {
            return Err("The node name can have at most 80 characters.".to_string());
        }
        let token = token.trim();
        if token.len() > 256 || token.chars().any(char::is_control) {
            return Err("The access token is too long or contains invalid characters.".to_string());
        }
        let previous = self.nodes.clone();
        let id = loop {
            let candidate = format!("node-{}", &node::token::generate()[..12]);
            if self.nodes.find(&candidate).is_none() && !self.is_local_node(&candidate) {
                break candidate;
            }
        };
        let (mut record, generated) = NodeRecord::new_token_node(&id, &name, address);
        record.port = port;
        record.total_ram_mb = total_ram_mb;
        record.total_disk_mb = total_disk_mb;
        record.max_servers = max_servers;
        let returned_token = if token.is_empty() {
            Some(generated)
        } else {
            record.token_hash = node::token::hash_token(token);
            None
        };
        self.nodes.add(record.clone())?;
        if let Err(error) = self.save_node_state() {
            self.nodes = previous;
            return Err(error);
        }
        self.nodes_ui.issued_node_token = returned_token.as_ref().map(|raw| IssuedNodeToken {
            node_id: record.id.clone(),
            name: record.name.clone(),
            token: raw.clone(),
        });
        self.nodes_ui.notice = Some(format!(
            "Node {} saved at {}:{port}.",
            record.name, record.address
        ));
        self.log_audit(
            audit::action::NODE_ADD,
            record.name.clone(),
            format!("{} at {}:{port}", record.id, record.address),
        );
        Ok((record, returned_token))
    }

    /// Edits one remote node's endpoint, capacity and optional access token.
    #[allow(clippy::too_many_arguments)]
    pub fn update_node(
        &mut self,
        id: &str,
        name: &str,
        address: &str,
        port: u16,
        token: &str,
        total_ram_mb: u64,
        total_disk_mb: u64,
        max_servers: u32,
    ) -> Result<NodeRecord, String> {
        self.require_node_manager()?;
        if self.is_local_node(id) {
            return Err("The local node cannot be edited.".to_string());
        }
        let name = name.trim();
        let address = address.trim();
        if name.is_empty() || name.chars().count() > 80 {
            return Err("Enter a node name with at most 80 characters.".to_string());
        }
        let endpoint = node::endpoint_for(address, port);
        if !valid_node_address(&endpoint) {
            return Err("Enter the node address and a port between 1 and 65535.".to_string());
        }
        let token = token.trim();
        if token.len() > 256 || token.chars().any(char::is_control) {
            return Err("The access token is too long or contains invalid characters.".to_string());
        }
        let previous = self.nodes.clone();
        let record = {
            let record = self
                .nodes
                .find_mut(id)
                .ok_or_else(|| "That node is no longer in the list.".to_string())?;
            record.name = name.to_string();
            record.address = address.to_string();
            record.port = port;
            record.total_ram_mb = total_ram_mb;
            record.total_disk_mb = total_disk_mb;
            record.max_servers = max_servers;
            if !token.is_empty() {
                record.token_hash = node::token::hash_token(token);
                record.token_expires_at = 0;
                if !record.is_disabled() {
                    record.status = NodeStatus::Offline;
                }
            }
            record.clone()
        };
        if let Err(error) = self.save_node_state() {
            self.nodes = previous;
            return Err(error);
        }
        self.nodes_ui.notice = Some(format!("Node {} updated.", record.name));
        self.log_audit(
            audit::action::NODE_EDIT,
            record.name.clone(),
            format!("{} at {}:{port}", record.id, record.address),
        );
        Ok(record)
    }

    /// Replaces the token of one remote node. The old token stops working at
    /// once and the node must register again with the new one. The raw token
    /// is shown once in the dialog; storage keeps only the new hash.
    pub fn rotate_node_token(&mut self, id: &str) -> Result<(NodeRecord, String), String> {
        self.require_node_manager()?;
        if self.is_local_node(id) {
            return Err("The local node has no token to rotate.".to_string());
        }
        let previous = self.nodes.clone();
        let (record, token) = {
            let record = self
                .nodes
                .find_mut(id)
                .ok_or_else(|| "That node is no longer in the list.".to_string())?;
            let token = record.rotate_token();
            (record.clone(), token)
        };
        if let Err(error) = self.save_node_state() {
            self.nodes = previous;
            return Err(error);
        }
        self.nodes_ui.issued_node_token = Some(IssuedNodeToken {
            node_id: record.id.clone(),
            name: record.name.clone(),
            token: token.clone(),
        });
        self.nodes_ui.notice = Some(format!(
            "Token rotated for {}. Copy the new token now; the old token no longer works and the node must reconnect.",
            record.name
        ));
        self.log_audit(
            audit::action::NODE_ROTATE,
            record.name.clone(),
            format!("{} token rotated", record.id),
        );
        Ok((record, token))
    }

    /// Pairs a node with a short one-time code (or a pairing link). The code
    /// creates a token node record without contacting the node, so no port has
    /// to be open. The node agent later registers outbound with the derived
    /// token. Wrong codes are rate-limited and the code is consumed once.
    pub fn add_node_with_pairing_code(&mut self, input: &str) -> Result<NodeRecord, String> {
        self.require_node_manager()?;
        let now = schedule::unix_now();
        self.nodes_ui.pairing_limiter.ensure_allowed(now)?;
        let previous_nodes = self.nodes.clone();
        let previous_tokens = self.join_tokens.clone();
        let dir = crate::model::data_dir();
        let mut offers = node::PairingOffers::load(&dir)?;
        let record =
            match node::register_pairing_token_node(&mut self.nodes, &mut offers, input, now) {
                Ok(record) => record,
                Err(error) => {
                    self.nodes_ui.pairing_limiter.record_failure(now);
                    return Err(error);
                }
            };
        if self.identity_persisted || std::env::var_os("CRAFTHOST_DATA_DIR").is_some() {
            if let Err(error) = offers.save(&dir).and_then(|_| self.save_node_state()) {
                self.nodes = previous_nodes;
                self.join_tokens = previous_tokens;
                return Err(error);
            }
        }
        self.nodes_ui.pairing_limiter.record_success();
        self.nodes_ui.pairing_code.clear();
        let panel_url = self
            .panel_server
            .as_ref()
            .map(|server| server.url())
            .unwrap_or_else(|| node::DEFAULT_PANEL_URL.to_string());
        self.nodes_ui.notice = Some(format!(
            "Node {} added. Start `crafthost node --panel {panel_url}` on that machine to connect it outbound; no node port needs to be open.",
            record.name
        ));
        self.log_audit(
            audit::action::NODE_ADD,
            record.name.clone(),
            format!("{} at {} (paired by code)", record.id, record.address),
        );
        Ok(record)
    }

    /// Accepts an enrollment request sent outbound by a node. The panel token
    /// and single-use join token are checked before the record is stored.
    pub fn accept_outbound_enrollment(
        &mut self,
        request: &node::EnrollmentRequest,
    ) -> Result<NodeRecord, String> {
        self.require_node_manager()?;
        let previous_nodes = self.nodes.clone();
        let previous_tokens = self.join_tokens.clone();
        let panel_token = self.panel_token()?;
        let record = node::accept_node_offer(
            &mut self.nodes,
            &mut self.join_tokens,
            &panel_token,
            request,
            schedule::unix_now(),
        )?;
        if let Err(error) = self.save_node_state() {
            self.nodes = previous_nodes;
            self.join_tokens = previous_tokens;
            return Err(error);
        }
        self.nodes_ui.notice = Some(format!("Node {} enrolled from its request.", record.name));
        self.log_audit(
            audit::action::NODE_ADD,
            record.name.clone(),
            format!("{} at {}", record.id, record.address),
        );
        Ok(record)
    }

    /// Tests one remote node through its HTTPS transport and updates its status.
    pub fn test_node(&mut self, id: &str) -> Result<(), String> {
        self.require_node_manager()?;
        if self.is_local_node(id) {
            return Ok(());
        }
        let record = self
            .nodes
            .find(id)
            .cloned()
            .ok_or_else(|| "That node is no longer in the list.".to_string())?;
        if record.is_disabled() {
            return Err("This node is disabled.".to_string());
        }
        match self.probe_node_internal(id) {
            Ok(()) => {
                self.nodes_ui.test_result = Some("Reachable".to_string());
                self.nodes_ui.notice = Some(format!("Node {} is online (Reachable).", record.name));
                self.log_audit(
                    audit::action::NODE_TEST,
                    record.name.clone(),
                    "Connection test passed: Reachable",
                );
                Ok(())
            }
            Err(error) => {
                let outcome = node::classify_probe_error(&error);
                let message = if outcome == node::NodeProbeOutcome::Unreachable {
                    format!("Not reachable: {error}")
                } else {
                    outcome.message().to_string()
                };
                self.nodes_ui.test_result = Some(message.clone());
                self.log_audit(
                    audit::action::NODE_TEST,
                    record.name.clone(),
                    format!("Connection test failed: {message}"),
                );
                Err(message)
            }
        }
    }

    pub fn disable_node(&mut self, id: &str) -> Result<(), String> {
        self.require_node_manager()?;
        if self.is_local_node(id) {
            return Err("The local node cannot be disabled.".to_string());
        }
        let previous = self.nodes.clone();
        let name = {
            let record = self
                .nodes
                .find_mut(id)
                .ok_or_else(|| "That node is no longer in the list.".to_string())?;
            record.mark_disabled();
            record.name.clone()
        };
        if let Err(error) = self.save_node_state() {
            self.nodes = previous;
            return Err(error);
        }
        self.nodes_ui.notice = Some(format!("Node {name} disabled."));
        self.log_audit(audit::action::NODE_DISABLE, name, "Remote actions disabled");
        Ok(())
    }

    pub fn remove_node(&mut self, id: &str) -> Result<(), String> {
        self.require_node_manager()?;
        if self.is_local_node(id) {
            return Err("The local node cannot be removed.".to_string());
        }
        let name = self
            .nodes
            .find(id)
            .map(|record| record.name.clone())
            .ok_or_else(|| "That node is no longer in the list.".to_string())?;
        let assigned: Vec<&str> = self
            .cfg
            .servers
            .iter()
            .filter(|server| {
                !server.is_local_node(&self.node_identity.id) && server.node_id.trim() == id
            })
            .map(|server| server.name.as_str())
            .collect();
        if !assigned.is_empty() {
            return Err(format!(
                "Node {name} still has {} server(s) ({}). Remove or move them before removing the node.",
                assigned.len(),
                assigned.join(", ")
            ));
        }
        let previous = self.nodes.clone();
        let removed = self.nodes.remove(id)?;
        if let Err(error) = self.save_node_state() {
            self.nodes = previous;
            return Err(error);
        }
        self.nodes_ui.notice = Some(format!("Node {} removed.", removed.name));
        self.log_audit(
            audit::action::NODE_REMOVE,
            removed.name,
            "Node record removed",
        );
        Ok(())
    }

    fn apply_nodes_action(&mut self, action: NodesAction) {
        self.nodes_ui.error = None;
        match action {
            NodesAction::CreatePairingCode => {
                if let Err(error) = self.create_node_pairing_code() {
                    self.nodes_ui.error = Some(error);
                }
            }
            NodesAction::CreateToken => {
                if let Err(error) = self.create_join_token() {
                    self.nodes_ui.error = Some(error);
                }
            }
            NodesAction::SaveNode => {
                let editing = self.nodes_ui.editing_id.clone();
                let name = self.nodes_ui.token_name.clone();
                let address = self.nodes_ui.token_address.clone();
                let port = self.nodes_ui.token_port.trim().parse::<u16>().unwrap_or(0);
                let token = self.nodes_ui.token_secret.clone();
                let total_ram = self
                    .nodes_ui
                    .token_total_ram
                    .trim()
                    .parse::<u64>()
                    .unwrap_or(0);
                let total_disk = self
                    .nodes_ui
                    .token_total_disk
                    .trim()
                    .parse::<u64>()
                    .unwrap_or(0);
                let max_servers = self
                    .nodes_ui
                    .token_max_servers
                    .trim()
                    .parse::<u32>()
                    .unwrap_or(0);
                let result = match &editing {
                    Some(id) => self
                        .update_node(
                            id,
                            &name,
                            &address,
                            port,
                            &token,
                            total_ram,
                            total_disk,
                            max_servers,
                        )
                        .map(|record| (record, None)),
                    None => self.create_node(
                        &name,
                        &address,
                        port,
                        &token,
                        total_ram,
                        total_disk,
                        max_servers,
                    ),
                };
                match result {
                    Ok((record, raw_token)) => {
                        self.nodes_ui.editing_id = None;
                        self.nodes_ui.token_name.clear();
                        self.nodes_ui.token_address.clear();
                        self.nodes_ui.token_port.clear();
                        self.nodes_ui.token_secret.clear();
                        self.nodes_ui.token_total_ram.clear();
                        self.nodes_ui.token_total_disk.clear();
                        self.nodes_ui.token_max_servers.clear();
                        if let Some(raw) = raw_token {
                            self.nodes_ui.issued_node_token = Some(IssuedNodeToken {
                                node_id: record.id.clone(),
                                name: record.name.clone(),
                                token: raw,
                            });
                        }
                    }
                    Err(error) => self.nodes_ui.error = Some(error),
                }
            }
            NodesAction::RotateToken(id) => {
                if let Err(error) = self.rotate_node_token(&id) {
                    self.nodes_ui.error = Some(error);
                }
            }
            NodesAction::RefreshStats => self.refresh_node_stats(),
            NodesAction::AddPairing => {
                let code = self.nodes_ui.pairing_code.clone();
                if let Err(error) = self.add_node_with_pairing_code(&code) {
                    self.nodes_ui.error = Some(error);
                }
            }
            NodesAction::Add => {
                let name = self.nodes_ui.new_name.trim().to_string();
                let address = self.nodes_ui.new_address.trim().to_string();
                let fingerprint = self.nodes_ui.new_fingerprint.trim().to_string();
                let join = self.nodes_ui.join_token.trim().to_string();
                if let Err(error) = self.add_node(&name, &address, &fingerprint, &join) {
                    self.nodes_ui.error = Some(error);
                }
            }
            NodesAction::Test(id) => {
                if let Err(error) = self.test_node(&id) {
                    self.nodes_ui.error = Some(error);
                }
            }
            NodesAction::Reconnect(id) => {
                if let Err(error) = self.reconnect_node(&id) {
                    self.nodes_ui.error = Some(error);
                }
            }
            NodesAction::Disable(id) => {
                if let Err(error) = self.disable_node(&id) {
                    self.nodes_ui.error = Some(error);
                }
            }
            NodesAction::Remove(id) => {
                self.nodes_ui.pending_remove = None;
                if let Err(error) = self.remove_node(&id) {
                    self.nodes_ui.error = Some(error);
                }
            }
        }
    }

    /// App-wide settings card that opens the Nodes screen.
    pub(crate) fn nodes_card(&mut self, ui: &mut egui::Ui) {
        let local_name = self.node_identity.name.clone();
        let remote_count = self.nodes.nodes.len();
        let mut open = false;
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            card_header(
                ui,
                "Nodes",
                "The local node and enrolled remote machines",
                |ui| {
                    if theme::primary_button(ui, "Open Nodes").clicked() {
                        open = true;
                    }
                },
            );
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new("Local node:")
                        .size(11.0)
                        .color(theme::muted()),
                );
                ui.label(
                    RichText::new(&local_name)
                        .size(11.5)
                        .strong()
                        .color(theme::text_strong()),
                );
                theme::chip(ui, "Loopback only", theme::accent());
                let remote = match remote_count {
                    0 => "No remote nodes".to_string(),
                    1 => "1 remote node".to_string(),
                    count => format!("{count} remote nodes"),
                };
                theme::chip(ui, &remote, theme::muted());
            });
            ui.label(
                RichText::new(
                    "Owners and admins can enroll remote machines over HTTPS. The local node stays on 127.0.0.1 and cannot be removed.",
                )
                .size(10.5)
                .color(theme::muted()),
            );
            help_text(
                ui,
                "Open Nodes adds, tests, disables or removes remote machines. The local node always stays available.",
            );
        });
        if open {
            self.open_nodes();
        }
    }

    /// Refreshes the capacity sample while the Nodes dialog is open, outside
    /// the dialog draw path.
    pub fn poll_nodes_dialog(&mut self) {
        if !self.nodes_ui.open || self.current_user().is_none() {
            return;
        }
        if self
            .nodes_ui
            .stats_at
            .is_none_or(|at| at.elapsed() >= Duration::from_secs(5))
        {
            self.refresh_node_stats();
        }
        if let Some(offer) = self.nodes_ui.pairing_offer.clone() {
            if self
                .nodes_ui
                .pairing_poll_at
                .is_none_or(|at| at.elapsed() >= Duration::from_millis(400))
            {
                self.nodes_ui.pairing_poll_at = Some(Instant::now());
                let now = schedule::unix_now();
                let status = node::PanelPairingCodes::load(&crate::model::data_dir())
                    .map(|codes| codes.status(&offer.code, now))
                    .unwrap_or(node::PanelPairingStatus::Missing);
                let previous = self.nodes_ui.pairing_status;
                self.nodes_ui.pairing_status = Some(status);
                if matches!(
                    status,
                    node::PanelPairingStatus::Used
                        | node::PanelPairingStatus::Expired
                        | node::PanelPairingStatus::Missing
                ) {
                    // The code can no longer pair anything: stop the gateway
                    // so no pairing listener stays open. New code restarts it.
                    self.node_gateway = None;
                }
                if matches!(status, node::PanelPairingStatus::Used)
                    && !matches!(previous, Some(node::PanelPairingStatus::Used))
                {
                    self.nodes_ui.notice = Some(
                        "A device paired with this code. It is listed below and connects outbound."
                            .to_string(),
                    );
                    self.refresh_node_stats();
                }
            }
        }
    }

    /// Collects the values the Nodes dialog shows before the window is drawn.
    pub fn nodes_dialog_data(&self) -> NodesDialogData {
        NodesDialogData {
            can_manage: self.can_manage_nodes(),
            local_name: self.node_identity.name.clone(),
            local_id: self.node_identity.id.clone(),
            records: self.nodes.nodes.clone(),
            issued: self.nodes_ui.issued_join_token.clone(),
            stats: self.nodes_ui.stats.clone(),
            assigned: {
                let mut assigned = HashMap::new();
                for server in &self.cfg.servers {
                    let node_id = server.node_id.trim();
                    if !node_id.is_empty() && !server.is_local_node(&self.node_identity.id) {
                        *assigned.entry(node_id.to_string()).or_insert(0) += 1;
                    }
                }
                assigned
            },
        }
    }

    pub fn nodes_dialog(&mut self, ctx: &egui::Context, data: NodesDialogData) {
        if !self.nodes_ui.open {
            return;
        }
        if self.current_user().is_none() {
            self.nodes_ui.open = false;
            return;
        }
        let NodesDialogData {
            can_manage,
            local_name: _,
            local_id: _,
            records,
            issued,
            stats: _,
            assigned,
        } = data;
        let overview_rows = self.node_overview_rows();
        let mut expanded_nodes = self.nodes_ui.expanded_nodes.clone();

        let mut open = self.nodes_ui.open;
        let mut pairing_code = self.nodes_ui.pairing_code.clone();
        let mut close_clicked = false;
        let mut error = self.nodes_ui.error.take();
        let mut notice = self.nodes_ui.notice.take();
        let mut new_name = self.nodes_ui.new_name.clone();
        let mut new_address = self.nodes_ui.new_address.clone();
        let mut new_fingerprint = self.nodes_ui.new_fingerprint.clone();
        let mut join_token = self.nodes_ui.join_token.clone();
        let mut token_name = self.nodes_ui.token_name.clone();
        let mut token_address = self.nodes_ui.token_address.clone();
        let mut token_port = self.nodes_ui.token_port.clone();
        let mut token_secret = self.nodes_ui.token_secret.clone();
        let mut token_total_ram = self.nodes_ui.token_total_ram.clone();
        let mut token_total_disk = self.nodes_ui.token_total_disk.clone();
        let mut token_max_servers = self.nodes_ui.token_max_servers.clone();
        let mut editing_id = self.nodes_ui.editing_id.clone();
        let test_result = self.nodes_ui.test_result.clone();
        let mut pending_remove = self.nodes_ui.pending_remove.clone();
        let issued_node_token = self.nodes_ui.issued_node_token.clone();
        let mut copied_token = false;
        let mut copied_code = false;
        let pairing_offer = self.nodes_ui.pairing_offer.clone();
        let pairing_status = self.nodes_ui.pairing_status;
        if pairing_offer.is_some()
            && matches!(
                pairing_status,
                Some(node::PanelPairingStatus::Active { .. })
            )
        {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
        let mut action: Option<NodesAction> = None;

        egui::Window::new("Nodes")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .default_width(theme::dialog_width(ctx, 1010.0))
            .show(ctx, |ui| {
                ui.set_width(theme::dialog_content_width(ui, 980.0));
                ui.label(
                    RichText::new(
                        "A node is another machine that hosts Crafthost servers and that this app manages with it.",
                    )
                    .size(11.5)
                    .color(theme::text_strong()),
                );
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Machines").size(14.0).strong());
                    let count = match records.len() {
                        0 => "No remote nodes".to_string(),
                        1 => "1 remote node".to_string(),
                        count => format!("{count} remote nodes"),
                    };
                    theme::chip(ui, &count, theme::muted());
                    ui.with_layout(
                        egui::Layout::right_to_left(egui::Align::Center),
                        |ui| {
                            if theme::ghost_button(ui, "Refresh capacity").clicked() {
                                action = Some(NodesAction::RefreshStats);
                            }
                        },
                    );
                });
                help_text(
                    ui,
                    "Refresh capacity reads CPU, memory and disk from reachable nodes. Offline or disabled nodes show no numbers.",
                );
                ui.label(
                    RichText::new(
                        "The local node stays on this computer over 127.0.0.1. Remote nodes use HTTPS with a pinned certificate fingerprint. Every enrollment or remote action needs an owner or admin account.",
                    )
                    .size(10.5)
                    .color(theme::muted()),
                );
                if !can_manage {
                    ui.label(
                        RichText::new("Only an owner or admin can manage nodes.")
                            .size(11.0)
                            .color(theme::red()),
                    );
                }
                if let Some(error) = &error {
                    ui.label(RichText::new(error).size(11.0).color(theme::red()));
                }
                if let Some(notice) = &notice {
                    ui.label(RichText::new(notice).size(11.0).color(theme::accent()));
                }
                if copied_token {
                    ui.label(
                        RichText::new("Node token copied.")
                            .size(11.0)
                            .color(theme::accent()),
                    );
                }
                if let Some(result) = &test_result {
                    ui.label(
                        RichText::new(format!("Connection test: {result}"))
                            .size(11.0)
                            .color(theme::accent()),
                    );
                }
                if let Some(id) = pending_remove.clone() {
                    let name = records
                        .iter()
                        .find(|record| record.id == id)
                        .map(|record| record.name.clone())
                        .unwrap_or_else(|| id.clone());
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!(
                                "Remove node {name}? Its record is forgotten on this computer."
                            ))
                            .size(11.0)
                            .color(theme::red()),
                        );
                        if theme::primary_button(ui, "Confirm remove").clicked() {
                            action = Some(NodesAction::Remove(id.clone()));
                        }
                        if theme::ghost_button(ui, "Cancel").clicked() {
                            pending_remove = None;
                        }
                    });
                }
                ui.add_space(6.0);

                theme::scroll_area(
                    ui,
                    egui::ScrollArea::vertical()
                        .max_height(400.0)
                        .auto_shrink([false, true]),
                    |ui| {
                        egui::Frame::new()
                            .fill(theme::card_color())
                            .corner_radius(egui::CornerRadius::ZERO)
                            .inner_margin(10)
                            .show(ui, |ui| {
                                ui.set_width(theme::dialog_content_width(ui, 960.0));
                                ui.label(
                                    RichText::new("Pair a node")
                                        .size(13.0)
                                        .strong()
                                        .color(theme::text_strong()),
                                );
                                ui.label(
                                    RichText::new(
                                        "Create a code on this computer, then open Connect as node in the Android app or the desktop app on the other computer and enter it. The code is valid for 10 minutes and works once. No port is opened on the node.",
                                    )
                                    .size(10.5)
                                    .color(theme::muted()),
                                );
                                match &pairing_offer {
                                    Some(offer) => {
                                        let now = schedule::unix_now();
                                        let status = pairing_status.unwrap_or(
                                            node::PanelPairingStatus::Active {
                                                remaining_secs: offer.remaining_secs(now),
                                            },
                                        );
                                        ui.horizontal(|ui| {
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(offer.display_code())
                                                        .monospace()
                                                        .size(22.0)
                                                        .strong()
                                                        .color(theme::text_strong()),
                                                )
                                                .selectable(true),
                                            );
                                            if theme::ghost_button(ui, "Copy code").clicked() {
                                                ui.ctx().copy_text(offer.display_code());
                                                copied_code = true;
                                            }
                                        });
                                        match status {
                                            node::PanelPairingStatus::Active { remaining_secs } => {
                                                let total = (offer.expires_at - offer.created_at).max(1) as f32;
                                                let fraction = (remaining_secs as f32 / total).clamp(0.0, 1.0);
                                                ui.add(
                                                    egui::ProgressBar::new(fraction)
                                                        .desired_width(320.0)
                                                        .text(format!(
                                                            "Expires in {}:{:02}",
                                                            remaining_secs / 60,
                                                            remaining_secs % 60
                                                        )),
                                                );
                                                ui.label(
                                                    RichText::new("Active. Enter this code on the node device now.")
                                                        .size(10.5)
                                                        .color(theme::accent()),
                                                );
                                            }
                                            node::PanelPairingStatus::Used => {
                                                ui.label(
                                                    RichText::new("Code used. The node is listed below and connects outbound.")
                                                        .size(10.5)
                                                        .color(theme::accent()),
                                                );
                                            }
                                            node::PanelPairingStatus::Expired => {
                                                ui.label(
                                                    RichText::new("Code expired. Create a new code.")
                                                        .size(10.5)
                                                        .color(theme::red()),
                                                );
                                            }
                                            node::PanelPairingStatus::Missing => {
                                                ui.label(
                                                    RichText::new("Code replaced. Only the newest code works.")
                                                        .size(10.5)
                                                        .color(theme::muted()),
                                                );
                                            }
                                        }
                                        ui.horizontal(|ui| {
                                            ui.add_enabled_ui(can_manage, |ui| {
                                                if theme::primary_button(ui, "New code").clicked() {
                                                    action = Some(NodesAction::CreatePairingCode);
                                                }
                                            });
                                        });
                                    }
                                    None => {
                                        ui.label(
                                            RichText::new("No pairing code yet. Create one when the node device is ready.")
                                                .size(10.5)
                                                .color(theme::muted()),
                                        );
                                        ui.horizontal(|ui| {
                                            ui.add_enabled_ui(can_manage, |ui| {
                                                if theme::primary_button(ui, "Create pairing code").clicked() {
                                                    action = Some(NodesAction::CreatePairingCode);
                                                }
                                            });
                                        });
                                    }
                                }
                            });

                        ui.add_space(6.0);
                        if let Some(next) = node_overview_section(
                            ui,
                            &overview_rows,
                            &mut expanded_nodes,
                            can_manage,
                            pending_remove.as_deref(),
                            &assigned,
                        ) {
                            match next {
                                OverviewAction::Test(id) => {
                                    action = Some(NodesAction::Test(id));
                                }
                                OverviewAction::Reconnect(id) => {
                                    action = Some(NodesAction::Reconnect(id));
                                }
                                OverviewAction::Disable(id) => {
                                    action = Some(NodesAction::Disable(id));
                                }
                                OverviewAction::RotateToken(id) => {
                                    action = Some(NodesAction::RotateToken(id));
                                }
                                OverviewAction::Remove(id) => {
                                    pending_remove = Some(id);
                                }
                                OverviewAction::Edit(id) => {
                                    if let Some(record) = records.iter().find(|record| record.id == id)
                                    {
                                        token_name = record.name.clone();
                                        token_address = record.address.clone();
                                        token_port = if record.port > 0 {
                                            record.port.to_string()
                                        } else {
                                            String::new()
                                        };
                                        token_secret.clear();
                                        token_total_ram = record.total_ram_mb.to_string();
                                        token_total_disk = record.total_disk_mb.to_string();
                                        token_max_servers = record.max_servers.to_string();
                                        editing_id = Some(record.id.clone());
                                        pending_remove = None;
                                    }
                                }
                            }
                        }
                        if records.is_empty() {
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new("No remote nodes are enrolled yet.")
                                    .size(11.0)
                                    .color(theme::muted()),
                            );
                        }

                        help_text(
                            ui,
                            "Test checks the connection. Disable keeps the record but stops using the node. Reconnect retries an offline node. Remove forgets it on this computer.",
                        );
                        ui.add_space(10.0);
                        egui::CollapsingHeader::new("Advanced")
                            .default_open(false)
                            .show(ui, |ui| {
                        ui.label(
                            RichText::new(if editing_id.is_some() {
                                "Edit node"
                            } else {
                                "Add node by token"
                            })
                            .size(13.0)
                            .strong(),
                        );
                        ui.label(
                            RichText::new(
                                "Optional: add a node by hand. A name is enough. Address and port are only labels in the list; no port is opened or needed. Leave access token empty to create a new token once.",
                            )
                            .size(10.5)
                            .color(theme::muted()),
                        );
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.add_enabled_ui(can_manage, |ui| {
                                labelled_field(ui, "New node name", &mut token_name, 180.0);
                                labelled_field(ui, "Address", &mut token_address, 180.0);
                                labelled_field(ui, "Port", &mut token_port, 55.0);
                                labelled_field(ui, "Access token", &mut token_secret, 160.0);
                            });
                        });
                        ui.horizontal(|ui| {
                            ui.add_enabled_ui(can_manage, |ui| {
                                labelled_field(ui, "Total RAM (MB)", &mut token_total_ram, 100.0);
                                labelled_field(
                                    ui,
                                    "Total disk space (MB)",
                                    &mut token_total_disk,
                                    110.0,
                                );
                                labelled_field(
                                    ui,
                                    "Maximum servers",
                                    &mut token_max_servers,
                                    70.0,
                                );
                            });
                            let parsed_port = token_port.trim().parse::<u16>().unwrap_or(0);
                            let endpoint = node::endpoint_for(token_address.trim(), parsed_port);
                            let can_save = can_manage
                                && !token_name.trim().is_empty()
                                && valid_node_address(&endpoint);
                            ui.add_enabled_ui(can_save, |ui| {
                                let label = if editing_id.is_some() {
                                    "Save node"
                                } else {
                                    "Add with token"
                                };
                                if theme::primary_button(ui, label).clicked() {
                                    action = Some(NodesAction::SaveNode);
                                }
                            });
                            if editing_id.is_some() && theme::ghost_button(ui, "Cancel edit").clicked() {
                                editing_id = None;
                                token_name.clear();
                                token_address.clear();
                                token_port.clear();
                                token_secret.clear();
                                token_total_ram.clear();
                                token_total_disk.clear();
                                token_max_servers.clear();
                            }
                        });
                        if let Some(issued) = &issued_node_token {
                            ui.add_space(4.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new(format!(
                                        "Node token for {} (shown once):",
                                        issued.name
                                    ))
                                    .size(10.5)
                                    .color(theme::muted()),
                                );
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&issued.token).monospace().size(10.5),
                                    )
                                    .selectable(true),
                                );
                            });
                            ui.horizontal(|ui| {
                                if theme::primary_button(ui, "Copy token").clicked() {
                                    ui.ctx().copy_text(issued.token.clone());
                                    copied_token = true;
                                }
                                ui.label(
                                    RichText::new(format!("Node id {}", issued.node_id))
                                        .size(10.0)
                                        .color(theme::muted()),
                                );
                            });
                            ui.add_space(4.0);
                            ui.label(RichText::new("Connect the node:").size(10.5).strong());
                            ui.label(
                                RichText::new(
                                    "1. On the node device open Crafthost settings > Connect as node > Set up by hand and paste the copied token.",
                                )
                                .size(10.5)
                                .color(theme::muted()),
                            );
                            ui.label(
                                RichText::new(
                                    "2. Enter the main computer address: https://127.0.0.1:8443 on this same computer, or the https:// address of the main computer. Click Connect with token.",
                                )
                                .size(10.5)
                                .color(theme::muted()),
                            );
                            ui.label(
                                RichText::new(
                                    "Or in a terminal on the node: `crafthost node --panel <main computer address> --token <token>`. The agent opens no port, so no firewall rule is needed.",
                                )
                                .size(10.5)
                                .color(theme::muted()),
                            );
                        }
                        help_text(
                            ui,
                            "The token is stored only as a hash in the panel document. Copy it now; it cannot be shown again after this dialog closes.",
                        );
                        ui.add_space(10.0);
                        ui.label(RichText::new("Add remote node").size(13.0).strong());
                        ui.label(
                            RichText::new(
                                "On the node machine, run `crafthost node pair` (Pair this device) to get an 8-character pairing code. Enter it here. The code adds the node and its one-time token without opening a port. Then start `crafthost node --panel <panel URL>` on that machine so it registers outbound.",
                            )
                            .size(10.5)
                            .color(theme::muted()),
                        );
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.add_enabled_ui(can_manage, |ui| {
                                labelled_field(ui, "Pairing code", &mut pairing_code, 220.0);
                            });
                            let can_pair = can_manage && !pairing_code.trim().is_empty();
                            ui.add_enabled_ui(can_pair, |ui| {
                                if theme::primary_button(ui, "Add node").clicked() {
                                    action = Some(NodesAction::AddPairing);
                                }
                            });
                        });
                        help_text(
                            ui,
                            "Pairing code: 8 characters, valid for 10 minutes and single use. The node connects outbound to the panel; no port needs to be open. On another computer, paste the pairing link from the node here instead.",
                        );
                        ui.add_space(10.0);
                        ui.separator();
                                ui.label(RichText::new("Manual setup").size(12.5).strong());
                                ui.label(
                                    RichText::new(
                                        "Legacy: only for an older node listener that has its own HTTPS address and certificate. For a normal node, use Add node by token above.",
                                    )
                                    .size(10.5)
                                    .color(theme::muted()),
                                );
                                ui.horizontal(|ui| {
                                    ui.add_enabled_ui(can_manage, |ui| {
                                        if theme::primary_button(ui, "Create join token").clicked() {
                                            action = Some(NodesAction::CreateToken);
                                        }
                                    });
                                    if let Some(issued) = &issued {
                                        ui.label(
                                            RichText::new(format!(
                                                "Expires {}",
                                                last_seen_label(issued.expires_at)
                                            ))
                                            .size(10.5)
                                            .color(theme::muted()),
                                        );
                                    }
                                });
                                if let Some(issued) = &issued {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label(
                                            RichText::new("Join token (shown once):")
                                                .size(10.5)
                                                .color(theme::muted()),
                                        );
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(&issued.token).monospace().size(10.5),
                                            )
                                            .selectable(true),
                                        );
                                    });
                                }
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    labelled_field(ui, "Node name", &mut new_name, 180.0);
                                    labelled_field(ui, "HTTPS address", &mut new_address, 220.0);
                                });
                                ui.horizontal(|ui| {
                                    labelled_field(
                                        ui,
                                        "Certificate fingerprint",
                                        &mut new_fingerprint,
                                        280.0,
                                    );
                                    labelled_field(ui, "Join token", &mut join_token, 220.0);
                                });
                                help_text(
                                    ui,
                                    "Node name: a label to recognize this machine. HTTPS address: the remote node address; port 443 is used without one.",
                                );
                                help_text(
                                    ui,
                                    "Certificate fingerprint: SHA-256 hash of the node's TLS certificate. Join token: the one-time token from that node.",
                                );
                                help_text(
                                    ui,
                                    "Create join token makes a one-time token for another machine; it expires and is shown once.",
                                );
                                ui.add_space(4.0);
                                let can_add = can_manage
                                    && !new_name.trim().is_empty()
                                    && !new_address.trim().is_empty()
                                    && !new_fingerprint.trim().is_empty()
                                    && !join_token.trim().is_empty();
                                ui.add_enabled_ui(can_add, |ui| {
                                    if theme::primary_button(ui, "Add manual node").clicked() {
                                        action = Some(NodesAction::Add);
                                    }
                                });
                            });
                    },
                );
                ui.add_space(6.0);
                let response = theme::ghost_button(ui, "Close");
                dialog_auto_focus(ctx, "nodes-close", &response);
                if response.clicked() {
                    close_clicked = true;
                }
            });

        if close_clicked {
            open = false;
        }
        self.nodes_ui.open = open;
        if !open {
            self.stop_node_pairing();
        }
        self.nodes_ui.error = error.take();
        self.nodes_ui.notice = notice.take();
        self.nodes_ui.pairing_code = pairing_code;
        self.nodes_ui.new_name = new_name;
        self.nodes_ui.new_address = new_address;
        self.nodes_ui.new_fingerprint = new_fingerprint;
        self.nodes_ui.join_token = join_token;
        self.nodes_ui.token_name = token_name;
        self.nodes_ui.token_address = token_address;
        self.nodes_ui.token_port = token_port;
        self.nodes_ui.token_secret = token_secret;
        self.nodes_ui.token_total_ram = token_total_ram;
        self.nodes_ui.token_total_disk = token_total_disk;
        self.nodes_ui.token_max_servers = token_max_servers;
        self.nodes_ui.editing_id = editing_id;
        self.nodes_ui.expanded_nodes = expanded_nodes;
        self.nodes_ui.test_result = test_result;
        self.nodes_ui.pending_remove = pending_remove;
        if copied_token {
            self.nodes_ui.notice = Some("Node token copied.".to_string());
        }
        if copied_code {
            self.nodes_ui.notice = Some("Pairing code copied.".to_string());
        }
        if let Some(action) = action {
            self.apply_nodes_action(action);
        }
    }

    /// Settings card that shows where a server runs and opens the move dialog.
    pub(crate) fn server_node_card(&mut self, ui: &mut egui::Ui, id: &str) {
        let Some(server) = self.cfg.find(id).cloned() else {
            return;
        };
        let local = server.is_local_node(&self.node_identity.id);
        let node_label = if local {
            "This computer".to_string()
        } else {
            self.nodes
                .find(server.node_id.trim())
                .map(|record| record.name.clone())
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| server.node_id.trim().to_string())
        };
        let can_manage = self.can_manage_nodes();
        let running = self.live_status_of(id).is_active();
        let mut open_move = false;
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            card_header(ui, "Node", "where this server runs", |_ui| {});
            ui.label(
                RichText::new(format!(
                    "{} runs on {} at {}.",
                    server.name,
                    node_label,
                    server.dir.display()
                ))
                .size(12.0),
            );
            ui.label(
                RichText::new(
                    "Move a stopped server to another node. Crafthost copies every file except session.lock and leaves the old folder in place. Backups stay on the old node.",
                )
                .size(11.0)
                .color(theme::muted()),
            );
            ui.add_space(4.0);
            let reason = if !can_manage {
                "Only an owner or admin can move a server to another node."
            } else if running {
                "Stop the server before moving it to another node."
            } else {
                ""
            };
            let button = ui.add_enabled(
                reason.is_empty(),
                egui::Button::new(RichText::new("Move server...").size(12.0)),
            );
            let button = button.on_disabled_hover_text(reason);
            if button.clicked() {
                open_move = true;
            }
        });
        if open_move {
            self.move_server_ui.open(id);
        }
    }

    /// Modal for moving one server to another node. Uses the same folder
    /// checks, file copy and record update as the web panel.
    pub fn move_server_dialog(&mut self, ctx: &egui::Context) {
        let Some(server_id) = self.move_server_ui.server_id.clone() else {
            return;
        };
        let Some(server) = self.cfg.find(&server_id).cloned() else {
            self.move_server_ui.server_id = None;
            return;
        };
        let local_id = self.node_identity.id.clone();
        let current_local = server.is_local_node(&local_id);
        let current_label = if current_local {
            "This computer".to_string()
        } else {
            self.nodes
                .find(server.node_id.trim())
                .map(|record| record.name.clone())
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| server.node_id.trim().to_string())
        };
        let mut targets: Vec<(String, String)> = Vec::new();
        if !current_local {
            targets.push((local_id.clone(), "This computer".to_string()));
        }
        for record in self
            .nodes
            .nodes
            .iter()
            .filter(|record| !record.is_disabled())
        {
            if !current_local && record.id == server.node_id.trim() {
                continue;
            }
            if current_local && record.id == local_id {
                continue;
            }
            targets.push((record.id.clone(), record.name.clone()));
        }
        if !targets
            .iter()
            .any(|(id, _)| id == &self.move_server_ui.target_node_id)
        {
            self.move_server_ui.target_node_id = targets
                .first()
                .map(|(id, _)| id.clone())
                .unwrap_or_default();
        }
        let mut open = true;
        let mut submit = false;
        let mut cancel = false;
        egui::Window::new(format!("Move {} to another node", server.name))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .default_width(theme::dialog_width(ctx, 520.0))
            .show(ctx, |ui| {
                ui.set_width(theme::dialog_content_width(ui, 500.0));
                ui.label(
                    RichText::new(format!(
                        "{} runs on {} at {}.",
                        server.name,
                        current_label,
                        server.dir.display()
                    ))
                    .size(12.0),
                );
                ui.label(
                    RichText::new(
                        "Crafthost copies every file except session.lock and then points the server at the new node. The server must be stopped. Backups stay on the old node.",
                    )
                    .size(11.0)
                    .color(theme::muted()),
                );
                ui.add_space(6.0);
                if targets.is_empty() {
                    ui.label(
                        RichText::new("No other node is available. Enroll a node first.")
                            .size(11.5)
                            .color(theme::muted()),
                    );
                } else {
                    ui.label(RichText::new("Target node").size(11.0).strong());
                    for (id, label) in &targets {
                        ui.selectable_value(
                            &mut self.move_server_ui.target_node_id,
                            id.clone(),
                            label,
                        );
                    }
                    ui.add_space(4.0);
                    ui.label(RichText::new("Folder on the target node").size(11.0).strong());
                    ui.add(
                        egui::TextEdit::singleline(&mut self.move_server_ui.folder)
                            .hint_text("/srv/minecraft or C:\\servers\\minecraft")
                            .desired_width(f32::INFINITY),
                    );
                    ui.label(
                        RichText::new("Choose a new or empty folder on that node.")
                            .size(10.5)
                            .color(theme::muted()),
                    );
                }
                if let Some(error) = &self.move_server_ui.error {
                    ui.add_space(4.0);
                    ui.label(RichText::new(error).size(11.0).color(theme::red()));
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let can_submit = !targets.is_empty();
                    if ui
                        .add_enabled(can_submit, egui::Button::new("Move server"))
                        .clicked()
                    {
                        submit = true;
                    }
                    if theme::ghost_button(ui, "Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        if !open || cancel {
            self.move_server_ui.server_id = None;
            return;
        }
        if submit {
            let target = self.move_server_ui.target_node_id.clone();
            let folder = self.move_server_ui.folder.trim().to_string();
            if target.is_empty() || folder.is_empty() {
                self.move_server_ui.error =
                    Some("Choose a target node and a folder on that node.".to_string());
                return;
            }
            match self.move_server_to_node(&server_id, &target, &folder) {
                Ok(message) => {
                    self.toast(message, false);
                    self.move_server_ui.server_id = None;
                    self.move_server_ui.error = None;
                }
                Err(error) => {
                    self.move_server_ui.error = Some(error);
                }
            }
        }
    }
}

/// Keeps the node storage types close to the UI for tests and callers that
/// only import `crate::ui::nodes`.
#[allow(dead_code)]
fn _node_types(_: &NodeRegistry, _: &JoinTokens) {}
