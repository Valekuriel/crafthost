//! Live node capacity sampling for the Nodes screen and node pickers.

use std::path::Path;
use std::time::Duration;

use crate::node::protocol::NodeStats;
use crate::platform::resources;

/// Samples CPU, memory and free disk for one node. CPU is measured over a
/// short interval so the first sample is meaningful; missing platform metrics
/// stay `None` instead of being guessed.
pub fn collect(disk_path: &Path) -> NodeStats {
    let (memory_used_bytes, memory_total_bytes) = match resources::system_ram() {
        Some((used, total)) => (Some(used), Some(total)),
        None => (None, None),
    };
    NodeStats {
        cpu_percent: cpu_percent(),
        memory_used_bytes,
        memory_total_bytes,
        disk_free_bytes: resources::disk_free(disk_path),
    }
}

fn cpu_percent() -> Option<f32> {
    let (total_before, idle_before) = resources::system_cpu_ticks()?;
    std::thread::sleep(Duration::from_millis(100));
    let (total_after, idle_after) = resources::system_cpu_ticks()?;
    let total = total_after.saturating_sub(total_before);
    if total == 0 {
        return None;
    }
    let idle = idle_after.saturating_sub(idle_before);
    let busy = total.saturating_sub(idle);
    Some(((busy as f64 / total as f64) * 100.0).clamp(0.0, 100.0) as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stats_report_available_metrics_without_panicking() {
        let dir = std::env::temp_dir();
        let stats = collect(&dir);
        if let Some(percent) = stats.cpu_percent {
            assert!((0.0..=100.0).contains(&percent), "{percent}");
        }
        if let (Some(used), Some(total)) = (stats.memory_used_bytes, stats.memory_total_bytes) {
            assert!(used <= total, "{used} > {total}");
        }
        if let Some(free) = stats.disk_free_bytes {
            assert!(free > 0);
        }
    }
}
