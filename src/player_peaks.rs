//! Player peaks with date and time, kept per time window.
//!
//! Gated by the signed feature flag `player_peaks_history`. The log is kept in
//! the app data folder. Each server has one all-time high and a compact list of
//! window highs: 15-minute windows for the last 24 hours, then daily windows
//! for the last 30 days. Older windows are merged or dropped, so the file stays
//! bounded while the all-time high keeps its timestamp.
//!
//! Timestamps are stored as Unix seconds in UTC. They are formatted in the
//! user's local time and time zone only for display, for example
//! `12 / Sa 27.12. 20:14`.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{Datelike, Local, NaiveDateTime, TimeZone, Timelike, Utc, Weekday};
use serde::{Deserialize, Serialize};

pub const FILE: &str = "player-peaks.json";
/// Recent history resolution. Every 15 minutes gets one window with its high
/// player count and the moment of that high.
pub const RECENT_WINDOW_SECS: i64 = 15 * 60;
/// Recent windows cover the last 24 hours: 96 windows at most.
pub const RECENT_HORIZON_SECS: i64 = 24 * 60 * 60;
/// Older windows are merged into one window per UTC day.
pub const DAILY_WINDOW_SECS: i64 = 24 * 60 * 60;
/// Daily windows cover the last 30 days: 30 windows at most.
pub const DAILY_RETENTION_SECS: i64 = 30 * 24 * 60 * 60;
/// Hard bound for one server: recent windows plus daily windows plus one slot
/// of safety for an unaligned boundary. The all-time best sits outside it.
pub const MAX_WINDOWS: usize = (RECENT_HORIZON_SECS / RECENT_WINDOW_SECS) as usize
    + (DAILY_RETENTION_SECS / DAILY_WINDOW_SECS) as usize
    + 2;

/// A player count and the moment it was observed, in Unix seconds (UTC).
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct PlayerPeak {
    pub players: u32,
    pub at: i64,
}

/// The highest player count inside one time window and when it happened.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct PeakWindow {
    pub players: u32,
    /// Unix seconds (UTC) of the sample that set this window's high.
    pub at: i64,
    /// Start of the window in Unix seconds (UTC).
    pub start: i64,
    /// Window length in seconds: `RECENT_WINDOW_SECS` or `DAILY_WINDOW_SECS`.
    pub secs: i64,
}

/// All stored player peaks for one server. `best` is the all-time high and is
/// never removed by window compaction. `windows` is sorted newest first.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct PlayerLog {
    pub best: Option<PlayerPeak>,
    pub windows: Vec<PeakWindow>,
}

impl PlayerLog {
    pub fn is_empty(&self) -> bool {
        self.best.is_none() && self.windows.is_empty()
    }
}

/// Unix seconds (UTC) for the current moment.
pub fn now_unix() -> i64 {
    Utc::now().timestamp()
}

/// The local date and time label used everywhere a player peak is shown.
pub fn format_local_timestamp(seconds: i64) -> String {
    let Some(local) = Local.timestamp_opt(seconds, 0).single() else {
        return seconds.to_string();
    };
    format!(
        "{} {:02}.{:02}. {:02}:{:02}",
        weekday_short(local.weekday()),
        local.day(),
        local.month(),
        local.hour(),
        local.minute()
    )
}

/// The readable peak label: count, local weekday, date and local time.
/// For example `12 / Sa 27.12. 20:14`.
pub fn format_peak(players: u32, at_unix: i64) -> String {
    format!("{players} / {}", format_local_timestamp(at_unix))
}

/// Formats a peak whose moment was stored as a local wall-clock string, as the
/// in-memory Dashboard peaks do. Accepts `YYYY-MM-DD HH:MM[:SS]` and old
/// `HH:MM:SS` labels. Falls back to the raw label when parsing fails.
pub fn format_peak_at(players: u32, at: &str) -> String {
    if let Some(seconds) = parse_local_label(at) {
        return format_peak(players, seconds);
    }
    format!("{players} / {at}")
}

fn weekday_short(day: Weekday) -> &'static str {
    match day {
        Weekday::Mon => "Mo",
        Weekday::Tue => "Di",
        Weekday::Wed => "Mi",
        Weekday::Thu => "Do",
        Weekday::Fri => "Fr",
        Weekday::Sat => "Sa",
        Weekday::Sun => "So",
    }
}

/// Parses a local wall-clock label into Unix seconds. Old files stored
/// `YYYY-MM-DD HH:MM` in local time; the new format stores Unix seconds.
fn parse_local_label(text: &str) -> Option<i64> {
    let text = text.trim();
    for format in ["%Y-%m-%d %H:%M:%S", "%Y-%m-%d %H:%M"] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(text, format) {
            if let Some(local) = Local.from_local_datetime(&naive).single() {
                return Some(local.timestamp());
            }
        }
    }
    None
}

fn path(dir: &Path) -> PathBuf {
    dir.join(FILE)
}

fn aligned(seconds: i64, size: i64) -> i64 {
    seconds.div_euclid(size) * size
}

fn merge_into(windows: &mut HashMap<(i64, i64), PeakWindow>, candidate: PeakWindow) {
    if candidate.players == 0 || candidate.at <= 0 || candidate.secs <= 0 {
        return;
    }
    let secs = if candidate.secs <= RECENT_WINDOW_SECS {
        RECENT_WINDOW_SECS
    } else {
        DAILY_WINDOW_SECS
    };
    let start = aligned(candidate.start, secs);
    let candidate = PeakWindow {
        players: candidate.players,
        at: candidate.at,
        start,
        secs,
    };
    match windows.entry((secs, start)) {
        std::collections::hash_map::Entry::Vacant(slot) => {
            slot.insert(candidate);
        }
        std::collections::hash_map::Entry::Occupied(mut slot) => {
            let existing = slot.get_mut();
            // Keep the higher count. Equal counts keep the earlier sample so
            // the peak moment does not drift with later equal readings.
            if candidate.players > existing.players
                || (candidate.players == existing.players && candidate.at < existing.at)
            {
                *existing = candidate;
            }
        }
    }
}

fn update_best(log: &mut PlayerLog, candidate: PlayerPeak) {
    if candidate.players == 0 || candidate.at <= 0 {
        return;
    }
    let replace = match &log.best {
        None => true,
        Some(best) => {
            candidate.players > best.players
                || (candidate.players == best.players && candidate.at < best.at)
        }
    };
    if replace {
        log.best = Some(candidate);
    }
}

fn normalize(log: &mut PlayerLog) -> bool {
    let before = log.clone();
    let mut merged: HashMap<(i64, i64), PeakWindow> = HashMap::new();
    for window in std::mem::take(&mut log.windows) {
        merge_into(&mut merged, window);
    }
    let mut windows: Vec<PeakWindow> = merged.into_values().collect();
    windows.sort_by(|a, b| {
        b.start
            .cmp(&a.start)
            .then_with(|| b.secs.cmp(&a.secs))
            .then_with(|| a.at.cmp(&b.at))
    });
    windows.truncate(MAX_WINDOWS);

    let mut best = log
        .best
        .clone()
        .filter(|best| best.players > 0 && best.at > 0);
    for window in &windows {
        let candidate = PlayerPeak {
            players: window.players,
            at: window.at,
        };
        if best.as_ref().is_none_or(|current| {
            candidate.players > current.players
                || (candidate.players == current.players && candidate.at < current.at)
        }) {
            best = Some(candidate);
        }
    }
    log.best = best;
    log.windows = windows;
    log != &before
}

/// Compacts windows relative to `now`: recent windows older than 24 hours are
/// merged into their UTC day, and daily windows older than 30 days are dropped.
/// The all-time high stays.
fn compact(log: &mut PlayerLog, now: i64) {
    let recent_cutoff = now - RECENT_HORIZON_SECS;
    let daily_cutoff = aligned(now - DAILY_RETENTION_SECS, DAILY_WINDOW_SECS);
    let mut merged: HashMap<(i64, i64), PeakWindow> = HashMap::new();
    for window in std::mem::take(&mut log.windows) {
        if window.players == 0 || window.at <= 0 {
            continue;
        }
        if window.secs <= RECENT_WINDOW_SECS {
            if window.start < recent_cutoff {
                let day_start = aligned(window.start, DAILY_WINDOW_SECS);
                merge_into(
                    &mut merged,
                    PeakWindow {
                        players: window.players,
                        at: window.at,
                        start: day_start,
                        secs: DAILY_WINDOW_SECS,
                    },
                );
            } else {
                merge_into(&mut merged, window);
            }
        } else if window.start >= daily_cutoff {
            merge_into(&mut merged, window);
        }
    }
    let mut windows: Vec<PeakWindow> = merged.into_values().collect();
    windows.sort_by(|a, b| {
        b.start
            .cmp(&a.start)
            .then_with(|| b.secs.cmp(&a.secs))
            .then_with(|| a.at.cmp(&b.at))
    });
    windows.truncate(MAX_WINDOWS);
    log.windows = windows;
}

#[derive(Deserialize)]
struct LegacyPeak {
    #[serde(default)]
    players: u32,
    #[serde(default)]
    at: String,
}

/// Converts the old list of local wall-clock highs into the windowed log.
fn migrate_legacy(list: Vec<LegacyPeak>, now: i64) -> PlayerLog {
    let mut log = PlayerLog::default();
    let mut windows: HashMap<(i64, i64), PeakWindow> = HashMap::new();
    for legacy in list {
        let Some(at) = parse_local_label(&legacy.at) else {
            continue;
        };
        if legacy.players == 0 || at <= 0 {
            continue;
        }
        update_best(
            &mut log,
            PlayerPeak {
                players: legacy.players,
                at,
            },
        );
        if at >= now - RECENT_HORIZON_SECS {
            let start = aligned(at, RECENT_WINDOW_SECS);
            merge_into(
                &mut windows,
                PeakWindow {
                    players: legacy.players,
                    at,
                    start,
                    secs: RECENT_WINDOW_SECS,
                },
            );
        } else if at >= aligned(now - DAILY_RETENTION_SECS, DAILY_WINDOW_SECS) {
            let start = aligned(at, DAILY_WINDOW_SECS);
            merge_into(
                &mut windows,
                PeakWindow {
                    players: legacy.players,
                    at,
                    start,
                    secs: DAILY_WINDOW_SECS,
                },
            );
        }
    }
    log.windows = windows.into_values().collect();
    normalize(&mut log);
    log
}

/// Loads the log. The old list format (one `{players, at}` entry per high) is
/// still read and converted; broken JSON returns an empty map.
pub fn load(dir: &Path) -> HashMap<String, PlayerLog> {
    let Ok(text) = fs::read_to_string(path(dir)) else {
        return HashMap::new();
    };
    let Ok(root) = serde_json::from_str::<serde_json::Value>(&text) else {
        return HashMap::new();
    };
    let Some(object) = root.as_object() else {
        return HashMap::new();
    };
    let now = now_unix();
    let mut map: HashMap<String, PlayerLog> = HashMap::new();
    for (id, value) in object {
        if id.is_empty() {
            continue;
        }
        let mut log = if value.is_array() {
            let Ok(list) = serde_json::from_value::<Vec<LegacyPeak>>(value.clone()) else {
                continue;
            };
            migrate_legacy(list, now)
        } else {
            let Ok(log) = serde_json::from_value::<PlayerLog>(value.clone()) else {
                continue;
            };
            log
        };
        normalize(&mut log);
        if !log.is_empty() {
            map.insert(id.clone(), log);
        }
    }
    map
}

pub fn save(dir: &Path, map: &HashMap<String, PlayerLog>) -> Result<(), String> {
    fs::create_dir_all(dir)
        .map_err(|error| format!("could not create the app data folder: {error}"))?;
    let text = serde_json::to_string_pretty(map)
        .map_err(|error| format!("could not encode player peaks: {error}"))?;
    let target = path(dir);
    let temp = target.with_extension("json.tmp");
    fs::write(&temp, text).map_err(|error| format!("could not write player peaks: {error}"))?;
    fs::rename(&temp, &target).map_err(|error| format!("could not save player peaks: {error}"))
}

/// Records one player sample for a server at `now` (Unix seconds UTC). Returns
/// true when anything stored changed and the file should be saved.
///
/// The highest sample in each 15-minute window is kept together with the
/// moment it happened, so a lower reading later in the window never replaces
/// the real peak. Older windows merge into one daily window after 24 hours and
/// drop out after 30 days; the all-time high keeps its timestamp.
pub fn record(
    map: &mut HashMap<String, PlayerLog>,
    server_id: &str,
    players: u32,
    now: i64,
) -> bool {
    if server_id.is_empty() || players == 0 || now <= 0 {
        return false;
    }
    let log = map.entry(server_id.to_string()).or_default();
    let before = log.clone();
    update_best(log, PlayerPeak { players, at: now });
    let start = aligned(now, RECENT_WINDOW_SECS);
    let mut window_merged = HashMap::new();
    for window in log.windows.drain(..) {
        merge_into(&mut window_merged, window);
    }
    merge_into(
        &mut window_merged,
        PeakWindow {
            players,
            at: now,
            start,
            secs: RECENT_WINDOW_SECS,
        },
    );
    log.windows = window_merged.into_values().collect();
    compact(log, now);
    normalize(log);
    log != &before
}

/// Drops entries for servers that no longer exist.
pub fn retain_servers(map: &mut HashMap<String, PlayerLog>, known: &HashSet<String>) -> bool {
    let before = map.len();
    map.retain(|id, _| known.contains(id));
    before != map.len()
}

/// The saved all-time high as count, local weekday, date and time, for example
/// `5 / Sa 27.12. 20:14`. `None` when no peak has been recorded yet.
pub fn best_label(log: &PlayerLog) -> Option<String> {
    log.best
        .as_ref()
        .map(|best| format_peak(best.players, best.at))
}

/// The compact Dashboard line: the all-time high plus the newest distinct
/// stored windows, each with local date and time.
pub fn summary_line(log: &PlayerLog) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(best) = &log.best {
        parts.push(format!("Highest {}", format_peak(best.players, best.at)));
    }
    for window in log.windows.iter().take(6) {
        if log
            .best
            .as_ref()
            .is_some_and(|best| best.players == window.players && best.at == window.at)
        {
            continue;
        }
        let label = if window.secs >= DAILY_WINDOW_SECS {
            "Day".to_string()
        } else {
            format!("{} min", window.secs / 60)
        };
        parts.push(format!(
            "{label} {}",
            format_peak(window.players, window.at)
        ));
        if parts.len() >= 4 {
            break;
        }
    }
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local_stamp(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> i64 {
        Local
            .with_ymd_and_hms(year, month, day, hour, minute, 0)
            .single()
            .expect("valid local time")
            .timestamp()
    }

    #[test]
    fn peaks_show_local_weekday_date_and_time() {
        let at = local_stamp(2025, 12, 27, 20, 14);
        assert_eq!(format_peak(12, at), "12 / Sa 27.12. 20:14");
        assert_eq!(
            format_peak_at(12, "2025-12-27 20:14:08"),
            "12 / Sa 27.12. 20:14"
        );
    }

    #[test]
    fn a_window_keeps_its_highest_value_and_that_moment_not_the_last_reading() {
        let mut map = HashMap::new();
        let base = aligned(local_stamp(2026, 12, 27, 20, 14), RECENT_WINDOW_SECS);
        assert!(!record(&mut map, "s1", 0, base));
        assert!(record(&mut map, "s1", 2, base));
        assert!(!record(&mut map, "s1", 2, base + 1));
        assert!(record(&mut map, "s1", 5, base + 60));
        assert!(!record(&mut map, "s1", 4, base + 120));
        assert!(!record(&mut map, "s1", 5, base + 180));
        let log = map.get("s1").unwrap();
        assert_eq!(
            log.best,
            Some(PlayerPeak {
                players: 5,
                at: base + 60
            })
        );
        let recent: Vec<&PeakWindow> = log
            .windows
            .iter()
            .filter(|window| window.secs == RECENT_WINDOW_SECS)
            .collect();
        assert_eq!(recent.len(), 1);
        assert_eq!(recent[0].players, 5);
        assert_eq!(recent[0].at, base + 60);
        let line = summary_line(log);
        assert!(line.contains(&format_peak(5, base + 60)), "{line}");
        assert!(!line.contains(&format_peak(4, base + 120)), "{line}");
    }

    #[test]
    fn new_windows_start_every_fifteen_minutes() {
        let mut map = HashMap::new();
        let base = aligned(local_stamp(2026, 12, 27, 20, 0), RECENT_WINDOW_SECS);
        assert!(record(&mut map, "s1", 3, base + 10));
        assert!(record(&mut map, "s1", 7, base + 20));
        assert!(record(&mut map, "s1", 4, base + RECENT_WINDOW_SECS + 5));
        let log = map.get("s1").unwrap();
        let recent: Vec<&PeakWindow> = log
            .windows
            .iter()
            .filter(|window| window.secs == RECENT_WINDOW_SECS)
            .collect();
        assert_eq!(recent.len(), 2);
        assert_eq!(recent[0].players, 4);
        assert_eq!(recent[1].players, 7);
        assert_eq!(log.best.as_ref().unwrap().players, 7);
    }

    #[test]
    fn old_windows_merge_into_daily_windows_and_the_file_stays_bounded() {
        let mut map = HashMap::new();
        let start = local_stamp(2026, 6, 1, 12, 0);
        // 200 days, one sample every hour. Peaks drop slowly at first and the
        // all-time high stays near the start.
        for hour in 0..(200 * 24) {
            let now = start + i64::from(hour) * 3600;
            let players = if hour < 48 {
                20
            } else {
                (hour % 13) as u32 + 1
            };
            record(&mut map, "s1", players, now);
        }
        let now = start + 200 * 24 * 3600;
        let log = map.get("s1").unwrap();
        assert_eq!(log.best.as_ref().unwrap().players, 20);
        assert!(
            log.windows.len() <= MAX_WINDOWS,
            "windows must stay bounded, got {}",
            log.windows.len()
        );
        assert!(log
            .windows
            .iter()
            .all(|window| window.start >= aligned(now - DAILY_RETENTION_SECS, DAILY_WINDOW_SECS)));
        assert!(
            log.windows
                .iter()
                .filter(|window| window.secs == DAILY_WINDOW_SECS)
                .count()
                <= (DAILY_RETENTION_SECS / DAILY_WINDOW_SECS) as usize + 1
        );
        let text = serde_json::to_string(&map).unwrap();
        assert!(
            text.len() < 20_000,
            "file must stay compact, got {}",
            text.len()
        );
    }

    #[test]
    fn the_log_round_trips_through_the_file_and_old_lists_are_migrated() {
        let dir = std::env::temp_dir().join(format!(
            "crafthost-peaks-test-{}-{}",
            std::process::id(),
            now_unix()
        ));
        let _ = fs::remove_dir_all(&dir);
        let mut map = HashMap::new();
        let base = aligned(now_unix(), RECENT_WINDOW_SECS);
        for count in 1..=8 {
            assert!(record(&mut map, "s1", count, base + i64::from(count)));
        }
        assert!(save(&dir, &map).is_ok());
        assert_eq!(load(&dir), map);

        // Old files were a plain list with a local `YYYY-MM-DD HH:MM` label.
        let local = Local.timestamp_opt(base + 60, 0).single().unwrap();
        let legacy = format!(
            "{{\"s2\":[{{\"players\":9,\"at\":\"{}\"}}]}}",
            local.format("%Y-%m-%d %H:%M")
        );
        fs::write(path(&dir), legacy).unwrap();
        let migrated = load(&dir);
        let log = migrated.get("s2").expect("legacy server must load");
        assert_eq!(log.best.as_ref().unwrap().players, 9);
        assert_eq!(log.best.as_ref().unwrap().at, base + 60);

        fs::write(path(&dir), "not json").unwrap();
        assert!(load(&dir).is_empty());
        let mut loaded = map.clone();
        let known: HashSet<String> = HashSet::from(["s1".to_string()]);
        loaded.insert("gone".to_string(), PlayerLog::default());
        assert!(retain_servers(&mut loaded, &known));
        assert!(!loaded.contains_key("gone"));
        let _ = fs::remove_dir_all(&dir);
    }
}
