//! Player peaks with the full local date and time.
//!
//! Gated by the signed feature flag `player_peaks_history`. The log is kept in
//! the app data folder and only grows when a server reaches a new high player
//! count, so it shows when the server was busiest. The file is bounded: the
//! newest five highs per server stay, removed servers are dropped.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const FILE: &str = "player-peaks.json";
pub const MAX_PEAKS: usize = 5;

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct PlayerPeak {
    pub players: u32,
    pub at: String,
}

pub fn clock_label() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M").to_string()
}

fn path(dir: &Path) -> PathBuf {
    dir.join(FILE)
}

pub fn load(dir: &Path) -> HashMap<String, Vec<PlayerPeak>> {
    let Ok(text) = fs::read_to_string(path(dir)) else {
        return HashMap::new();
    };
    let Ok(mut map) = serde_json::from_str::<HashMap<String, Vec<PlayerPeak>>>(&text) else {
        return HashMap::new();
    };
    map.retain(|id, list| {
        list.retain(|peak| !id.is_empty() && peak.players > 0 && !peak.at.is_empty());
        list.truncate(MAX_PEAKS);
        !list.is_empty()
    });
    map
}

pub fn save(dir: &Path, map: &HashMap<String, Vec<PlayerPeak>>) -> Result<(), String> {
    fs::create_dir_all(dir)
        .map_err(|error| format!("could not create the app data folder: {error}"))?;
    let text = serde_json::to_string_pretty(map)
        .map_err(|error| format!("could not encode player peaks: {error}"))?;
    let target = path(dir);
    let temp = target.with_extension("json.tmp");
    fs::write(&temp, text).map_err(|error| format!("could not write player peaks: {error}"))?;
    fs::rename(&temp, &target).map_err(|error| format!("could not save player peaks: {error}"))
}

/// Records a new high for one server. Returns true when the list changed and
/// should be saved. Equal or lower counts keep the earlier record.
pub fn record(
    map: &mut HashMap<String, Vec<PlayerPeak>>,
    server_id: &str,
    players: u32,
    at: &str,
) -> bool {
    if server_id.is_empty() || players == 0 || at.is_empty() {
        return false;
    }
    let list = map.entry(server_id.to_string()).or_default();
    let highest = list.iter().map(|peak| peak.players).max().unwrap_or(0);
    if players <= highest {
        return false;
    }
    list.insert(
        0,
        PlayerPeak {
            players,
            at: at.to_string(),
        },
    );
    list.truncate(MAX_PEAKS);
    true
}

/// Drops entries for servers that no longer exist.
pub fn retain_servers(
    map: &mut HashMap<String, Vec<PlayerPeak>>,
    known: &std::collections::HashSet<String>,
) -> bool {
    let before = map.len();
    map.retain(|id, _| known.contains(id));
    before != map.len()
}

/// One compact line per stored peak, newest first.
pub fn summary_line(list: &[PlayerPeak]) -> String {
    list.iter()
        .map(|peak| format!("{} players at {}", peak.players, peak.at))
        .collect::<Vec<_>>()
        .join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_new_highs_are_recorded_with_date_and_time() {
        let mut map = HashMap::new();
        assert!(!record(&mut map, "s1", 0, "2026-12-31 12:00"));
        assert!(record(&mut map, "s1", 2, "2026-12-31 12:00"));
        assert!(!record(&mut map, "s1", 2, "2026-12-31 12:01"));
        assert!(!record(&mut map, "s1", 1, "2026-12-31 12:02"));
        assert!(record(&mut map, "s1", 5, "2026-12-31 12:03"));
        let list = map.get("s1").unwrap();
        assert_eq!(
            list,
            &vec![
                PlayerPeak {
                    players: 5,
                    at: "2026-12-31 12:03".to_string()
                },
                PlayerPeak {
                    players: 2,
                    at: "2026-12-31 12:00".to_string()
                },
            ]
        );
        assert_eq!(
            summary_line(list),
            "5 players at 2026-12-31 12:03 · 2 players at 2026-12-31 12:00"
        );
    }

    #[test]
    fn the_list_stays_bounded_and_round_trips_through_the_file() {
        let dir = std::env::temp_dir().join(format!("crafthost-peaks-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut map = HashMap::new();
        for count in 1..=8 {
            assert!(record(
                &mut map,
                "s1",
                count,
                &format!("2026-12-31 12:0{count}")
            ));
        }
        assert_eq!(map["s1"].len(), MAX_PEAKS);
        assert_eq!(map["s1"][0].players, 8);
        assert!(save(&dir, &map).is_ok());
        let loaded = load(&dir);
        assert_eq!(loaded, map);
        fs::write(path(&dir), "not json").unwrap();
        assert!(load(&dir).is_empty());
        let _ = fs::remove_dir_all(&dir);
    }
}
