//! Pure data and formatting for the Node overview in the Nodes screen.
//! The app collects live values, this module turns them into display rows so
//! the table, the phone cards and the tests share the same rules.

use crate::node::{NodeStats, NodeStatus};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeServerRow {
    pub name: String,
    pub status: String,
    pub running: bool,
    /// The node reported this name, but no local server config is assigned.
    pub reported_only: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeOverviewRow {
    pub id: String,
    pub name: String,
    pub local: bool,
    pub status: String,
    pub online: bool,
    pub server_count: u32,
    pub servers: Vec<NodeServerRow>,
    pub cpu: String,
    pub ram: String,
    pub disk: String,
    pub last_answer: String,
    pub detail: String,
}

pub struct NodeOverviewInput {
    pub id: String,
    pub name: String,
    pub local: bool,
    pub status: NodeStatus,
    pub disabled: bool,
    pub servers: Vec<NodeServerRow>,
    pub reported_count: u32,
    pub stats: Option<NodeStats>,
    pub last_answer_unix: i64,
    pub now: i64,
    pub detail: String,
}

pub fn build_row(input: NodeOverviewInput) -> NodeOverviewRow {
    let online = input.status == NodeStatus::Online;
    let server_count = input.reported_count.max(input.servers.len() as u32);
    let (cpu, ram, disk) = match input.stats.as_ref() {
        Some(stats) if online || input.local => (
            format_cpu(stats.cpu_percent),
            format_memory(stats.memory_used_bytes, stats.memory_total_bytes),
            format_disk(stats.disk_free_bytes, stats.disk_total_bytes),
        ),
        _ => ("n/a".to_string(), "n/a".to_string(), "n/a".to_string()),
    };
    let last_answer = last_answer_label(
        input.last_answer_unix,
        input.now,
        input.local,
        input.disabled,
        input.status,
    );
    NodeOverviewRow {
        id: input.id,
        name: input.name,
        local: input.local,
        status: if input.local {
            "Online".to_string()
        } else {
            input.status.label().to_string()
        },
        online,
        server_count,
        servers: input.servers,
        cpu,
        ram,
        disk,
        last_answer,
        detail: input.detail,
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const GIB: u64 = 1024 * 1024 * 1024;
    const MIB: u64 = 1024 * 1024;
    if bytes >= GIB {
        format!("{:.1} GiB", bytes as f64 / GIB as f64)
    } else {
        format!("{:.0} MiB", bytes as f64 / MIB as f64)
    }
}

pub fn format_cpu(cpu: Option<f32>) -> String {
    match cpu.filter(|value| value.is_finite()) {
        Some(value) => format!("{:.0}%", value.clamp(0.0, 100.0)),
        None => "n/a".to_string(),
    }
}

pub fn format_memory(used: Option<u64>, total: Option<u64>) -> String {
    match (used, total) {
        (Some(used), Some(total)) if total > 0 => {
            let percent = (used as f64 / total as f64 * 100.0).clamp(0.0, 100.0);
            format!(
                "{} / {} ({percent:.0}%)",
                format_bytes(used),
                format_bytes(total)
            )
        }
        (Some(used), _) => format_bytes(used),
        (None, Some(total)) => format!("? / {}", format_bytes(total)),
        _ => "n/a".to_string(),
    }
}

pub fn format_disk(free: Option<u64>, total: Option<u64>) -> String {
    match (free, total) {
        (Some(free), Some(total)) if total > 0 && free <= total => {
            let used = total.saturating_sub(free);
            let percent = (used as f64 / total as f64 * 100.0).clamp(0.0, 100.0);
            format!("{} free ({percent:.0}% used)", format_bytes(free))
        }
        (Some(free), _) => format!("{} free", format_bytes(free)),
        _ => "n/a".to_string(),
    }
}

/// "Last answer" for one node: a local clock time plus how long ago it was.
pub fn last_answer_label(
    last_unix: i64,
    now: i64,
    local: bool,
    disabled: bool,
    status: NodeStatus,
) -> String {
    if local {
        return "Just now".to_string();
    }
    if disabled {
        return "Disabled".to_string();
    }
    if last_unix <= 0 {
        return if status == NodeStatus::Unknown {
            "Not contacted yet".to_string()
        } else {
            "Never".to_string()
        };
    }
    let clock = chrono::DateTime::from_timestamp(last_unix, 0)
        .map(|utc| {
            utc.with_timezone(&chrono::Local)
                .format("%H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|| format!("{last_unix}"));
    let elapsed = now.saturating_sub(last_unix);
    let ago = if elapsed <= 2 {
        "just now".to_string()
    } else if elapsed < 60 {
        format!("{elapsed} s ago")
    } else if elapsed < 3600 {
        format!("{} min ago", elapsed / 60)
    } else if elapsed < 86_400 {
        format!("{} h ago", elapsed / 3600)
    } else {
        format!("{} d ago", elapsed / 86_400)
    };
    format!("{clock} ({ago})")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_stats() -> NodeStats {
        NodeStats {
            cpu_percent: Some(12.6),
            memory_used_bytes: Some(4 * 1024 * 1024 * 1024),
            memory_total_bytes: Some(16 * 1024 * 1024 * 1024),
            disk_free_bytes: Some(60 * 1024 * 1024 * 1024),
            disk_total_bytes: Some(100 * 1024 * 1024 * 1024),
            cpu_cores: Some(8),
        }
    }

    #[test]
    fn capacity_values_show_percent_and_free_space() {
        assert_eq!(format_cpu(Some(12.6)), "13%");
        assert_eq!(format_cpu(Some(f32::NAN)), "n/a");
        assert_eq!(
            format_memory(Some(4 * 1024 * 1024 * 1024), Some(16 * 1024 * 1024 * 1024)),
            "4.0 GiB / 16.0 GiB (25%)"
        );
        assert_eq!(
            format_disk(
                Some(60 * 1024 * 1024 * 1024),
                Some(100 * 1024 * 1024 * 1024)
            ),
            "60.0 GiB free (40% used)"
        );
        assert_eq!(format_disk(Some(1024 * 1024), None), "1 MiB free");
        assert_eq!(format_disk(None, None), "n/a");
    }

    #[test]
    fn last_answer_is_a_clock_time_with_relative_age_or_a_clear_empty_state() {
        let now = 1_700_000_100;
        let label = last_answer_label(now - 5, now, false, false, NodeStatus::Online);
        assert!(label.ends_with("(5 s ago)"), "{label}");
        assert!(label.contains(':'), "local clock time expected: {label}");
        assert_eq!(
            last_answer_label(0, now, false, false, NodeStatus::Unknown),
            "Not contacted yet"
        );
        assert_eq!(
            last_answer_label(0, now, false, false, NodeStatus::Offline),
            "Never"
        );
        assert_eq!(
            last_answer_label(now, now, false, true, NodeStatus::Disabled),
            "Disabled"
        );
        assert_eq!(
            last_answer_label(now, now, true, false, NodeStatus::Online),
            "Just now"
        );
    }

    #[test]
    fn offline_or_disabled_nodes_show_no_invented_stats() {
        let row = build_row(NodeOverviewInput {
            id: "node-1".to_string(),
            name: "Build box".to_string(),
            local: false,
            status: NodeStatus::Offline,
            disabled: false,
            servers: vec![NodeServerRow {
                name: "Survival".to_string(),
                status: "Stopped".to_string(),
                running: false,
                reported_only: false,
            }],
            reported_count: 2,
            stats: Some(sample_stats()),
            last_answer_unix: 100,
            now: 200,
            detail: "Agent 0.5.0".to_string(),
        });
        assert_eq!(row.status, "Offline");
        assert!(!row.online);
        assert_eq!(row.server_count, 2);
        assert_eq!(row.cpu, "n/a");
        assert_eq!(row.ram, "n/a");
        assert_eq!(row.disk, "n/a");
        assert!(
            row.last_answer.ends_with("(1 min ago)"),
            "{}",
            row.last_answer
        );
    }

    #[test]
    fn local_node_is_online_and_reports_its_count_and_stats() {
        let row = build_row(NodeOverviewInput {
            id: "local".to_string(),
            name: "Local node".to_string(),
            local: true,
            status: NodeStatus::Online,
            disabled: false,
            servers: Vec::new(),
            reported_count: 0,
            stats: Some(sample_stats()),
            last_answer_unix: 0,
            now: 200,
            detail: "This computer".to_string(),
        });
        assert_eq!(row.status, "Online");
        assert!(row.online);
        assert_eq!(row.cpu, "13%");
        assert_eq!(row.ram, "4.0 GiB / 16.0 GiB (25%)");
        assert_eq!(row.disk, "60.0 GiB free (40% used)");
        assert_eq!(row.last_answer, "Just now");
    }
}
