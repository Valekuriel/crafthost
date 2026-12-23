//! Per-server resource limits: defaults, validation, warnings and usage ratios.
//!
//! The desktop app, the web panel and the node agents all use these rules so a
//! limit is checked and shown the same way everywhere.

use std::path::Path;

pub const MIN_MEMORY_MB: u32 = 128;
pub const MAX_RAM_MB: u32 = 65_536;
pub const MAX_CPU_CORES: u32 = 64;
pub const MIN_DISK_LIMIT_MB: u64 = 128;
pub const MAX_DISK_LIMIT_MB: u64 = 4 * 1024 * 1024;
/// New servers start with a modest CPU and disk limit instead of unlimited.
pub const DEFAULT_CPU_CORES: u32 = 2;
pub const DEFAULT_DISK_LIMIT_MB: u64 = 10_240;
/// Values above these thresholds still save, but the UI warns about them.
pub const RAM_WARN_MB: u32 = 32_768;
pub const CPU_WARN_CORES: u32 = 32;
pub const DISK_WARN_MB: u64 = 1_048_576;
/// Usage at or above this percentage is drawn in the warning color.
pub const WARN_PERCENT: f64 = 85.0;

/// Capacity of the node that will run the server. Unknown values stay `None`
/// and only the absolute warning thresholds apply.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HostResources {
    pub ram_total_mb: Option<u64>,
    pub cpu_cores: Option<u32>,
    pub disk_free_mb: Option<u64>,
}

impl HostResources {
    /// Capacity of the local machine for one server folder.
    pub fn local_for(path: &Path) -> Self {
        let ram_total_mb =
            crate::platform::resources::system_ram().map(|(_, total)| total / (1024 * 1024));
        let cpu_cores = std::thread::available_parallelism()
            .ok()
            .map(|cores| cores.get() as u32);
        let disk_free_mb =
            crate::platform::resources::disk_free(path).map(|bytes| bytes / (1024 * 1024));
        Self {
            ram_total_mb,
            cpu_cores,
            disk_free_mb,
        }
    }
}

/// Checks the three limits. An `Err` blocks saving; the returned warnings are
/// shown to the user but do not block saving.
pub fn validate_limits(
    memory_min_mb: u32,
    memory_max_mb: u32,
    cpu_cores: u32,
    disk_limit_mb: u64,
    host: &HostResources,
) -> Result<Vec<String>, String> {
    if !(MIN_MEMORY_MB..=MAX_RAM_MB).contains(&memory_min_mb)
        || !(MIN_MEMORY_MB..=MAX_RAM_MB).contains(&memory_max_mb)
    {
        return Err(format!(
            "Memory must be between {MIN_MEMORY_MB} and {MAX_RAM_MB} MB."
        ));
    }
    if memory_min_mb > memory_max_mb {
        return Err("Minimum memory cannot be larger than maximum memory.".to_string());
    }
    if cpu_cores > MAX_CPU_CORES {
        return Err(format!(
            "CPU cores must be between 0 and {MAX_CPU_CORES} (0 = all available cores)."
        ));
    }
    if disk_limit_mb != 0 && !(MIN_DISK_LIMIT_MB..=MAX_DISK_LIMIT_MB).contains(&disk_limit_mb) {
        return Err(format!(
            "Disk limit must be 0 (no limit) or between {MIN_DISK_LIMIT_MB} and {MAX_DISK_LIMIT_MB} MB."
        ));
    }
    let mut warnings = Vec::new();
    if memory_max_mb > RAM_WARN_MB {
        warnings.push(format!(
            "RAM limit {memory_max_mb} MB is above the recommended {RAM_WARN_MB} MB; make sure the node has enough memory."
        ));
    }
    if let Some(total) = host.ram_total_mb.filter(|total| *total > 0) {
        if u64::from(memory_max_mb) * 100 > total * 80 {
            warnings.push(format!(
                "RAM limit {memory_max_mb} MB uses more than 80% of this node's {total} MB RAM."
            ));
        }
    }
    if cpu_cores > CPU_WARN_CORES {
        warnings.push(format!(
            "CPU limit {cpu_cores} cores is above the recommended {CPU_WARN_CORES} cores."
        ));
    }
    if let Some(cores) = host.cpu_cores.filter(|cores| *cores > 0) {
        if cpu_cores > cores {
            warnings.push(format!(
                "CPU limit {cpu_cores} is higher than this node's {cores} cores; Java can use at most {cores} cores."
            ));
        }
    }
    if disk_limit_mb > DISK_WARN_MB {
        warnings.push(format!(
            "Disk limit {disk_limit_mb} MB is above the recommended {DISK_WARN_MB} MB."
        ));
    }
    if let Some(free) = host.disk_free_mb {
        if disk_limit_mb > free {
            warnings.push(format!(
                "Disk limit {disk_limit_mb} MB is larger than the node's free disk space ({free} MB)."
            ));
        }
    }
    Ok(warnings)
}

/// Used memory as a percentage of the limit. Zero or a missing limit means
/// "no limit", so no percentage is shown.
pub fn usage_percent(used_bytes: u64, limit_mb: u64) -> Option<f32> {
    if limit_mb == 0 {
        return None;
    }
    let limit = limit_mb.saturating_mul(1024 * 1024);
    if limit == 0 {
        return None;
    }
    Some(((used_bytes as f64 / limit as f64) * 100.0).clamp(0.0, 999.9) as f32)
}

/// True when the usage ratio reaches the warning color threshold.
pub fn is_warning_percent(percent: Option<f32>) -> bool {
    percent.is_some_and(|percent| f64::from(percent) >= WARN_PERCENT)
}

/// True when a disk usage value is at or above the 85% warning threshold.
pub fn disk_near_limit(used_bytes: Option<u64>, limit_mb: u64) -> bool {
    used_bytes
        .and_then(|used| usage_percent(used, limit_mb))
        .is_some_and(|percent| f64::from(percent) >= WARN_PERCENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host() -> HostResources {
        HostResources {
            ram_total_mb: Some(16_384),
            cpu_cores: Some(8),
            disk_free_mb: Some(200_000),
        }
    }

    #[test]
    fn sensible_limits_pass_without_warnings() {
        let warnings = validate_limits(1024, 4096, 2, 10_240, &host()).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn invalid_limits_are_rejected() {
        assert!(validate_limits(64, 4096, 2, 10_240, &host()).is_err());
        assert!(validate_limits(1024, 100_000, 2, 10_240, &host()).is_err());
        assert!(validate_limits(4096, 1024, 2, 10_240, &host()).is_err());
        assert!(validate_limits(1024, 4096, 65, 10_240, &host()).is_err());
        assert!(validate_limits(1024, 4096, 2, 64, &host()).is_err());
        assert!(validate_limits(1024, 4096, 2, MAX_DISK_LIMIT_MB + 1, &host()).is_err());
        // Zero means "no limit" for CPU and disk.
        assert!(validate_limits(1024, 4096, 0, 0, &host()).is_ok());
    }

    #[test]
    fn too_high_values_warn_but_still_save() {
        let warnings = validate_limits(1024, 65_536, 48, 2_000_000, &host()).unwrap();
        assert_eq!(warnings.len(), 6, "{warnings:?}");
        assert!(warnings.iter().any(|w| w.contains("65536 MB")));
        assert!(warnings.iter().any(|w| w.contains("80%")));
        assert!(warnings.iter().any(|w| w.contains("48 cores")));
        assert!(warnings.iter().any(|w| w.contains("8 cores")));
        assert!(warnings.iter().any(|w| w.contains("free disk")));
    }

    #[test]
    fn warning_threshold_starts_at_85_percent() {
        let limit_mb = 1000;
        let bytes_per_mb = 1024 * 1024;
        let at_84 = usage_percent(840 * bytes_per_mb, limit_mb).unwrap();
        let at_85 = usage_percent(850 * bytes_per_mb, limit_mb).unwrap();
        assert!(!is_warning_percent(Some(at_84)));
        assert!(is_warning_percent(Some(at_85)));
        assert!(!is_warning_percent(None));
        assert_eq!(usage_percent(100, 0), None);
        assert!(disk_near_limit(Some(850 * bytes_per_mb), limit_mb));
        assert!(!disk_near_limit(Some(849 * bytes_per_mb), limit_mb));
        assert!(!disk_near_limit(None, limit_mb));
        assert!(!disk_near_limit(Some(u64::MAX), 0));
    }
}
