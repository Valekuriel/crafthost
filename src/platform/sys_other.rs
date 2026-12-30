//! Conservative fallback for a platform without a native implementation.
//! Crafthost supports Windows and Linux; this keeps an unrelated target build
//! possible without inventing values or panicking.

use std::path::Path;

pub fn process_start_time(_pid: u32) -> Option<u64> {
    None
}

pub fn process_snapshot(_pid: u32) -> Option<(u64, bool)> {
    None
}

pub fn terminate_process(_pid: u32) -> bool {
    false
}

pub fn process_named_running(_name: &str) -> bool {
    false
}

pub fn system_cpu_ticks() -> Option<(u64, u64)> {
    None
}

pub fn system_ram() -> Option<(u64, u64)> {
    None
}

pub fn free_disk(_dir: &Path) -> Option<u64> {
    None
}

pub fn disk_space(_dir: &Path) -> Option<(u64, u64)> {
    None
}

pub fn process_usage(_pid: u32) -> Option<(u64, u64)> {
    None
}

pub fn cpu_ticks_per_second() -> f64 {
    10_000_000.0
}

pub fn install_shutdown_handler() -> bool {
    false
}
