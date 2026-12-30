//! Linux implementation of the platform boundary.
//!
//! Process identity and resource values come from `/proc`. No helper program,
//! command or elevated process is started.

use std::collections::HashMap;
use std::ffi::CString;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

pub fn process_start_time(pid: u32) -> Option<u64> {
    process_snapshot(pid).map(|(start, _)| start)
}

pub fn process_snapshot(pid: u32) -> Option<(u64, bool)> {
    let stat = proc_stat(pid)?;
    Some((stat.start_ticks, !matches!(stat.state, 'Z' | 'X')))
}

pub fn terminate_process(pid: u32) -> bool {
    // This is the force-stop operation, matching TerminateProcess on Windows.
    let result = unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
    result == 0
}

pub fn process_named_running(name: &str) -> bool {
    let Ok(entries) = fs::read_dir("/proc") else {
        return false;
    };
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        let exe_name = fs::read_link(format!("/proc/{pid}/exe"))
            .ok()
            .and_then(|path| path.file_name().map(|name| name.to_owned()));
        if exe_name
            .as_deref()
            .is_some_and(|exe| exe.eq_ignore_ascii_case(name))
        {
            return true;
        }
        if fs::read_to_string(format!("/proc/{pid}/comm"))
            .ok()
            .is_some_and(|comm| comm.trim().eq_ignore_ascii_case(name))
        {
            return true;
        }
    }
    false
}

pub fn system_cpu_ticks() -> Option<(u64, u64)> {
    let text = fs::read_to_string("/proc/stat").ok()?;
    let cpu = text.lines().find(|line| line.starts_with("cpu "))?;
    let values: Vec<u64> = cpu
        .split_whitespace()
        .skip(1)
        .filter_map(|value| value.parse().ok())
        .collect();
    if values.len() < 4 {
        return None;
    }
    let total: u64 = values.iter().copied().sum();
    let idle = values[3].saturating_add(values.get(4).copied().unwrap_or(0));
    Some((total, idle))
}

pub fn system_ram() -> Option<(u64, u64)> {
    let text = fs::read_to_string("/proc/meminfo").ok()?;
    let mut total_kb = None;
    let mut available_kb = None;
    let mut free_kb = None;
    let mut buffers_kb = 0u64;
    let mut cached_kb = 0u64;
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let Some(key) = parts.next() else {
            continue;
        };
        let value = parts.next().and_then(|value| value.parse::<u64>().ok());
        match key {
            "MemTotal:" => total_kb = value,
            "MemAvailable:" => available_kb = value,
            "MemFree:" => free_kb = value,
            "Buffers:" => buffers_kb = value.unwrap_or(0),
            "Cached:" => cached_kb = value.unwrap_or(0),
            _ => {}
        }
    }
    let total_kb = total_kb?;
    let available_kb = available_kb.or_else(|| {
        Some(
            free_kb?
                .saturating_add(buffers_kb)
                .saturating_add(cached_kb),
        )
    })?;
    Some((
        total_kb.saturating_sub(available_kb).saturating_mul(1024),
        total_kb.saturating_mul(1024),
    ))
}

pub fn free_disk(dir: &Path) -> Option<u64> {
    disk_space(dir).map(|(free, _)| free)
}

pub fn disk_space(dir: &Path) -> Option<(u64, u64)> {
    // XDG_DATA_HOME or ~/.local/share can be absent before the first run.
    // statvfs needs an existing path, so use the nearest existing parent.
    let mut existing = dir.to_path_buf();
    while !existing.exists() {
        if !existing.pop() {
            return None;
        }
    }
    let path = CString::new(existing.as_os_str().as_bytes()).ok()?;
    let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
    let result = unsafe { libc::statvfs(path.as_ptr(), &mut stats) };
    if result != 0 {
        return None;
    }
    let free = stats.f_bavail.saturating_mul(stats.f_frsize);
    let total = stats.f_blocks.saturating_mul(stats.f_frsize);
    (total > 0).then_some((free, total))
}

pub fn process_usage(pid: u32) -> Option<(u64, u64)> {
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    if let Ok(entries) = fs::read_dir("/proc") {
        for entry in entries.flatten() {
            let Some(child) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<u32>().ok())
            else {
                continue;
            };
            if let Some(stat) = proc_stat(child) {
                children.entry(stat.parent).or_default().push(child);
            }
        }
    }

    let mut tree = Vec::new();
    let mut pending = vec![pid];
    while let Some(current) = pending.pop() {
        if tree.contains(&current) {
            continue;
        }
        tree.push(current);
        if let Some(next) = children.get(&current) {
            pending.extend(next);
        }
    }

    let mut ticks = 0u64;
    let mut ram = 0u64;
    let mut opened = false;
    for current in tree {
        if let Some(stat) = proc_stat(current) {
            ticks = ticks.saturating_add(stat.ticks);
            opened = true;
        }
        if let Ok(status) = fs::read_to_string(format!("/proc/{current}/status")) {
            if let Some(rss) = status.lines().find_map(|line| {
                line.strip_prefix("VmRSS:")
                    .and_then(|rest| rest.split_whitespace().next())
                    .and_then(|value| value.parse::<u64>().ok())
            }) {
                ram = ram.saturating_add(rss.saturating_mul(1024));
            }
        }
    }
    opened.then_some((ticks, ram))
}

struct ProcStat {
    state: char,
    parent: u32,
    ticks: u64,
    start_ticks: u64,
}

fn proc_stat(pid: u32) -> Option<ProcStat> {
    let text = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The command name is in parentheses and may contain spaces or `)`. The
    // last `) ` is the boundary before the fixed numeric fields.
    let (_, rest) = text.rsplit_once(") ")?;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    // rest starts at field 3 (state). Index 19 is field 22 (starttime).
    let state = fields.first()?.chars().next()?;
    let parent = fields.get(1)?.parse().ok()?;
    let user_ticks: u64 = fields.get(11)?.parse().ok()?;
    let system_ticks: u64 = fields.get(12)?.parse().ok()?;
    let start_ticks = fields.get(19)?.parse().ok()?;
    Some(ProcStat {
        state,
        parent,
        ticks: user_ticks.saturating_add(system_ticks),
        start_ticks,
    })
}

/// Linux `/proc` CPU values use `USER_HZ`, normally 100 ticks per second.
pub fn cpu_ticks_per_second() -> f64 {
    let value = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if value > 0 {
        value as f64
    } else {
        100.0
    }
}

extern "C" fn handle_shutdown_signal(_signal: libc::c_int) {
    crate::platform::request_shutdown();
}

pub fn install_shutdown_handler() -> bool {
    unsafe {
        let handler = handle_shutdown_signal as *const () as libc::sighandler_t;
        libc::signal(libc::SIGINT, handler);
        libc::signal(libc::SIGTERM, handler);
    }
    true
}
