//! Background samples for the Dashboard tab.
//!
//! Each server gets two small worker threads: one for CPU and RAM of its
//! process tree, and one for the folder size. No worker ever runs inside the
//! input or draw path. A worker that stops answering is treated as stale, and
//! the row shows `n/a` instead of an old or invented number.
//!
//! Peaks live in [`ServerPeaks`] in memory. They are never written to disk.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

/// A sample is published at most once a second.
pub const SAMPLE_INTERVAL: Duration = Duration::from_secs(1);
/// CPU and RAM older than this are not shown. The worker may be stuck, so the
/// row says `n/a` instead of keeping a stale number.
pub const STALE_AFTER: Duration = Duration::from_millis(3_000);
/// The folder is measured at most every 30 seconds. A value older than this
/// is not shown.
pub const DISK_REFRESH: Duration = Duration::from_secs(30);
pub const DISK_STALE_AFTER: Duration = Duration::from_secs(40);

/// One server whose resources should be sampled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DashboardTarget {
    pub id: String,
    pub pid: Option<u32>,
    pub dir: PathBuf,
    pub memory_limit_mb: u32,
}

/// One reading of a server. `at` is the moment the value was measured.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DashboardReading {
    pub id: String,
    pub cpu_percent: Option<f32>,
    pub ram_bytes: Option<u64>,
    pub disk_bytes: Option<u64>,
    pub at: Option<Instant>,
}

/// The values the Dashboard draws for one server. `None` means the value is
/// unknown, late or not measured yet; the row shows `n/a`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DashboardView {
    pub cpu: Option<f32>,
    pub ram_bytes: Option<u64>,
    pub disk_bytes: Option<u64>,
}

/// Highest CPU or RAM since the app started, with the local time it happened.
#[derive(Clone, Debug, PartialEq)]
pub struct Peak {
    pub value: f64,
    pub at: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ServerPeaks {
    pub cpu: Option<Peak>,
    pub ram: Option<Peak>,
}

impl ServerPeaks {
    /// Keep the highest value. Equal values keep the earlier time, so the peak
    /// time does not move on every equal sample.
    pub fn observe(&mut self, cpu: Option<f32>, ram: Option<u64>, at: &str) {
        if let Some(cpu) = cpu.filter(|value| value.is_finite()) {
            let value = f64::from(cpu);
            if self.cpu.as_ref().is_none_or(|peak| value > peak.value) {
                self.cpu = Some(Peak {
                    value,
                    at: at.to_string(),
                });
            }
        }
        if let Some(ram) = ram {
            let value = ram as f64;
            if self.ram.as_ref().is_none_or(|peak| value > peak.value) {
                self.ram = Some(Peak {
                    value,
                    at: at.to_string(),
                });
            }
        }
    }
}

/// The already-formatted row. Formatting lives here, so the draw code only
/// paints and the rules can be tested without a window.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DashboardRow {
    pub status: String,
    pub running: bool,
    pub cpu: String,
    pub cpu_peak: String,
    pub ram: String,
    pub ram_peak: String,
    pub disk: String,
    pub ram_warning: bool,
    pub disk_warning: bool,
    pub disk_note: String,
}

pub fn dashboard_row(
    status: &str,
    running: bool,
    view: &DashboardView,
    memory_limit_mb: u32,
    disk_limit_mb: u64,
    peaks: &ServerPeaks,
) -> DashboardRow {
    let cpu = if !running {
        "-".to_string()
    } else {
        match view.cpu {
            Some(value) => format!("{:.1}%", value.clamp(0.0, 100.0)),
            None => "n/a".to_string(),
        }
    };
    let cpu_peak = match &peaks.cpu {
        Some(peak) => format!("{:.1}% at {}", peak.value, peak.at),
        None => "-".to_string(),
    };
    let ram = if !running {
        "-".to_string()
    } else {
        match view.ram_bytes {
            Some(bytes) => format_ram(bytes, memory_limit_mb),
            None => "n/a".to_string(),
        }
    };
    let ram_peak = match &peaks.ram {
        Some(peak) => format!(
            "{} at {}",
            format_ram(peak.value.max(0.0) as u64, memory_limit_mb),
            peak.at
        ),
        None => "-".to_string(),
    };
    let ram_warning = running
        && view
            .ram_bytes
            .and_then(|bytes| crate::limits::usage_percent(bytes, u64::from(memory_limit_mb)))
            .is_some_and(|percent| crate::limits::is_warning_percent(Some(percent)));
    let (disk, disk_warning) = match view.disk_bytes {
        Some(bytes) => {
            let percent = crate::limits::usage_percent(bytes, disk_limit_mb);
            let mut text = format_disk(bytes);
            if let Some(percent) = percent {
                text.push_str(&format!(" ({percent:.0}% of limit)"));
            }
            (text, crate::limits::is_warning_percent(percent))
        }
        None => ("n/a".to_string(), false),
    };
    let disk_note = if disk_warning {
        "Close to disk limit".to_string()
    } else {
        String::new()
    };
    DashboardRow {
        status: status.to_string(),
        running,
        cpu,
        cpu_peak,
        ram,
        ram_peak,
        disk,
        ram_warning,
        disk_warning,
        disk_note,
    }
}

/// Local time for a peak. The peak keeps the label of the sample that set it.
pub fn clock_label() -> String {
    chrono::Local::now().format("%H:%M:%S").to_string()
}

fn format_ram(bytes: u64, memory_limit_mb: u32) -> String {
    let mb = bytes / (1024 * 1024);
    let limit = u64::from(memory_limit_mb) * 1024 * 1024;
    if limit == 0 {
        return format!("{mb} MB");
    }
    let percent = (bytes as f64 / limit as f64 * 100.0).max(0.0);
    format!("{mb} MB ({percent:.0}%)")
}

fn format_disk(bytes: u64) -> String {
    let mb = bytes as f64 / (1024.0 * 1024.0);
    let gb = bytes as f64 / (1024.0 * 1024.0 * 1024.0);
    format!("{mb:.0} MB ({gb:.2} GB)")
}

/// A non-blocking owner for the dashboard workers.
pub struct DashboardMonitor {
    sender: Sender<Vec<DashboardTarget>>,
    receiver: Receiver<Update>,
    targets: Vec<DashboardTarget>,
    readings: HashMap<String, Reading>,
    updates: Vec<(String, Option<f32>, Option<u64>)>,
    frozen: bool,
}

#[derive(Default)]
struct Reading {
    cpu: Option<f32>,
    cpu_at: Option<Instant>,
    ram: Option<u64>,
    ram_at: Option<Instant>,
    disk: Option<u64>,
    disk_at: Option<Instant>,
}

enum Update {
    Stats {
        id: String,
        cpu: Option<f32>,
        ram: Option<u64>,
        at: Instant,
    },
    Disk {
        id: String,
        bytes: Option<u64>,
        at: Instant,
    },
}

impl DashboardMonitor {
    pub fn new() -> Self {
        let (target_tx, target_rx) = mpsc::channel();
        let (update_tx, update_rx) = mpsc::channel();
        let _ = thread::Builder::new()
            .name("crafthost-dashboard".to_string())
            .spawn(move || manager(target_rx, update_tx));
        Self {
            sender: target_tx,
            receiver: update_rx,
            targets: Vec::new(),
            readings: HashMap::new(),
            updates: Vec::new(),
            frozen: false,
        }
    }

    /// A stable monitor for headless layout snapshots. It starts no worker.
    #[doc(hidden)]
    pub fn fixed_for_test(readings: Vec<DashboardReading>) -> Self {
        let (sender, _) = mpsc::channel();
        let (_, receiver) = mpsc::channel();
        let mut map = HashMap::new();
        for reading in readings {
            map.insert(
                reading.id.clone(),
                Reading {
                    cpu: reading.cpu_percent,
                    cpu_at: reading.at,
                    ram: reading.ram_bytes,
                    ram_at: reading.at,
                    disk: reading.disk_bytes,
                    disk_at: reading.at,
                },
            );
        }
        Self {
            sender,
            receiver,
            targets: Vec::new(),
            readings: map,
            updates: Vec::new(),
            frozen: true,
        }
    }

    /// Ask for a new set of servers. A new worker starts only when a server,
    /// its process or its folder changed.
    pub fn watch(&mut self, targets: Vec<DashboardTarget>) {
        if self.frozen || self.targets == targets {
            return;
        }
        if self.sender.send(targets.clone()).is_ok() {
            self.targets = targets;
        }
    }

    /// Read every finished sample. This never waits for a worker.
    pub fn poll(&mut self) {
        if self.frozen {
            return;
        }
        while let Ok(update) = self.receiver.try_recv() {
            match update {
                Update::Stats { id, cpu, ram, at } => {
                    let reading = self.readings.entry(id.clone()).or_default();
                    if cpu.is_some() {
                        reading.cpu = cpu;
                        reading.cpu_at = Some(at);
                    }
                    if ram.is_some() {
                        reading.ram = ram;
                        reading.ram_at = Some(at);
                    }
                    self.updates.push((id, cpu, ram));
                }
                Update::Disk { id, bytes, at } => {
                    let reading = self.readings.entry(id).or_default();
                    reading.disk = bytes;
                    reading.disk_at = Some(at);
                }
            }
        }
    }

    /// New CPU/RAM values since the last call, for peak tracking.
    pub fn take_updates(&mut self) -> Vec<(String, Option<f32>, Option<u64>)> {
        std::mem::take(&mut self.updates)
    }

    /// The values the Dashboard may show now. A late worker yields `None`.
    pub fn view(&self, id: &str, running: bool) -> DashboardView {
        self.view_at(id, running, Instant::now())
    }

    #[doc(hidden)]
    pub fn view_at(&self, id: &str, running: bool, now: Instant) -> DashboardView {
        let Some(reading) = self.readings.get(id) else {
            return DashboardView::default();
        };
        let fresh = |at: Option<Instant>, limit: Duration| {
            at.is_some_and(|at| now.saturating_duration_since(at) <= limit)
        };
        DashboardView {
            cpu: reading
                .cpu
                .filter(|_| running && fresh(reading.cpu_at, STALE_AFTER)),
            ram_bytes: reading
                .ram
                .filter(|_| running && fresh(reading.ram_at, STALE_AFTER)),
            disk_bytes: reading
                .disk
                .filter(|_| fresh(reading.disk_at, DISK_STALE_AFTER)),
        }
    }
}

impl Default for DashboardMonitor {
    fn default() -> Self {
        Self::new()
    }
}

struct WorkerSet {
    target: DashboardTarget,
    stops: Vec<Arc<AtomicBool>>,
}

/// The manager owns one pair of workers for each server and stops them when a
/// server is removed or its process changes.
fn manager(targets: Receiver<Vec<DashboardTarget>>, output: Sender<Update>) {
    let mut workers: HashMap<String, WorkerSet> = HashMap::new();
    loop {
        match targets.recv_timeout(Duration::from_millis(250)) {
            Ok(next) => {
                let mut wanted = HashSet::new();
                for target in next {
                    wanted.insert(target.id.clone());
                    if workers
                        .get(&target.id)
                        .is_some_and(|worker| worker.target == target)
                    {
                        continue;
                    }
                    if let Some(old) = workers.remove(&target.id) {
                        for stop in old.stops {
                            stop.store(true, Ordering::SeqCst);
                        }
                    }
                    let stats_stop = Arc::new(AtomicBool::new(false));
                    let disk_stop = Arc::new(AtomicBool::new(false));
                    spawn_stats(target.clone(), stats_stop.clone(), output.clone());
                    spawn_disk(target.clone(), disk_stop.clone(), output.clone());
                    workers.insert(
                        target.id.clone(),
                        WorkerSet {
                            target,
                            stops: vec![stats_stop, disk_stop],
                        },
                    );
                }
                workers.retain(|id, worker| {
                    if wanted.contains(id) {
                        return true;
                    }
                    for stop in &worker.stops {
                        stop.store(true, Ordering::SeqCst);
                    }
                    false
                });
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    for worker in workers.into_values() {
        for stop in worker.stops {
            stop.store(true, Ordering::SeqCst);
        }
    }
}

fn spawn_stats(target: DashboardTarget, stop: Arc<AtomicBool>, output: Sender<Update>) {
    let _ = thread::Builder::new()
        .name(format!("crafthost-dash-{}", target.id))
        .spawn(move || {
            let cores = thread::available_parallelism()
                .map(|cores| cores.get())
                .unwrap_or(1);
            let mut previous: Option<(Instant, u64)> = None;
            loop {
                let at = Instant::now();
                let mut cpu = None;
                let mut ram = None;
                if let Some(pid) = target.pid {
                    if let Some((ticks, bytes)) = crate::platform::resources::process_usage(pid) {
                        ram = Some(bytes);
                        if let Some((last_at, last_ticks)) = previous {
                            cpu = process_percent(
                                ticks.saturating_sub(last_ticks),
                                at.saturating_duration_since(last_at),
                                cores,
                            );
                        }
                        previous = Some((at, ticks));
                    } else {
                        previous = None;
                    }
                } else {
                    previous = None;
                }
                if output
                    .send(Update::Stats {
                        id: target.id.clone(),
                        cpu,
                        ram,
                        at,
                    })
                    .is_err()
                {
                    return;
                }
                if stop.load(Ordering::SeqCst) || sleep_until(at, &stop).is_err() {
                    return;
                }
            }
        });
}

fn spawn_disk(target: DashboardTarget, stop: Arc<AtomicBool>, output: Sender<Update>) {
    let _ = thread::Builder::new()
        .name(format!("crafthost-dash-disk-{}", target.id))
        .spawn(move || {
            let mut cache = DiskCache::default();
            loop {
                let at = Instant::now();
                let bytes = cache.bytes(&target.dir, at);
                if output
                    .send(Update::Disk {
                        id: target.id.clone(),
                        bytes,
                        at,
                    })
                    .is_err()
                {
                    return;
                }
                if stop.load(Ordering::SeqCst) || sleep_until(at, &stop).is_err() {
                    return;
                }
            }
        });
}

/// Sleep until one second after `started`, in short steps so Stop is quick.
fn sleep_until(started: Instant, stop: &AtomicBool) -> Result<(), ()> {
    let mut left = SAMPLE_INTERVAL.saturating_sub(started.elapsed());
    while left > Duration::ZERO {
        if stop.load(Ordering::SeqCst) {
            return Err(());
        }
        let step = left.min(Duration::from_millis(100));
        thread::sleep(step);
        left = left.saturating_sub(step);
    }
    if stop.load(Ordering::SeqCst) {
        Err(())
    } else {
        Ok(())
    }
}

fn process_percent(ticks: u64, elapsed: Duration, cores: usize) -> Option<f32> {
    let seconds = elapsed.as_secs_f64();
    if seconds <= 0.0 || cores == 0 {
        return None;
    }
    Some(
        (ticks as f64 / crate::platform::resources::cpu_ticks_per_second() / seconds / cores as f64
            * 100.0)
            .clamp(0.0, 100.0) as f32,
    )
}

#[derive(Default)]
struct DiskCache {
    state: Option<(PathBuf, Option<u64>, Instant)>,
    measures: u32,
}

impl DiskCache {
    /// The folder is measured at most once every 30 seconds. A busy log file
    /// cannot make the walk run per second or in the draw path.
    fn bytes(&mut self, dir: &Path, now: Instant) -> Option<u64> {
        if let Some((cached_dir, bytes, at)) = &self.state {
            if cached_dir == dir && now.saturating_duration_since(*at) < DISK_REFRESH {
                return *bytes;
            }
        }
        let bytes = folder_size(dir);
        self.measures = self.measures.saturating_add(1);
        self.state = Some((dir.to_path_buf(), bytes, now));
        bytes
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn peaks() -> ServerPeaks {
        ServerPeaks::default()
    }

    #[test]
    fn one_sample_per_second_or_slower() {
        assert!(SAMPLE_INTERVAL <= Duration::from_secs(1));
        assert!(SAMPLE_INTERVAL > Duration::ZERO);
    }

    #[test]
    fn a_late_sample_shows_na_instead_of_the_old_number() {
        let at = Instant::now();
        let monitor = DashboardMonitor::fixed_for_test(vec![DashboardReading {
            id: "server".to_string(),
            cpu_percent: Some(12.5),
            ram_bytes: Some(768 * 1024 * 1024),
            disk_bytes: Some(4 * 1024 * 1024 * 1024),
            at: Some(at),
        }]);
        let fresh = monitor.view_at("server", true, at + Duration::from_secs(1));
        assert_eq!(fresh.cpu, Some(12.5));
        assert_eq!(fresh.disk_bytes, Some(4 * 1024 * 1024 * 1024));

        let late = monitor.view_at("server", true, at + STALE_AFTER + Duration::from_secs(1));
        assert_eq!(late.cpu, None, "a hung CPU sample must not stay visible");
        assert_eq!(late.ram_bytes, None);
        assert_eq!(
            late.disk_bytes,
            Some(4 * 1024 * 1024 * 1024),
            "disk has its own, longer window"
        );

        let missing = monitor.view_at("unknown", true, at);
        assert_eq!(missing, DashboardView::default(), "no reading means n/a");
    }

    #[test]
    fn the_first_cpu_sample_is_na_until_there_are_two() {
        let at = Instant::now();
        let monitor = DashboardMonitor::fixed_for_test(vec![DashboardReading {
            id: "server".to_string(),
            cpu_percent: None,
            ram_bytes: Some(512 * 1024 * 1024),
            disk_bytes: None,
            at: Some(at),
        }]);
        let row = dashboard_row(
            "Online",
            true,
            &monitor.view_at("server", true, at),
            2048,
            0,
            &peaks(),
        );
        assert_eq!(row.cpu, "n/a");
        assert_eq!(row.ram, "512 MB (25%)");
        assert!(!row.ram_warning);
        assert_eq!(row.disk, "n/a");
    }

    #[test]
    fn a_stopped_server_shows_dashes_and_keeps_its_disk_and_peak() {
        let mut peaks = ServerPeaks::default();
        peaks.observe(Some(40.0), Some(2 * 1024 * 1024 * 1024), "14:03:11");
        let at = Instant::now();
        let monitor = DashboardMonitor::fixed_for_test(vec![DashboardReading {
            id: "server".to_string(),
            cpu_percent: Some(5.0),
            ram_bytes: Some(100 * 1024 * 1024),
            disk_bytes: Some(3 * 1024 * 1024 * 1024),
            at: Some(at),
        }]);
        let row = dashboard_row(
            "Offline",
            false,
            &monitor.view_at("server", false, at),
            4096,
            0,
            &peaks,
        );
        assert_eq!(row.cpu, "-");
        assert_eq!(row.ram, "-");
        assert_eq!(row.disk, "3072 MB (3.00 GB)");
        assert!(!row.disk_warning);
        assert_eq!(row.cpu_peak, "40.0% at 14:03:11");
        assert_eq!(row.ram_peak, "2048 MB (50%) at 14:03:11");
    }

    #[test]
    fn usage_at_or_above_85_percent_sets_the_warning_state_and_disk_hint() {
        let at = Instant::now();
        let monitor = DashboardMonitor::fixed_for_test(vec![DashboardReading {
            id: "server".to_string(),
            cpu_percent: Some(10.0),
            ram_bytes: Some(900 * 1024 * 1024),
            disk_bytes: Some(90 * 1024 * 1024),
            at: Some(at),
        }]);
        let view = monitor.view_at("server", true, at);
        let warned = dashboard_row("Online", true, &view, 1024, 100, &peaks());
        assert_eq!(warned.ram, "900 MB (88%)");
        assert!(warned.ram_warning);
        assert_eq!(warned.disk, "90 MB (0.09 GB) (90% of limit)");
        assert!(warned.disk_warning);
        assert_eq!(warned.disk_note, "Close to disk limit");

        let below = dashboard_row("Online", true, &view, 1024, 1000, &peaks());
        assert!(below.ram_warning, "RAM is still at 88%");
        assert!(!below.disk_warning, "90 MB of 1000 MB is only 9%");
        assert!(below.disk_note.is_empty());
    }

    #[test]
    fn peaks_keep_the_highest_value_and_the_time_it_happened() {
        let mut peaks = ServerPeaks::default();
        peaks.observe(Some(12.0), Some(500), "10:00:01");
        peaks.observe(Some(35.5), Some(900), "10:00:02");
        peaks.observe(Some(20.0), Some(100), "10:00:03");
        assert_eq!(
            peaks.cpu,
            Some(Peak {
                value: 35.5,
                at: "10:00:02".to_string()
            })
        );
        assert_eq!(
            peaks.ram,
            Some(Peak {
                value: 900.0,
                at: "10:00:02".to_string()
            })
        );
        peaks.observe(Some(f32::NAN), None, "10:00:04");
        assert_eq!(peaks.cpu.as_ref().map(|peak| peak.value), Some(35.5));
    }

    #[test]
    fn disk_size_is_measured_at_most_every_thirty_seconds() {
        let root = std::env::temp_dir().join(format!(
            "crafthost-dashboard-disk-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&root).unwrap();
        let start = Instant::now();
        let mut cache = DiskCache::default();
        assert_eq!(cache.bytes(&root, start), Some(0));
        assert_eq!(cache.measures, 1);

        // A changed folder inside the window still uses the cached value. The
        // walk never runs more than once every 30 seconds.
        fs::write(root.join("a.bin"), [1u8; 7]).unwrap();
        let second = cache.bytes(&root, start + Duration::from_secs(1));
        assert_eq!(cache.measures, 1, "a change must not start an early walk");
        assert_eq!(second, Some(0));
        let third = cache.bytes(&root, start + Duration::from_secs(29));
        assert_eq!(cache.measures, 1, "still inside the 30 s window");
        assert_eq!(third, Some(0));

        // After 30 seconds it is measured again, even when nothing changed.
        let fourth = cache.bytes(&root, start + DISK_REFRESH);
        assert_eq!(cache.measures, 2);
        assert_eq!(fourth, Some(7));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn units_are_megabytes_and_gigabytes() {
        assert_eq!(format_disk(4 * 1024 * 1024 * 1024), "4096 MB (4.00 GB)");
        assert_eq!(format_disk(1024 * 1024), "1 MB (0.00 GB)");
        assert_eq!(format_ram(1024 * 1024 * 1024, 4096), "1024 MB (25%)");
        assert_eq!(format_ram(100 * 1024 * 1024, 0), "100 MB");
    }

    #[test]
    fn an_empty_folder_is_zero_not_na() {
        let root =
            std::env::temp_dir().join(format!("crafthost-dashboard-empty-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        assert_eq!(folder_size(&root), Some(0));
        let _ = fs::remove_dir_all(&root);
    }
}
