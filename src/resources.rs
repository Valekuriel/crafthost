//! Real resource measurements for the selected server and the whole PC.
//!
//! Samples are taken on a worker thread. The UI only reads the newest sample
//! and never asks the operating system for a number inside a frame.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use crate::minecraft;

/// How often the worker tries to publish a new sample.
pub const REFRESH: Duration = Duration::from_secs(2);
/// A server folder can hold many region files, so its full size is cached.
const DISK_REFRESH: Duration = Duration::from_secs(30);

/// CPU and memory of one server's process tree, plus its folder size.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ServerUsage {
    pub cpu_percent: Option<f32>,
    pub ram_bytes: Option<u64>,
    pub disk_bytes: Option<u64>,
}

/// Real values for the whole PC. Used memory and total memory are both kept so
/// the panel can show a ratio without inventing a total.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SystemUsage {
    pub cpu_percent: Option<f32>,
    pub ram_used_bytes: Option<u64>,
    pub ram_total_bytes: Option<u64>,
    pub disk_free_bytes: Option<u64>,
}

/// One measurement sample. `server` is `None` when no server is running.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ResourceSample {
    pub server: Option<ServerUsage>,
    pub system: SystemUsage,
}

/// A compact, already-formatted view for the panel. Keeping formatting out of
/// the drawing code makes the "—" rule easy to test without a window.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResourceView {
    pub server_cpu: String,
    pub server_ram: String,
    pub server_disk: String,
    pub system_cpu: String,
    pub system_ram: String,
    pub system_free_disk: String,
}

impl ResourceView {
    pub fn from_sample(sample: Option<&ResourceSample>, server_running: bool) -> Self {
        let server = sample
            .and_then(|sample| sample.server.as_ref())
            .filter(|_| server_running);
        let system = sample.map(|sample| &sample.system);
        Self {
            server_cpu: format_percent(server.and_then(|server| server.cpu_percent)),
            server_ram: format_bytes(server.and_then(|server| server.ram_bytes)),
            server_disk: format_bytes(server.and_then(|server| server.disk_bytes)),
            system_cpu: format_percent(system.and_then(|system| system.cpu_percent)),
            system_ram: format_ram_pair(
                system.and_then(|system| system.ram_used_bytes),
                system.and_then(|system| system.ram_total_bytes),
            ),
            system_free_disk: format_bytes(system.and_then(|system| system.disk_free_bytes)),
        }
    }
}

fn format_percent(value: Option<f32>) -> String {
    match value.filter(|value| value.is_finite()) {
        Some(value) => format!("{:.1}%", value.clamp(0.0, 100.0)),
        None => "—".to_string(),
    }
}

fn format_bytes(value: Option<u64>) -> String {
    value
        .map(minecraft::human_bytes)
        .unwrap_or_else(|| "—".to_string())
}

fn format_ram_pair(used: Option<u64>, total: Option<u64>) -> String {
    let (Some(used), Some(total)) = (used, total) else {
        return "—".to_string();
    };
    if total == 0 {
        return "—".to_string();
    }
    let (scale, unit) = if total >= 1024 * 1024 * 1024 {
        (1024.0 * 1024.0 * 1024.0, "GB")
    } else if total >= 1024 * 1024 {
        (1024.0 * 1024.0, "MB")
    } else {
        (1024.0, "KB")
    };
    format!(
        "{:.1}/{:.0} {unit}",
        used as f64 / scale,
        total as f64 / scale
    )
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Watch {
    pid: Option<u32>,
    dir: Option<PathBuf>,
}

/// A non-blocking owner for the sampler. `watch` sends a target when the
/// selected server changes; `poll` drains the newest samples without waiting.
pub struct ResourceMonitor {
    sender: Sender<Watch>,
    receiver: Receiver<ResourceSample>,
    watched: Option<Watch>,
    last: Option<ResourceSample>,
    frozen: bool,
}

impl ResourceMonitor {
    pub fn new() -> Self {
        let (watch_tx, watch_rx) = mpsc::channel();
        let (sample_tx, sample_rx) = mpsc::channel();
        let _ = std::thread::Builder::new()
            .name("crafthost-resources".to_string())
            .spawn(move || worker(watch_rx, sample_tx));
        Self {
            sender: watch_tx,
            receiver: sample_rx,
            watched: None,
            last: None,
            frozen: false,
        }
    }

    /// A stable sample for headless layout snapshots. Production never calls
    /// this; it keeps real operating-system values out of image baselines.
    #[doc(hidden)]
    pub fn fixed_for_test(sample: ResourceSample) -> Self {
        let (sender, _) = mpsc::channel();
        let (_, receiver) = mpsc::channel::<ResourceSample>();
        Self {
            sender,
            receiver,
            watched: None,
            last: Some(sample),
            frozen: true,
        }
    }

    /// Set the server whose process tree and folder should be measured. `None`
    /// still measures the whole system.
    pub fn watch(&mut self, pid: Option<u32>, dir: Option<&Path>) {
        if self.frozen {
            return;
        }
        let next = Watch {
            pid,
            dir: dir.map(Path::to_path_buf),
        };
        if self.watched.as_ref() == Some(&next) {
            return;
        }
        if self.sender.send(next.clone()).is_ok() {
            self.watched = Some(next);
        }
    }

    /// Take every sample that is ready. This never waits for the worker.
    pub fn poll(&mut self) {
        if self.frozen {
            return;
        }
        while let Ok(sample) = self.receiver.try_recv() {
            self.last = Some(sample);
        }
    }

    pub fn last(&self) -> Option<&ResourceSample> {
        self.last.as_ref()
    }
}

impl Default for ResourceMonitor {
    fn default() -> Self {
        Self::new()
    }
}

fn worker(watch_rx: Receiver<Watch>, sample_tx: Sender<ResourceSample>) {
    let mut watch = Watch::default();
    let mut sampler = Sampler::default();
    let mut next = Instant::now();
    loop {
        let now = Instant::now();
        if now >= next {
            if sample_tx.send(sampler.sample(&watch)).is_err() {
                break;
            }
            next = now + REFRESH;
        }
        let wait = next.saturating_duration_since(Instant::now());
        match watch_rx.recv_timeout(wait) {
            Ok(next_watch) => {
                if next_watch != watch {
                    watch = next_watch;
                    sampler.reset_server();
                    next = Instant::now();
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
}

#[derive(Default)]
struct Sampler {
    previous_at: Option<Instant>,
    previous_process_ticks: Option<u64>,
    previous_system_ticks: Option<(u64, u64)>,
    disk: Option<(PathBuf, Option<u64>, Instant)>,
}

impl Sampler {
    fn reset_server(&mut self) {
        self.previous_at = None;
        self.previous_process_ticks = None;
        self.previous_system_ticks = None;
    }

    fn sample(&mut self, watch: &Watch) -> ResourceSample {
        let now = Instant::now();
        let elapsed = self
            .previous_at
            .map(|at| now.saturating_duration_since(at))
            .unwrap_or_default();

        let system_ticks = system_cpu_ticks();
        let system_cpu = match (self.previous_system_ticks, system_ticks) {
            (Some(previous), Some(current)) => system_percent(previous, current),
            _ => None,
        };
        self.previous_system_ticks = system_ticks;

        let process_usage = watch.pid.and_then(process_usage);
        let process_cpu = match (
            self.previous_process_ticks,
            process_usage.map(|usage| usage.0),
        ) {
            (Some(previous), Some(current)) if elapsed >= Duration::from_millis(100) => {
                process_percent(current.saturating_sub(previous), elapsed)
            }
            _ => None,
        };
        self.previous_process_ticks = process_usage.map(|usage| usage.0);
        self.previous_at = Some(now);

        let disk_bytes = if watch.pid.is_some() {
            watch
                .dir
                .as_deref()
                .and_then(|dir| self.disk_size(dir, now))
        } else {
            None
        };
        let system_ram = system_ram();
        let disk_free = system_free_disk(watch.dir.as_deref());

        ResourceSample {
            server: watch.pid.map(|_| ServerUsage {
                cpu_percent: process_cpu,
                ram_bytes: process_usage.map(|usage| usage.1),
                disk_bytes,
            }),
            system: SystemUsage {
                cpu_percent: system_cpu,
                ram_used_bytes: system_ram.map(|(used, _)| used),
                ram_total_bytes: system_ram.map(|(_, total)| total),
                disk_free_bytes: disk_free,
            },
        }
    }

    fn disk_size(&mut self, dir: &Path, now: Instant) -> Option<u64> {
        if let Some((cached_dir, bytes, at)) = &self.disk {
            if cached_dir == dir && at.elapsed() < DISK_REFRESH {
                return *bytes;
            }
        }
        let bytes = folder_size(dir);
        self.disk = Some((dir.to_path_buf(), bytes, now));
        bytes
    }
}

fn system_percent(previous: (u64, u64), current: (u64, u64)) -> Option<f32> {
    let total = current.0.saturating_sub(previous.0);
    let idle = current.1.saturating_sub(previous.1);
    if total == 0 {
        return None;
    }
    let busy = total.saturating_sub(idle);
    Some((busy as f64 / total as f64 * 100.0).clamp(0.0, 100.0) as f32)
}

fn process_percent(ticks: u64, elapsed: Duration) -> Option<f32> {
    let seconds = elapsed.as_secs_f64();
    if seconds <= 0.0 {
        return None;
    }
    let cores = std::thread::available_parallelism()
        .map(|cores| cores.get())
        .unwrap_or(1);
    // FILETIME counts 100 ns units. Normalise to the whole PC, like Task
    // Manager does, instead of reporting 800% on an eight-core machine.
    Some((ticks as f64 / 10_000_000.0 / seconds / cores as f64 * 100.0).clamp(0.0, 100.0) as f32)
}

fn folder_size(path: &Path) -> Option<u64> {
    let mut total = 0u64;
    let mut pending = vec![path.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).ok()? {
            let entry = entry.ok()?;
            let kind = entry.file_type().ok()?;
            if kind.is_symlink() {
                continue;
            }
            if kind.is_dir() {
                pending.push(entry.path());
            } else if kind.is_file() {
                total = total.saturating_add(entry.metadata().ok()?.len());
            }
        }
    }
    Some(total)
}

#[cfg(windows)]
fn system_cpu_ticks() -> Option<(u64, u64)> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::GetSystemTimes;

    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut idle = zero;
    let mut kernel = zero;
    let mut user = zero;
    unsafe {
        if GetSystemTimes(&mut idle, &mut kernel, &mut user) == 0 {
            return None;
        }
    }
    // Kernel time includes idle time, so total = kernel + user.
    Some((
        filetime(kernel).saturating_add(filetime(user)),
        filetime(idle),
    ))
}

#[cfg(not(windows))]
fn system_cpu_ticks() -> Option<(u64, u64)> {
    None
}

#[cfg(windows)]
fn filetime(time: windows_sys::Win32::Foundation::FILETIME) -> u64 {
    ((time.dwHighDateTime as u64) << 32) | time.dwLowDateTime as u64
}

#[cfg(windows)]
fn system_ram() -> Option<(u64, u64)> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

    let mut memory: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    memory.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    unsafe {
        if GlobalMemoryStatusEx(&mut memory) == 0 {
            return None;
        }
    }
    Some((
        memory.ullTotalPhys.saturating_sub(memory.ullAvailPhys),
        memory.ullTotalPhys,
    ))
}

#[cfg(not(windows))]
fn system_ram() -> Option<(u64, u64)> {
    None
}

#[cfg(windows)]
fn system_free_disk(dir: Option<&Path>) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let dir = dir
        .map(Path::to_path_buf)
        .or_else(dirs::data_dir)
        .or_else(|| std::env::current_dir().ok())?;
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut free = 0u64;
    let mut total = 0u64;
    let mut total_free = 0u64;
    unsafe {
        if GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, &mut total, &mut total_free) == 0 {
            return None;
        }
    }
    Some(free)
}

#[cfg(not(windows))]
fn system_free_disk(_dir: Option<&Path>) -> Option<u64> {
    None
}

#[cfg(windows)]
fn process_usage(pid: u32) -> Option<(u64, u64)> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    let mut ticks = 0u64;
    let mut ram = 0u64;
    let mut opened = false;
    for child in process_tree(pid) {
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, child);
            if handle.is_null() {
                continue;
            }
            let zero = windows_sys::Win32::Foundation::FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            };
            let mut creation = zero;
            let mut exit = zero;
            let mut kernel = zero;
            let mut user = zero;
            if GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) != 0 {
                ticks = ticks
                    .saturating_add(filetime(kernel))
                    .saturating_add(filetime(user));
                opened = true;
            }
            let mut memory: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
            memory.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
            if GetProcessMemoryInfo(
                handle,
                &mut memory,
                std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            ) != 0
            {
                ram = ram.saturating_add(memory.WorkingSetSize as u64);
            }
            CloseHandle(handle);
        }
    }
    opened.then_some((ticks, ram))
}

#[cfg(not(windows))]
fn process_usage(_pid: u32) -> Option<(u64, u64)> {
    None
}

#[cfg(windows)]
fn process_tree(root: u32) -> Vec<u32> {
    use std::collections::HashMap;

    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };

    let mut parents = HashMap::new();
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot != INVALID_HANDLE_VALUE {
            let mut entry: PROCESSENTRY32W = std::mem::zeroed();
            entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            if Process32FirstW(snapshot, &mut entry) != 0 {
                loop {
                    parents.insert(entry.th32ProcessID, entry.th32ParentProcessID);
                    if Process32NextW(snapshot, &mut entry) == 0 {
                        break;
                    }
                }
            }
            CloseHandle(snapshot);
        }
    }

    let mut tree = Vec::new();
    let mut pending = vec![root];
    while let Some(parent) = pending.pop() {
        if tree.contains(&parent) {
            continue;
        }
        tree.push(parent);
        for (&child, &child_parent) in &parents {
            if child_parent == parent && !tree.contains(&child) {
                pending.push(child);
            }
        }
    }
    tree
}

#[cfg(not(windows))]
fn process_tree(root: u32) -> Vec<u32> {
    vec![root]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn full_sample() -> ResourceSample {
        ResourceSample {
            server: Some(ServerUsage {
                cpu_percent: Some(12.5),
                ram_bytes: Some(1024 * 1024 * 1024),
                disk_bytes: Some(4 * 1024 * 1024 * 1024),
            }),
            system: SystemUsage {
                cpu_percent: Some(25.0),
                ram_used_bytes: Some(8 * 1024 * 1024 * 1024),
                ram_total_bytes: Some(16 * 1024 * 1024 * 1024),
                disk_free_bytes: Some(100 * 1024 * 1024 * 1024),
            },
        }
    }

    #[test]
    fn a_stopped_server_shows_dashes_and_keeps_real_system_numbers() {
        let sample = full_sample();
        let view = ResourceView::from_sample(Some(&sample), false);
        assert_eq!(view.server_cpu, "—");
        assert_eq!(view.server_ram, "—");
        assert_eq!(view.server_disk, "—");
        assert_eq!(view.system_cpu, "25.0%");
        assert_eq!(view.system_ram, "8.0/16 GB");
        assert_eq!(view.system_free_disk, "100.0 GB");
    }

    #[test]
    fn a_missing_sample_does_not_panic_and_shows_dashes() {
        let missing = ResourceView::from_sample(None, true);
        assert_eq!(missing.server_cpu, "—");
        assert_eq!(missing.server_ram, "—");
        assert_eq!(missing.server_disk, "—");
        assert_eq!(missing.system_cpu, "—");
        assert_eq!(missing.system_ram, "—");
        assert_eq!(missing.system_free_disk, "—");

        let empty = ResourceSample::default();
        let view = ResourceView::from_sample(Some(&empty), true);
        assert_eq!(view.server_cpu, "—");
        assert_eq!(view.system_cpu, "—");
    }

    #[test]
    fn formatting_never_invents_a_number() {
        assert_eq!(format_percent(None), "—");
        assert_eq!(format_percent(Some(f32::NAN)), "—");
        assert_eq!(format_percent(Some(12.34)), "12.3%");
        assert_eq!(format_percent(Some(120.0)), "100.0%");
        assert_eq!(format_bytes(None), "—");
        assert_eq!(format_bytes(Some(1536)), "1.5 KB");
        assert_eq!(format_ram_pair(None, Some(1024)), "—");
        assert_eq!(format_ram_pair(Some(0), Some(0)), "—");
    }

    #[test]
    fn server_folder_size_is_a_real_nested_file_sum() {
        let root = std::env::temp_dir().join(format!(
            "crafthost-resource-size-{}-{}",
            std::process::id(),
            Instant::now().elapsed().as_nanos()
        ));
        fs::create_dir_all(root.join("world/region")).unwrap();
        fs::write(root.join("world/level.dat"), [1u8; 3]).unwrap();
        fs::write(root.join("world/region/r.0.0.mca"), [2u8; 5]).unwrap();
        assert_eq!(folder_size(&root), Some(8));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_missing_folder_has_no_invented_size() {
        let root = std::env::temp_dir().join("crafthost-resource-size-does-not-exist");
        let _ = fs::remove_dir_all(&root);
        assert_eq!(folder_size(&root), None);
    }

    #[cfg(windows)]
    #[test]
    fn windows_reads_real_system_and_process_values() {
        let mut sampler = Sampler::default();
        let watch = Watch::default();
        let first = sampler.sample(&watch);
        assert!(first.system.ram_total_bytes.unwrap_or(0) > 0);
        assert!(first.system.ram_used_bytes.unwrap_or(0) > 0);
        assert!(first.system.disk_free_bytes.is_some());

        std::thread::sleep(Duration::from_millis(250));
        let second = sampler.sample(&watch);
        assert!(second.system.cpu_percent.is_some());

        let pid = std::process::id();
        let (_, ram) = process_usage(pid).expect("own process should be readable");
        assert!(ram > 0);
        assert!(process_tree(pid).contains(&pid));
    }
}
