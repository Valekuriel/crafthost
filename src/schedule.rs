//! Persisted scheduling policy for automatic backups and restarts.
//!
//! The tick functions are pure with respect to time: callers pass the current
//! Unix second. The app uses the wall clock, while tests use a fake clock and
//! assert the exact next-run and warning transitions without sleeping.

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{Local, TimeZone};
use serde::{Deserialize, Serialize};

use crate::model::AppConfig;

pub const DEFAULT_RESTART_WARNINGS: [u32; 3] = [300, 60, 10];
/// The app ticks at 600 ms; beyond this delay a configured warning moment has
/// passed and must not be replayed with a false lead time.
const WARNING_GRACE_SECONDS: i64 = 2;

pub fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

pub fn format_time(at: i64) -> String {
    Local
        .timestamp_opt(at, 0)
        .single()
        .map(|time| time.format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_else(|| "unknown time".to_string())
}

pub fn format_countdown(now: i64, at: i64) -> String {
    let seconds = (at - now).max(0);
    if seconds < 60 {
        return format!("{seconds}s");
    }
    if seconds < 3600 {
        return format!("{}m", seconds / 60);
    }
    if seconds < 86_400 {
        let hours = seconds / 3600;
        let minutes = seconds % 3600 / 60;
        return if minutes == 0 {
            format!("{hours}h")
        } else {
            format!("{hours}h {minutes}m")
        };
    }
    let days = seconds / 86_400;
    let hours = seconds % 86_400 / 3600;
    if hours == 0 {
        format!("{days}d")
    } else {
        format!("{days}d {hours}h")
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RunOutcome {
    Success,
    Warning,
    Failed,
    /// The action was not performed because the server was no longer Running.
    Aborted,
    /// A record written by an older build before restart completion was
    /// recorded. Loading converts it to this honest state rather than showing
    /// a permanent "requested".
    Requested,
    Unknown,
}

impl RunOutcome {
    pub fn label(self) -> &'static str {
        match self {
            RunOutcome::Success => "Succeeded",
            RunOutcome::Warning => "Succeeded with warnings",
            RunOutcome::Failed => "Failed",
            RunOutcome::Aborted => "Aborted",
            RunOutcome::Requested => "Outcome unavailable",
            RunOutcome::Unknown => "Outcome unknown",
        }
    }

    /// Restart actions can observe only that the stop command was accepted, not
    /// the later JVM relaunch. The card therefore avoids the generic
    /// "Succeeded" label even though the stored outcome is `Success`.
    pub fn restart_label(self) -> &'static str {
        match self {
            RunOutcome::Success => "Stop accepted",
            other => other.label(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct LastRun {
    pub at: i64,
    pub outcome: RunOutcome,
    pub detail: String,
}

impl Default for LastRun {
    fn default() -> Self {
        Self {
            at: 0,
            outcome: RunOutcome::Success,
            detail: String::new(),
        }
    }
}

/// A daily wall-clock time for a scheduled backup.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct DailyAt {
    pub hour: u8,
    pub minute: u8,
}

impl Default for DailyAt {
    fn default() -> Self {
        Self { hour: 4, minute: 0 }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct BackupPolicy {
    /// Minutes between runs. Zero disables the interval; a set `daily` still
    /// runs, so the two settings never create a second timer.
    pub interval_minutes: u32,
    /// Daily wall-clock run. When set, it takes priority over the interval.
    pub daily: Option<DailyAt>,
    /// Number of automatic archives retained after a run.
    pub retention: u32,
    /// Keep every automatic archive younger than this many days, even beyond
    /// `retention`. Zero turns the day window off.
    pub retention_days: u32,
    /// Unix second of the next due run, persisted across app restarts.
    pub next_run: Option<i64>,
    pub last_run: Option<LastRun>,
}

impl Default for BackupPolicy {
    fn default() -> Self {
        Self {
            interval_minutes: 0,
            daily: None,
            retention: 5,
            retention_days: 0,
            next_run: None,
            last_run: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum RestartMode {
    #[default]
    Off,
    EveryHours {
        hours: u32,
    },
    Daily {
        hour: u8,
        minute: u8,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct RestartPolicy {
    pub mode: RestartMode,
    /// Seconds before the restart at which to send a say command. Sorted and
    /// deduplicated when the schedule is armed.
    pub warn_seconds: Vec<u32>,
    pub next_run: Option<i64>,
    /// Warning lead times already emitted for the current `next_run`.
    pub warned: Vec<u32>,
    pub last_run: Option<LastRun>,
}

impl Default for RestartPolicy {
    fn default() -> Self {
        Self {
            mode: RestartMode::Off,
            warn_seconds: DEFAULT_RESTART_WARNINGS.to_vec(),
            next_run: None,
            warned: Vec::new(),
            last_run: None,
        }
    }
}

/// How often one scheduled command runs while the server is Running.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CommandMode {
    EveryMinutes { minutes: u32 },
    Daily { hour: u8, minute: u8 },
}

/// One console command run on a timer. `next_run` and `last_run` are owned by
/// the scheduler so the UI cannot invent either value.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct CommandTask {
    pub id: u64,
    pub command: String,
    pub mode: CommandMode,
    pub next_run: Option<i64>,
    pub last_run: Option<LastRun>,
}

impl Default for CommandTask {
    fn default() -> Self {
        Self {
            id: 1,
            command: String::new(),
            mode: CommandMode::EveryMinutes { minutes: 60 },
            next_run: None,
            last_run: None,
        }
    }
}

/// A server keeps at most this many timed commands; the UI and the policy
/// owner enforce the same limit.
pub const MAX_COMMAND_TASKS: usize = 8;

/// What one timed task does when it is due.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    #[default]
    Command,
    Restart,
    Backup,
}

impl TaskKind {
    pub fn label(self) -> &'static str {
        match self {
            TaskKind::Command => "Command",
            TaskKind::Restart => "Restart",
            TaskKind::Backup => "Backup",
        }
    }
}

/// When one timed task runs: every N minutes or daily at a local time.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TaskSchedule {
    EveryMinutes { minutes: u32 },
    Daily { hour: u8, minute: u8 },
}

impl Default for TaskSchedule {
    fn default() -> Self {
        Self::EveryMinutes { minutes: 60 }
    }
}

/// One user-visible task on a server timer. `next_run` and `last_run` are
/// owned by the scheduler so the UI cannot invent either value.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ScheduledTask {
    pub id: u64,
    pub kind: TaskKind,
    /// Console command for `TaskKind::Command`; empty for other kinds.
    pub command: String,
    pub schedule: TaskSchedule,
    pub enabled: bool,
    pub next_run: Option<i64>,
    pub last_run: Option<LastRun>,
}

impl Default for ScheduledTask {
    fn default() -> Self {
        Self {
            id: 1,
            kind: TaskKind::Command,
            command: String::new(),
            schedule: TaskSchedule::default(),
            enabled: true,
            next_run: None,
            last_run: None,
        }
    }
}

/// One recorded task execution shown in the short recent-runs list.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct TaskRun {
    pub task_id: u64,
    pub kind: TaskKind,
    pub label: String,
    pub at: i64,
    pub outcome: RunOutcome,
    pub detail: String,
    /// True when the run was started by hand with Run now.
    pub manual: bool,
}

impl Default for TaskRun {
    fn default() -> Self {
        Self {
            task_id: 0,
            kind: TaskKind::Command,
            label: String::new(),
            at: 0,
            outcome: RunOutcome::Unknown,
            detail: String::new(),
            manual: false,
        }
    }
}

/// The short result list keeps only the newest entries.
pub const MAX_TASK_RUNS: usize = 10;
/// A server keeps at most this many timed tasks.
pub const MAX_TASKS: usize = 20;

/// A short English label for a task in lists and audit details.
pub fn task_label(kind: TaskKind, command: &str) -> String {
    match kind {
        TaskKind::Command => format!("Command: {}", command.trim()),
        TaskKind::Restart => "Restart server".to_string(),
        TaskKind::Backup => "Backup".to_string(),
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(default)]
pub struct ServerSchedules {
    pub backup: BackupPolicy,
    pub restart: RestartPolicy,
    pub commands: Vec<CommandTask>,
    pub tasks: Vec<ScheduledTask>,
    pub task_runs: Vec<TaskRun>,
}

/// Owns the persisted schedule map and every transition it can make. App code
/// supplies observed server status and executes returned actions; it does not
/// normalize timers, replace policies, advance schedules, save the map or
/// construct last-run records itself.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct Scheduler {
    schedules: BTreeMap<String, ServerSchedules>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScheduleAction {
    Backup {
        server_id: String,
        keep: u32,
        keep_days: u32,
    },
    Say {
        server_id: String,
        command: String,
    },
    Restart {
        server_id: String,
    },
    Command {
        server_id: String,
        task_id: u64,
        command: String,
    },
    /// One due entry from the server's task list.
    Task {
        server_id: String,
        task_id: u64,
        kind: TaskKind,
        command: String,
        keep: u32,
        keep_days: u32,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RestartResult {
    /// The stop command was accepted and the normal relaunch delay was armed.
    /// The scheduler cannot observe whether the later JVM launch succeeds, so
    /// its detail says exactly that.
    Completed,
    AbortedNotRunning,
    Failed(String),
}

#[derive(Debug, Default)]
pub struct ScheduleTick {
    pub actions: Vec<ScheduleAction>,
    pub changed: bool,
}

/// The one timer lifecycle rule. A future timer is preserved; a timer whose
/// instant has arrived is only actionable while Running and is otherwise
/// missed. Load normalization, backup advancement and restart advancement all
/// call this function.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TimerState {
    Unarmed,
    Waiting,
    Due,
    Missed,
}

fn timer_state(next: Option<i64>, now: i64, running: bool) -> TimerState {
    match next {
        None => TimerState::Unarmed,
        Some(at) if at > now => TimerState::Waiting,
        Some(_) if running => TimerState::Due,
        Some(_) => TimerState::Missed,
    }
}

impl Scheduler {
    pub fn get(&self, id: &str) -> ServerSchedules {
        self.schedules.get(id).cloned().unwrap_or_default()
    }

    pub fn contains(&self, id: &str) -> bool {
        self.schedules.contains_key(id)
    }

    /// Seeds a map entry from legacy config or a test fixture. Normal policy
    /// edits must use [`Scheduler::replace`], which owns timer invalidation.
    pub fn insert_loaded(&mut self, id: String, schedules: ServerSchedules) {
        self.schedules.insert(id, schedules);
    }

    pub fn remove(&mut self, id: &str) -> bool {
        self.schedules.remove(id).is_some()
    }

    pub fn has_active_timer(&self, id: &str) -> bool {
        self.schedules.get(id).is_some_and(|schedule| {
            schedule.backup.next_run.is_some()
                || schedule.restart.next_run.is_some()
                || schedule.commands.iter().any(|task| task.next_run.is_some())
                || schedule.tasks.iter().any(|task| task.next_run.is_some())
        })
    }

    /// Normalizes timers loaded from disk and converts legacy restart records
    /// that never learned their completion. It returns whether anything changed.
    pub fn normalize(&mut self, now: i64) -> bool {
        let mut changed = false;
        for schedule in self.schedules.values_mut() {
            if timer_state(schedule.backup.next_run, now, false) == TimerState::Missed {
                schedule.backup.next_run = None;
                changed = true;
            }
            if timer_state(schedule.restart.next_run, now, false) == TimerState::Missed {
                schedule.restart.next_run = None;
                schedule.restart.warned.clear();
                changed = true;
            }
            for task in &mut schedule.commands {
                // An empty row is a draft, not a timer. Loading never keeps it
                // armed after the command was cleared.
                let armed = !task.command.trim().is_empty();
                if !armed && task.next_run.is_some() {
                    task.next_run = None;
                    changed = true;
                }
                if armed && timer_state(task.next_run, now, false) == TimerState::Missed {
                    task.next_run = None;
                    changed = true;
                }
            }
            for task in &mut schedule.tasks {
                let armed = task.enabled
                    && (task.kind != TaskKind::Command || !task.command.trim().is_empty());
                if !armed && task.next_run.is_some() {
                    task.next_run = None;
                    changed = true;
                }
                if armed && timer_state(task.next_run, now, false) == TimerState::Missed {
                    task.next_run = None;
                    changed = true;
                }
            }
            if schedule.task_runs.len() > MAX_TASK_RUNS {
                let extra = schedule.task_runs.len() - MAX_TASK_RUNS;
                schedule.task_runs.drain(0..extra);
                changed = true;
            }
            if let Some(last) = &mut schedule.restart.last_run {
                if last.outcome == RunOutcome::Requested {
                    last.outcome = RunOutcome::Unknown;
                    if !last.detail.contains("completion was never recorded") {
                        last.detail.push_str("; completion was never recorded");
                    }
                    changed = true;
                }
            }
        }
        changed
    }

    /// Replaces one server's complete policy. Unchanged policy timers survive;
    /// changing the interval, mode or warning set disarms the affected timer.
    /// Last outcomes and retained history are never invented here.
    pub fn replace(&mut self, id: &str, mut next: ServerSchedules) {
        next.backup.retention = next.backup.retention.max(1);
        let previous = self.get(id);
        if previous.backup.interval_minutes != next.backup.interval_minutes
            || previous.backup.daily != next.backup.daily
            || (next.backup.interval_minutes == 0 && next.backup.daily.is_none())
        {
            next.backup.next_run = None;
        }
        if previous.restart.mode != next.restart.mode
            || previous.restart.warn_seconds != next.restart.warn_seconds
            || next.restart.mode == RestartMode::Off
        {
            next.restart.next_run = None;
            next.restart.warned.clear();
        }
        next.commands.truncate(MAX_COMMAND_TASKS);
        for task in &mut next.commands {
            let Some(old) = previous.commands.iter().find(|old| old.id == task.id) else {
                task.next_run = None;
                continue;
            };
            // Editing either the command or its timing must disarm the old run;
            // a still-identical row keeps its timer and its recorded outcome.
            if old.command != task.command || old.mode != task.mode {
                task.next_run = None;
            }
            task.last_run = old.last_run.clone();
        }
        next.tasks.truncate(MAX_TASKS);
        let mut max_id = next
            .tasks
            .iter()
            .map(|task| task.id)
            .chain(previous.tasks.iter().map(|task| task.id))
            .max()
            .unwrap_or(0);
        let mut seen: Vec<u64> = Vec::new();
        for task in &mut next.tasks {
            if task.id == 0 || seen.contains(&task.id) {
                max_id += 1;
                task.id = max_id;
            }
            seen.push(task.id);
            match previous.tasks.iter().find(|old| old.id == task.id) {
                Some(old) => {
                    // The timer is owned by the scheduler: an unchanged task
                    // keeps its stored next run, and any change to what it
                    // does, its timing or its enabled switch disarms it.
                    let unchanged = old.kind == task.kind
                        && old.command == task.command
                        && old.schedule == task.schedule
                        && old.enabled == task.enabled;
                    task.next_run = if unchanged { old.next_run } else { None };
                    task.last_run = old.last_run.clone();
                }
                None => {
                    task.next_run = None;
                    task.last_run = None;
                }
            }
            let armed =
                task.enabled && (task.kind != TaskKind::Command || !task.command.trim().is_empty());
            if !armed {
                task.next_run = None;
            }
        }
        // The recent-runs list is owned by the scheduler; a policy edit never
        // rewrites or invents results.
        next.task_runs = previous.task_runs;
        self.schedules.insert(id.to_string(), next);
    }

    /// Advances every supplied server once. The caller supplies only observed
    /// Running state; all timer mutation and last-outcome advancement stays
    /// here. Actions are returned for App to execute after this returns.
    pub fn advance(&mut self, now: i64, statuses: &[(String, bool)]) -> ScheduleTick {
        let mut tick = ScheduleTick::default();
        for (id, running) in statuses {
            let mut schedules = self.get(id);
            let before = schedules.clone();
            if tick_backup(&mut schedules.backup, now, *running) {
                tick.actions.push(ScheduleAction::Backup {
                    server_id: id.clone(),
                    keep: schedules.backup.retention.max(1),
                    keep_days: schedules.backup.retention_days,
                });
            }
            for action in tick_restart(&mut schedules.restart, now, *running) {
                tick.actions.push(match action {
                    RestartAction::Say(command) => ScheduleAction::Say {
                        server_id: id.clone(),
                        command,
                    },
                    RestartAction::Stop => ScheduleAction::Restart {
                        server_id: id.clone(),
                    },
                });
            }
            for (task_id, command) in tick_commands(&mut schedules.commands, now, *running) {
                tick.actions.push(ScheduleAction::Command {
                    server_id: id.clone(),
                    task_id,
                    command,
                });
            }
            let keep = schedules.backup.retention.max(1);
            let keep_days = schedules.backup.retention_days;
            for (task_id, kind, command) in tick_tasks(&mut schedules.tasks, now, *running) {
                tick.actions.push(ScheduleAction::Task {
                    server_id: id.clone(),
                    task_id,
                    kind,
                    command,
                    keep,
                    keep_days,
                });
            }
            if schedules != before {
                self.schedules.insert(id.clone(), schedules);
                tick.changed = true;
            }
        }
        tick
    }

    /// Advances only the automatic backup timers. The web panel worker uses
    /// this so it can run backups without consuming desktop restart or command
    /// timers that it does not execute.
    pub fn advance_backups(&mut self, now: i64, statuses: &[(String, bool)]) -> ScheduleTick {
        let mut tick = ScheduleTick::default();
        for (id, running) in statuses {
            let mut schedules = self.get(id);
            let before = schedules.backup.clone();
            if tick_backup(&mut schedules.backup, now, *running) {
                tick.actions.push(ScheduleAction::Backup {
                    server_id: id.clone(),
                    keep: schedules.backup.retention.max(1),
                    keep_days: schedules.backup.retention_days,
                });
            }
            if schedules.backup != before {
                self.schedules.insert(id.clone(), schedules);
                tick.changed = true;
            }
        }
        tick
    }

    /// Records the result of an automatic backup. All LastRun construction is
    /// centralized here so no call site can invent a different shape.
    pub fn record_backup(&mut self, id: &str, at: i64, outcome: RunOutcome, detail: String) {
        let Some(schedule) = self.schedules.get_mut(id) else {
            return;
        };
        schedule.backup.last_run = Some(last_run(at, outcome, detail));
    }

    /// Records the observation after the App attempted the restart action.
    pub fn record_restart(&mut self, id: &str, at: i64, result: RestartResult) {
        let Some(schedule) = self.schedules.get_mut(id) else {
            return;
        };
        let (outcome, detail) = match result {
            RestartResult::Completed => (RunOutcome::Success, "Relaunch not observed".to_string()),
            RestartResult::AbortedNotRunning => (
                RunOutcome::Aborted,
                "Restart aborted: server was not Running".to_string(),
            ),
            RestartResult::Failed(reason) => (RunOutcome::Failed, reason),
        };
        schedule.restart.last_run = Some(last_run(at, outcome, detail));
    }

    /// Records the result of one timed command on the task that produced it.
    pub fn record_command(
        &mut self,
        id: &str,
        task_id: u64,
        at: i64,
        outcome: RunOutcome,
        detail: String,
    ) {
        let Some(schedule) = self.schedules.get_mut(id) else {
            return;
        };
        let Some(task) = schedule.commands.iter_mut().find(|task| task.id == task_id) else {
            return;
        };
        task.last_run = Some(last_run(at, outcome, detail));
    }

    /// Advances only the unified task list. The web panel worker calls this so
    /// command, restart and backup tasks run while the panel is open without
    /// consuming the older desktop-only restart and command timers.
    pub fn advance_tasks(&mut self, now: i64, statuses: &[(String, bool)]) -> ScheduleTick {
        let mut tick = ScheduleTick::default();
        for (id, running) in statuses {
            let mut schedules = self.get(id);
            let before = schedules.tasks.clone();
            let keep = schedules.backup.retention.max(1);
            let keep_days = schedules.backup.retention_days;
            for (task_id, kind, command) in tick_tasks(&mut schedules.tasks, now, *running) {
                tick.actions.push(ScheduleAction::Task {
                    server_id: id.clone(),
                    task_id,
                    kind,
                    command,
                    keep,
                    keep_days,
                });
            }
            if schedules.tasks != before {
                self.schedules.insert(id.clone(), schedules);
                tick.changed = true;
            }
        }
        tick
    }

    /// Records one task execution on its task and in the short recent-runs
    /// list. Manual runs keep the armed timer unchanged; both scheduled and
    /// manual runs land in the same result list.
    #[allow(clippy::too_many_arguments)]
    pub fn record_task(
        &mut self,
        id: &str,
        task_id: u64,
        at: i64,
        outcome: RunOutcome,
        detail: String,
        manual: bool,
    ) {
        let Some(schedule) = self.schedules.get_mut(id) else {
            return;
        };
        let Some(task) = schedule.tasks.iter_mut().find(|task| task.id == task_id) else {
            return;
        };
        let run = last_run(at, outcome, detail.clone());
        task.last_run = Some(run);
        let label = task_label(task.kind, &task.command);
        let kind = task.kind;
        schedule.task_runs.push(TaskRun {
            task_id,
            kind,
            label,
            at,
            outcome,
            detail,
            manual,
        });
        if schedule.task_runs.len() > MAX_TASK_RUNS {
            let extra = schedule.task_runs.len() - MAX_TASK_RUNS;
            schedule.task_runs.drain(0..extra);
        }
    }
}

fn last_run(at: i64, outcome: RunOutcome, detail: String) -> LastRun {
    LastRun {
        at,
        outcome,
        detail,
    }
}

/// Load-path normalization; saves the map through the same config owner.
pub fn normalize_config(cfg: &mut AppConfig, now: i64) {
    if cfg.schedules.normalize(now) {
        cfg.save();
    }
}

/// Replaces policy through the schedule owner, then persists the schedule map.
pub fn replace_config(cfg: &mut AppConfig, id: &str, schedules: ServerSchedules) {
    if cfg.find(id).is_none() {
        return;
    }
    cfg.schedules.replace(id, schedules);
    cfg.save();
}

pub fn remove_config(cfg: &mut AppConfig, id: &str) {
    cfg.schedules.remove(id);
    // The caller removes the server itself; this save persists both the final
    // server list and the schedule-map deletion exactly once.
    cfg.save();
}

pub fn advance_config(
    cfg: &mut AppConfig,
    now: i64,
    statuses: &[(String, bool)],
) -> Vec<ScheduleAction> {
    let tick = cfg.schedules.advance(now, statuses);
    if tick.changed {
        cfg.save();
    }
    tick.actions
}

pub fn record_backup_config(
    cfg: &mut AppConfig,
    id: &str,
    at: i64,
    outcome: RunOutcome,
    detail: String,
) {
    cfg.schedules.record_backup(id, at, outcome, detail);
    cfg.save();
}

pub fn record_restart_config(cfg: &mut AppConfig, id: &str, at: i64, result: RestartResult) {
    cfg.schedules.record_restart(id, at, result);
    cfg.save();
}

pub fn record_command_config(
    cfg: &mut AppConfig,
    id: &str,
    task_id: u64,
    at: i64,
    outcome: RunOutcome,
    detail: String,
) {
    cfg.schedules
        .record_command(id, task_id, at, outcome, detail);
    cfg.save();
}

/// One due automatic backup. The policy has already advanced its next run when
/// this is returned, so a slow job cannot queue a second one on the next tick.
pub fn tick_backup(policy: &mut BackupPolicy, now: i64, running: bool) -> bool {
    let interval = match policy.daily {
        Some(at) => next_daily(now, at.hour, at.minute) - now,
        None if policy.interval_minutes > 0 => i64::from(policy.interval_minutes.max(1)) * 60,
        None => {
            policy.next_run = None;
            return false;
        }
    };
    match timer_state(policy.next_run, now, running) {
        TimerState::Unarmed => {
            if running {
                policy.next_run = Some(now + interval);
            }
            false
        }
        TimerState::Due => {
            policy.next_run = Some(now + interval);
            true
        }
        TimerState::Missed => {
            policy.next_run = None;
            false
        }
        TimerState::Waiting => false,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RestartAction {
    /// A complete server command to write to stdin, including `say `.
    Say(String),
    /// Ask the runtime to run its graceful stop path.
    Stop,
}

fn sorted_warnings(policy: &RestartPolicy) -> Vec<u32> {
    let mut warnings = policy.warn_seconds.clone();
    // Longest lead first, so a delayed tick that crosses several thresholds
    // still presents the warnings in the order players should hear them.
    warnings.sort_unstable_by(|a, b| b.cmp(a));
    warnings.dedup();
    warnings.retain(|seconds| *seconds > 0);
    warnings
}

pub fn warning_command(seconds: u32) -> String {
    let when = if seconds >= 60 && seconds.is_multiple_of(60) {
        let minutes = seconds / 60;
        if minutes == 1 {
            "1 minute".to_string()
        } else {
            format!("{minutes} minutes")
        }
    } else {
        format!("{seconds} seconds")
    };
    format!("say Server restarting in {when}")
}

/// Advances a restart schedule and returns the actions due at this instant.
/// The next run is advanced before returning `Stop`, so a tick cannot fire the
/// same restart twice. Warnings are sent at most once per armed run.
pub fn tick_restart(policy: &mut RestartPolicy, now: i64, running: bool) -> Vec<RestartAction> {
    if policy.mode == RestartMode::Off {
        policy.next_run = None;
        policy.warned.clear();
        return Vec::new();
    }

    let next = match timer_state(policy.next_run, now, running) {
        TimerState::Unarmed => {
            if running {
                policy.next_run = Some(next_restart_time(&policy.mode, now));
                policy.warned.clear();
            }
            return Vec::new();
        }
        TimerState::Missed => {
            policy.next_run = None;
            policy.warned.clear();
            return Vec::new();
        }
        TimerState::Due => {
            policy.next_run = Some(next_restart_time(&policy.mode, now));
            policy.warned.clear();
            return vec![RestartAction::Stop];
        }
        TimerState::Waiting => match policy.next_run {
            Some(next) => next,
            None => {
                policy.next_run = Some(next_restart_time(&policy.mode, now));
                policy.warned.clear();
                return Vec::new();
            }
        },
    };

    let mut actions = Vec::new();
    for seconds in sorted_warnings(policy) {
        let warning_at = next - i64::from(seconds);
        if now >= warning_at && !policy.warned.contains(&seconds) {
            policy.warned.push(seconds);
            // A warning whose moment passed while stopped is consumed silently.
            // A long paused Running tick skips stale text too; the next
            // still-future warning does the job.
            if running && now - warning_at <= WARNING_GRACE_SECONDS {
                actions.push(RestartAction::Say(warning_command(seconds)));
            }
        }
    }
    actions
}

/// The next future run for one timed task. Every-minutes schedules count from
/// now; daily schedules keep the configured local wall time.
pub fn next_task_time(schedule: &TaskSchedule, now: i64) -> i64 {
    match schedule {
        TaskSchedule::EveryMinutes { minutes } => now + i64::from((*minutes).max(1)) * 60,
        TaskSchedule::Daily { hour, minute } => next_daily(now, *hour, *minute),
    }
}

/// Advances every unified task once. Disabled tasks and command tasks with an
/// empty command stay unarmed. A due task is advanced before it is returned,
/// so it cannot fire twice; a moment missed while stopped arms fresh on the
/// next Running transition.
pub fn tick_tasks(
    tasks: &mut [ScheduledTask],
    now: i64,
    running: bool,
) -> Vec<(u64, TaskKind, String)> {
    let mut due = Vec::new();
    for task in tasks.iter_mut() {
        let armed =
            task.enabled && (task.kind != TaskKind::Command || !task.command.trim().is_empty());
        if !armed {
            task.next_run = None;
            continue;
        }
        let interval = (next_task_time(&task.schedule, now) - now).max(60);
        match timer_state(task.next_run, now, running) {
            TimerState::Unarmed => {
                if running {
                    task.next_run = Some(now + interval);
                }
            }
            TimerState::Waiting => {}
            TimerState::Due => {
                task.next_run = Some(now + interval);
                due.push((task.id, task.kind, task.command.trim().to_string()));
            }
            TimerState::Missed => task.next_run = None,
        }
    }
    due
}

/// The next future run for one timed command. Every-minutes schedules count
/// from now; daily schedules keep the configured local wall time.
pub fn next_command_time(mode: &CommandMode, now: i64) -> i64 {
    match mode {
        CommandMode::EveryMinutes { minutes } => now + i64::from((*minutes).max(1)) * 60,
        CommandMode::Daily { hour, minute } => next_daily(now, *hour, *minute),
    }
}

/// Advances every timed command once. A blank command stays unarmed; a due
/// command is advanced before it is returned, so it cannot fire twice. As with
/// backups and restarts, a run whose moment passed while stopped is dropped and
/// armed fresh on the next Running transition.
pub fn tick_commands(commands: &mut [CommandTask], now: i64, running: bool) -> Vec<(u64, String)> {
    let mut due = Vec::new();
    for task in commands.iter_mut() {
        let command = task.command.trim();
        if command.is_empty() {
            task.next_run = None;
            continue;
        }
        match timer_state(task.next_run, now, running) {
            TimerState::Unarmed => {
                if running {
                    task.next_run = Some(next_command_time(&task.mode, now));
                }
            }
            TimerState::Waiting => {}
            TimerState::Due => {
                task.next_run = Some(next_command_time(&task.mode, now));
                due.push((task.id, command.to_string()));
            }
            TimerState::Missed => task.next_run = None,
        }
    }
    due
}

/// The next future run for a restart policy. Every-hours schedules count from
/// the completion time; daily schedules keep the configured local wall time.
pub fn next_restart_time(mode: &RestartMode, now: i64) -> i64 {
    match mode {
        RestartMode::Off => now + 24 * 60 * 60,
        RestartMode::EveryHours { hours } => now + i64::from((*hours).max(1)) * 3600,
        RestartMode::Daily { hour, minute } => next_daily(now, *hour, *minute),
    }
}

fn next_daily(now: i64, hour: u8, minute: u8) -> i64 {
    let Some(local) = Local.timestamp_opt(now, 0).single() else {
        return now + 24 * 60 * 60;
    };
    let hour = hour.min(23);
    let minute = minute.min(59);
    let mut day = local.date_naive();
    for _ in 0..3 {
        if let Some(date_time) = day.and_hms_opt(u32::from(hour), u32::from(minute), 0) {
            if let Some(candidate) = Local.from_local_datetime(&date_time).earliest() {
                let timestamp = candidate.timestamp();
                if timestamp > now {
                    return timestamp;
                }
            }
        }
        let Some(next_day) = day.succ_opt() else {
            break;
        };
        day = next_day;
    }
    now + 24 * 60 * 60
}

#[cfg(test)]
mod tests {
    use chrono::Timelike;

    use super::*;

    #[test]
    fn countdown_never_shows_a_sixty_minute_component() {
        assert_eq!(format_countdown(0, 0), "0s");
        assert_eq!(format_countdown(0, 59), "59s");
        assert_eq!(format_countdown(0, 60), "1m");
        assert_eq!(format_countdown(0, 3_599), "59m");
        assert_eq!(format_countdown(0, 3_600), "1h");
        assert_eq!(format_countdown(0, 7_199), "1h 59m");
        assert_eq!(format_countdown(0, 7_200), "2h");
        assert_eq!(format_countdown(0, 86_399), "23h 59m");
        assert_eq!(format_countdown(0, 86_400), "1d");
        assert_eq!(format_countdown(0, 90_061), "1d 1h");
        for seconds in [3_599, 3_600, 7_199, 7_200, 86_399] {
            let text = format_countdown(0, seconds);
            assert!(
                !text.contains("60m") && !text.contains(" 60m"),
                "{seconds} seconds must not render a sixty-minute component: {text}"
            );
        }
    }

    #[test]
    fn backup_schedule_fires_once_at_each_due_time_and_skips_while_stopped() {
        let mut policy = BackupPolicy {
            interval_minutes: 15,
            retention: 2,
            ..Default::default()
        };
        assert!(!tick_backup(&mut policy, 0, true));
        assert_eq!(policy.next_run, Some(900));
        assert!(!tick_backup(&mut policy, 899, true));
        assert!(tick_backup(&mut policy, 900, true));
        assert_eq!(policy.next_run, Some(1800));
        assert!(tick_backup(&mut policy, 1800, true));
        assert_eq!(policy.next_run, Some(2700));

        // A short stop preserves a still-future timer. Once it is missed, it is
        // cleared so the next Running transition arms fresh instead of catching up.
        assert!(!tick_backup(&mut policy, 2600, false));
        assert_eq!(policy.next_run, Some(2700));
        assert!(!tick_backup(&mut policy, 2700, false));
        assert_eq!(policy.next_run, None);
        assert!(!tick_backup(&mut policy, 3000, true));
        assert_eq!(policy.next_run, Some(3900));
    }

    #[test]
    fn a_daily_backup_runs_on_the_existing_scheduler_timer() {
        let now = Local
            .with_ymd_and_hms(2026, 12, 14, 3, 0, 0)
            .unwrap()
            .timestamp();
        let mut policy = BackupPolicy {
            daily: Some(DailyAt {
                hour: 4,
                minute: 30,
            }),
            retention: 2,
            ..Default::default()
        };
        assert!(!tick_backup(&mut policy, now, true));
        let first = policy.next_run.expect("a running server arms the timer");
        let local = Local.timestamp_opt(first, 0).unwrap();
        assert_eq!((local.hour(), local.minute()), (4, 30));
        assert!(!tick_backup(&mut policy, first - 60, true));
        assert!(tick_backup(&mut policy, first, true));
        let next = policy.next_run.expect("the same timer arms the next day");
        let local = Local.timestamp_opt(next, 0).unwrap();
        assert_eq!((local.hour(), local.minute()), (4, 30));
        assert!(next > first);
        assert!(!tick_backup(&mut policy, next - 1, true));
    }

    #[test]
    fn panel_backup_advance_ignores_restart_and_command_timers() {
        let mut scheduler = Scheduler::default();
        let mut schedules = ServerSchedules::default();
        schedules.backup.interval_minutes = 360;
        schedules.backup.retention = 6;
        schedules.backup.next_run = Some(1_000);
        schedules.restart.mode = RestartMode::EveryHours { hours: 1 };
        schedules.restart.next_run = Some(1_000);
        schedules.commands.push(CommandTask {
            id: 1,
            command: "say hello".to_string(),
            mode: CommandMode::EveryMinutes { minutes: 60 },
            next_run: Some(1_000),
            last_run: None,
        });
        scheduler.insert_loaded("s1".to_string(), schedules);

        let tick = scheduler.advance_backups(1_000, &[("s1".to_string(), true)]);
        assert!(tick.changed);
        assert_eq!(
            tick.actions,
            vec![ScheduleAction::Backup {
                server_id: "s1".to_string(),
                keep: 6,
                keep_days: 0,
            }]
        );
        let after = scheduler.get("s1");
        assert_eq!(after.backup.next_run, Some(1_000 + 360 * 60));
        assert_eq!(after.restart.next_run, Some(1_000));
        assert_eq!(after.commands[0].next_run, Some(1_000));

        let stopped = scheduler.advance_backups(22_600, &[("s1".to_string(), false)]);
        assert!(stopped.actions.is_empty());
        assert_eq!(scheduler.get("s1").backup.next_run, None);
    }

    #[test]
    fn restart_warnings_missed_while_stopped_are_not_replayed_with_false_leads() {
        let mut policy = RestartPolicy {
            mode: RestartMode::EveryHours { hours: 1 },
            warn_seconds: vec![300, 60, 10],
            ..Default::default()
        };
        assert!(tick_restart(&mut policy, 0, true).is_empty());
        assert_eq!(policy.next_run, Some(3600));

        // The 5-minute and 1-minute moments pass while the server is stopped.
        assert!(tick_restart(&mut policy, 3570, false).is_empty());
        assert_eq!(policy.next_run, Some(3600));
        assert_eq!(policy.warned, vec![300, 60]);

        // Resuming 30 seconds before the due time must not replay those stale
        // announcements; the still-future 10-second warning is sent normally.
        assert!(tick_restart(&mut policy, 3570, true).is_empty());
        assert_eq!(
            tick_restart(&mut policy, 3590, true),
            vec![RestartAction::Say(
                "say Server restarting in 10 seconds".to_string()
            )]
        );
        assert_eq!(
            tick_restart(&mut policy, 3600, true),
            vec![RestartAction::Stop]
        );
    }

    #[test]
    fn a_paused_tick_skips_stale_warning_text_but_keeps_later_leads() {
        let mut policy = RestartPolicy {
            mode: RestartMode::EveryHours { hours: 1 },
            warn_seconds: vec![300, 60, 10],
            ..Default::default()
        };
        assert!(tick_restart(&mut policy, 0, true).is_empty());
        assert!(tick_restart(&mut policy, 3570, true).is_empty());
        assert_eq!(policy.warned, vec![300, 60]);
        assert_eq!(
            tick_restart(&mut policy, 3590, true),
            vec![RestartAction::Say(
                "say Server restarting in 10 seconds".to_string()
            )]
        );
    }

    #[test]
    fn restart_warnings_and_stop_happen_once_then_rearm_in_the_future() {
        let mut policy = RestartPolicy {
            mode: RestartMode::EveryHours { hours: 2 },
            warn_seconds: vec![300, 60, 10],
            ..Default::default()
        };
        assert!(tick_restart(&mut policy, 0, true).is_empty());
        assert_eq!(policy.next_run, Some(7200));

        assert!(tick_restart(&mut policy, 6899, true).is_empty());
        assert_eq!(
            tick_restart(&mut policy, 6900, true),
            vec![RestartAction::Say(
                "say Server restarting in 5 minutes".to_string()
            )]
        );
        assert_eq!(
            tick_restart(&mut policy, 7140, true),
            vec![RestartAction::Say(
                "say Server restarting in 1 minute".to_string()
            )]
        );
        assert_eq!(
            tick_restart(&mut policy, 7190, true),
            vec![RestartAction::Say(
                "say Server restarting in 10 seconds".to_string()
            )]
        );
        assert_eq!(
            tick_restart(&mut policy, 7200, true),
            vec![RestartAction::Stop]
        );
        assert_eq!(policy.next_run, Some(14_400));
        assert!(policy.warned.is_empty());
        assert!(
            policy.last_run.is_none(),
            "the scheduler waits for the executed action before recording an outcome"
        );
        assert_eq!(
            tick_restart(&mut policy, 7200, true),
            Vec::<RestartAction>::new(),
            "the advanced next run must not fire twice"
        );
    }

    #[test]
    fn restart_never_catches_up_while_stopped_and_rearms_when_running() {
        let mut policy = RestartPolicy {
            mode: RestartMode::EveryHours { hours: 1 },
            ..Default::default()
        };
        tick_restart(&mut policy, 0, true);
        assert_eq!(policy.next_run, Some(3600));
        // A short stop keeps the future timer and its warning history.
        assert!(tick_restart(&mut policy, 100, false).is_empty());
        assert_eq!(policy.next_run, Some(3600));
        // The due time is missed while stopped: drop it and arm fresh on Running.
        assert!(tick_restart(&mut policy, 3600, false).is_empty());
        assert_eq!(policy.next_run, None);
        assert!(tick_restart(&mut policy, 3600, true).is_empty());
        assert_eq!(policy.next_run, Some(7200));
    }

    #[test]
    fn daily_restart_uses_the_configured_local_time() {
        let now = Local
            .with_ymd_and_hms(2026, 12, 4, 8, 0, 0)
            .single()
            .unwrap()
            .timestamp();
        let next = next_restart_time(
            &RestartMode::Daily {
                hour: 9,
                minute: 30,
            },
            now,
        );
        let local = Local.timestamp_opt(next, 0).single().unwrap();
        assert_eq!((local.hour(), local.minute()), (9, 30));
        assert!(next > now);
    }

    #[test]
    fn command_schedule_arms_and_fires_once_at_each_due_time() {
        let mut tasks = vec![CommandTask {
            id: 7,
            command: "save-all".to_string(),
            mode: CommandMode::EveryMinutes { minutes: 30 },
            ..Default::default()
        }];
        assert!(tick_commands(&mut tasks, 0, true).is_empty());
        assert_eq!(tasks[0].next_run, Some(1_800));
        assert!(tick_commands(&mut tasks, 1_799, true).is_empty());
        assert_eq!(
            tick_commands(&mut tasks, 1_800, true),
            vec![(7, "save-all".to_string())]
        );
        assert_eq!(tasks[0].next_run, Some(3_600));
        assert!(
            tick_commands(&mut tasks, 1_800, true).is_empty(),
            "the advanced run cannot fire twice"
        );
    }

    #[test]
    fn command_schedule_missed_while_stopped_is_not_caught_up() {
        let mut tasks = vec![CommandTask {
            id: 3,
            command: "say hello".to_string(),
            mode: CommandMode::EveryMinutes { minutes: 10 },
            ..Default::default()
        }];
        tick_commands(&mut tasks, 0, true);
        assert_eq!(tasks[0].next_run, Some(600));
        tick_commands(&mut tasks, 300, false);
        assert_eq!(tasks[0].next_run, Some(600));
        assert!(tick_commands(&mut tasks, 600, false).is_empty());
        assert_eq!(tasks[0].next_run, None);
        assert!(tick_commands(&mut tasks, 600, true).is_empty());
        assert_eq!(tasks[0].next_run, Some(1_200));
    }

    #[test]
    fn blank_commands_stay_unarmed_and_daily_commands_use_local_time() {
        let mut tasks = vec![CommandTask {
            id: 4,
            command: "   ".to_string(),
            next_run: Some(10),
            ..Default::default()
        }];
        assert!(tick_commands(&mut tasks, 100, true).is_empty());
        assert_eq!(tasks[0].next_run, None);

        let now = Local
            .with_ymd_and_hms(2026, 12, 4, 8, 0, 0)
            .single()
            .unwrap()
            .timestamp();
        let next = next_command_time(
            &CommandMode::Daily {
                hour: 9,
                minute: 30,
            },
            now,
        );
        let local = Local.timestamp_opt(next, 0).single().unwrap();
        assert_eq!((local.hour(), local.minute()), (9, 30));
        assert!(next > now);
    }

    #[test]
    fn replacing_a_command_keeps_only_an_unchanged_timer() {
        let mut scheduler = Scheduler::default();
        let mut original = ServerSchedules::default();
        original.commands.push(CommandTask {
            id: 2,
            command: "save-all".to_string(),
            mode: CommandMode::EveryMinutes { minutes: 15 },
            next_run: Some(5_000),
            last_run: Some(LastRun {
                at: 4_000,
                outcome: RunOutcome::Success,
                detail: "Command sent".to_string(),
            }),
        });
        scheduler.insert_loaded("s".to_string(), original.clone());

        scheduler.replace("s", original.clone());
        let unchanged = scheduler.get("s").commands;
        assert_eq!(unchanged[0].next_run, Some(5_000));
        assert_eq!(
            unchanged[0].last_run.as_ref().map(|run| run.outcome),
            Some(RunOutcome::Success)
        );

        let mut edited = original.clone();
        edited.commands[0].command = "list".to_string();
        scheduler.replace("s", edited);
        let changed = scheduler.get("s").commands;
        assert_eq!(changed[0].next_run, None);
        assert_eq!(
            changed[0].last_run.as_ref().map(|run| run.outcome),
            Some(RunOutcome::Success),
            "editing the command keeps its history"
        );

        let mut retimed = original.clone();
        retimed.commands[0].mode = CommandMode::Daily { hour: 4, minute: 0 };
        scheduler.replace("s", retimed);
        assert_eq!(scheduler.get("s").commands[0].next_run, None);
    }

    #[test]
    fn schedules_round_trip_with_next_run_and_last_outcome() {
        let schedules = ServerSchedules {
            backup: BackupPolicy {
                interval_minutes: 30,
                retention: 3,
                next_run: Some(12345),
                last_run: Some(LastRun {
                    at: 12000,
                    outcome: RunOutcome::Warning,
                    detail: "cleanup failed".to_string(),
                }),
                ..Default::default()
            },
            restart: RestartPolicy {
                mode: RestartMode::Daily {
                    hour: 4,
                    minute: 15,
                },
                next_run: Some(99999),
                warned: vec![60],
                last_run: Some(LastRun {
                    at: 80000,
                    outcome: RunOutcome::Success,
                    detail: "Restart requested".to_string(),
                }),
                ..Default::default()
            },
            commands: vec![CommandTask {
                id: 6,
                command: "save-all".to_string(),
                mode: CommandMode::Daily {
                    hour: 3,
                    minute: 30,
                },
                next_run: Some(77777),
                last_run: Some(LastRun {
                    at: 70000,
                    outcome: RunOutcome::Failed,
                    detail: "Not sent: save-all".to_string(),
                }),
            }],
            ..Default::default()
        };
        let json = serde_json::to_string(&schedules).unwrap();
        let restored: ServerSchedules = serde_json::from_str(&json).unwrap();
        assert_eq!(restored, schedules);
    }

    #[test]
    fn scheduler_normalizes_loaded_timers_with_one_rule_and_resolves_legacy_requested() {
        let now = 1_000;
        let mut scheduler = Scheduler::default();
        scheduler.insert_loaded(
            "stale".to_string(),
            ServerSchedules {
                backup: BackupPolicy {
                    interval_minutes: 15,
                    retention: 2,
                    next_run: Some(now),
                    last_run: Some(LastRun {
                        at: 900,
                        outcome: RunOutcome::Success,
                        detail: "kept".to_string(),
                    }),
                    ..Default::default()
                },
                restart: RestartPolicy {
                    mode: RestartMode::EveryHours { hours: 1 },
                    next_run: Some(now + 500),
                    warned: vec![60],
                    last_run: Some(LastRun {
                        at: 800,
                        outcome: RunOutcome::Requested,
                        detail: "Restart requested (Every hour)".to_string(),
                    }),
                    ..Default::default()
                },
                commands: Vec::new(),
                ..Default::default()
            },
        );
        scheduler.insert_loaded(
            "future".to_string(),
            ServerSchedules {
                backup: BackupPolicy {
                    interval_minutes: 15,
                    next_run: Some(now + 5_000),
                    ..Default::default()
                },
                restart: RestartPolicy {
                    mode: RestartMode::EveryHours { hours: 1 },
                    next_run: Some(now + 5_000),
                    ..Default::default()
                },
                commands: Vec::new(),
                ..Default::default()
            },
        );

        assert!(scheduler.normalize(now));
        let stale = scheduler.get("stale");
        assert_eq!(stale.backup.next_run, None);
        assert_eq!(
            stale.backup.last_run.as_ref().map(|run| run.outcome),
            Some(RunOutcome::Success),
            "normalizing a missed timer must keep historical outcomes"
        );
        assert_eq!(stale.restart.next_run, Some(now + 500));
        assert_eq!(stale.restart.warned, vec![60]);
        assert_eq!(
            stale.restart.last_run.as_ref().map(|run| run.outcome),
            Some(RunOutcome::Unknown),
            "a legacy stuck Requested record is resolved on load"
        );
        assert!(stale
            .restart
            .last_run
            .as_ref()
            .unwrap()
            .detail
            .contains("completion was never recorded"));
        let future = scheduler.get("future");
        assert_eq!(future.backup.next_run, Some(now + 5_000));
        assert_eq!(future.restart.next_run, Some(now + 5_000));
        assert!(!scheduler.normalize(now), "normalization is idempotent");

        assert!(scheduler.normalize(now + 500));
        assert_eq!(scheduler.get("stale").restart.next_run, None);
    }

    #[test]
    fn scheduler_policy_replacement_keeps_only_still_valid_timers() {
        let mut scheduler = Scheduler::default();
        let original = ServerSchedules {
            backup: BackupPolicy {
                interval_minutes: 15,
                retention: 2,
                next_run: Some(5_000),
                last_run: Some(LastRun {
                    at: 4_000,
                    outcome: RunOutcome::Success,
                    detail: "saved".to_string(),
                }),
                ..Default::default()
            },
            restart: RestartPolicy {
                mode: RestartMode::EveryHours { hours: 1 },
                next_run: Some(9_000),
                warned: vec![60],
                last_run: Some(LastRun {
                    at: 8_000,
                    outcome: RunOutcome::Aborted,
                    detail: "not running".to_string(),
                }),
                ..Default::default()
            },
            commands: Vec::new(),
            ..Default::default()
        };
        scheduler.insert_loaded("s".to_string(), original.clone());

        scheduler.replace("s", original.clone());
        let unchanged = scheduler.get("s");
        assert_eq!(unchanged.backup.next_run, Some(5_000));
        assert_eq!(unchanged.restart.next_run, Some(9_000));
        assert_eq!(unchanged.restart.warned, vec![60]);

        let mut interval = original.clone();
        interval.backup.interval_minutes = 30;
        interval.backup.retention = 0;
        scheduler.replace("s", interval);
        let changed = scheduler.get("s");
        assert_eq!(changed.backup.next_run, None);
        assert_eq!(changed.backup.retention, 1);
        assert_eq!(
            changed.restart.next_run,
            Some(9_000),
            "an unrelated policy edit must not disarm the restart"
        );
        assert_eq!(
            changed.backup.last_run.as_ref().map(|run| run.outcome),
            Some(RunOutcome::Success)
        );
        assert_eq!(
            changed.restart.last_run.as_ref().map(|run| run.outcome),
            Some(RunOutcome::Aborted)
        );

        let mut mode = changed.clone();
        mode.restart.mode = RestartMode::EveryHours { hours: 2 };
        mode.restart.next_run = Some(20_000);
        scheduler.replace("s", mode);
        assert_eq!(scheduler.get("s").restart.next_run, None);
        assert!(scheduler.get("s").restart.warned.is_empty());

        let mut warnings = scheduler.get("s");
        warnings.restart.next_run = Some(30_000);
        warnings.restart.warned = vec![300];
        warnings.restart.warn_seconds = vec![300, 60];
        scheduler.replace("s", warnings);
        assert_eq!(scheduler.get("s").restart.next_run, None);
        assert!(scheduler.get("s").restart.warned.is_empty());
    }

    #[test]
    fn scheduler_advances_actions_once_and_records_the_completed_restart_outcome() {
        let now = 10_000;
        let mut scheduler = Scheduler::default();
        scheduler.insert_loaded(
            "s".to_string(),
            ServerSchedules {
                backup: BackupPolicy {
                    interval_minutes: 15,
                    retention: 3,
                    next_run: Some(now),
                    ..Default::default()
                },
                restart: RestartPolicy {
                    mode: RestartMode::EveryHours { hours: 1 },
                    warn_seconds: vec![10],
                    next_run: Some(now + 10),
                    ..Default::default()
                },
                commands: Vec::new(),
                ..Default::default()
            },
        );

        let tick = scheduler.advance(now, &[("s".to_string(), true)]);
        assert!(tick.changed);
        assert_eq!(
            tick.actions,
            vec![
                ScheduleAction::Backup {
                    server_id: "s".to_string(),
                    keep: 3,
                    keep_days: 0,
                },
                ScheduleAction::Say {
                    server_id: "s".to_string(),
                    command: "say Server restarting in 10 seconds".to_string()
                }
            ]
        );
        let armed = scheduler.get("s");
        assert_eq!(armed.backup.next_run, Some(now + 15 * 60));
        assert_eq!(armed.restart.next_run, Some(now + 10));
        assert_eq!(armed.restart.warned, vec![10]);

        let tick = scheduler.advance(now + 10, &[("s".to_string(), true)]);
        assert_eq!(
            tick.actions,
            vec![ScheduleAction::Restart {
                server_id: "s".to_string()
            }]
        );
        assert!(
            scheduler.get("s").restart.last_run.is_none(),
            "no outcome is invented before the App executes the stop"
        );
        assert_eq!(
            scheduler.get("s").restart.next_run,
            Some(now + 10 + 3_600),
            "the scheduler re-arms a fresh future timer before returning the action"
        );
        assert!(
            scheduler
                .advance(now + 10, &[("s".to_string(), true)])
                .actions
                .is_empty(),
            "the advanced timer cannot fire the same restart twice"
        );

        scheduler.record_restart("s", now + 10, RestartResult::Completed);
        let last = scheduler.get("s").restart.last_run.unwrap();
        assert_eq!(last.outcome, RunOutcome::Success);
        assert!(last.detail.contains("Relaunch not observed"));
    }

    #[test]
    fn scheduler_records_aborted_and_failed_restart_outcomes() {
        let now = 20_000;
        let mut scheduler = Scheduler::default();
        scheduler.insert_loaded(
            "s".to_string(),
            ServerSchedules {
                restart: RestartPolicy {
                    mode: RestartMode::EveryHours { hours: 1 },
                    next_run: Some(now),
                    ..Default::default()
                },
                ..Default::default()
            },
        );

        let aborted_tick = scheduler.advance(now, &[("s".to_string(), true)]);
        assert_eq!(
            aborted_tick.actions,
            vec![ScheduleAction::Restart {
                server_id: "s".to_string()
            }]
        );
        scheduler.record_restart("s", now, RestartResult::AbortedNotRunning);
        let aborted = scheduler.get("s").restart;
        assert_eq!(
            aborted.last_run.as_ref().unwrap().outcome,
            RunOutcome::Aborted
        );
        assert_eq!(
            aborted.last_run.as_ref().unwrap().detail,
            "Restart aborted: server was not Running"
        );
        let next = aborted.next_run.expect("a fresh timer is always re-armed");

        let failed_tick = scheduler.advance(next, &[("s".to_string(), true)]);
        assert_eq!(
            failed_tick.actions,
            vec![ScheduleAction::Restart {
                server_id: "s".to_string()
            }]
        );
        scheduler.record_restart(
            "s",
            next,
            RestartResult::Failed("console unavailable".into()),
        );
        let failed = scheduler.get("s").restart.last_run.unwrap();
        assert_eq!(failed.outcome, RunOutcome::Failed);
        assert_eq!(failed.detail, "console unavailable");
        assert_ne!(failed.outcome, RunOutcome::Requested);
    }

    #[test]
    fn scheduler_never_catches_up_a_timer_missed_while_stopped() {
        let now = 50_000;
        let mut scheduler = Scheduler::default();
        scheduler.insert_loaded(
            "s".to_string(),
            ServerSchedules {
                backup: BackupPolicy {
                    interval_minutes: 15,
                    next_run: Some(now),
                    ..Default::default()
                },
                restart: RestartPolicy {
                    mode: RestartMode::EveryHours { hours: 1 },
                    next_run: Some(now),
                    warned: vec![60],
                    ..Default::default()
                },
                commands: Vec::new(),
                ..Default::default()
            },
        );

        let stopped = scheduler.advance(now, &[("s".to_string(), false)]);
        assert!(stopped.actions.is_empty());
        let cleared = scheduler.get("s");
        assert_eq!(cleared.backup.next_run, None);
        assert_eq!(cleared.restart.next_run, None);
        assert!(cleared.restart.warned.is_empty());

        let running = scheduler.advance(now, &[("s".to_string(), true)]);
        assert!(running.actions.is_empty(), "missed work is not caught up");
        let fresh = scheduler.get("s");
        assert_eq!(fresh.backup.next_run, Some(now + 15 * 60));
        assert_eq!(fresh.restart.next_run, Some(now + 3_600));
    }

    fn task_fixture(kind: TaskKind, command: &str, schedule: TaskSchedule) -> ScheduledTask {
        ScheduledTask {
            id: 7,
            kind,
            command: command.to_string(),
            schedule,
            enabled: true,
            next_run: None,
            last_run: None,
        }
    }

    #[test]
    fn task_tick_arms_every_minutes_daily_and_fires_exactly_once() {
        let now = 1_000_000;
        let mut tasks = vec![
            task_fixture(
                TaskKind::Command,
                "say hello",
                TaskSchedule::EveryMinutes { minutes: 15 },
            ),
            task_fixture(
                TaskKind::Restart,
                "",
                TaskSchedule::Daily {
                    hour: 4,
                    minute: 30,
                },
            ),
            task_fixture(
                TaskKind::Backup,
                "",
                TaskSchedule::EveryMinutes { minutes: 60 },
            ),
        ];
        tasks[1].id = 8;
        tasks[2].id = 9;

        assert!(tick_tasks(&mut tasks, now, false).is_empty());
        assert!(tasks.iter().all(|task| task.next_run.is_none()));

        assert!(tick_tasks(&mut tasks, now, true).is_empty());
        assert_eq!(tasks[0].next_run, Some(now + 15 * 60));
        let daily = tasks[1].next_run.unwrap();
        assert!(daily > now);
        assert_eq!(tasks[2].next_run, Some(now + 60 * 60));

        let due = tick_tasks(&mut tasks, now + 15 * 60, true);
        assert_eq!(due, vec![(7, TaskKind::Command, "say hello".to_string())]);
        assert_eq!(tasks[0].next_run, Some(now + 30 * 60));
        assert!(tick_tasks(&mut tasks, now + 15 * 60, true).is_empty());

        let daily_due = tick_tasks(&mut tasks, daily, true);
        assert!(
            daily_due.iter().any(|(id, kind, command)| *id == 8
                && *kind == TaskKind::Restart
                && command.is_empty()),
            "the daily restart fires at its local time: {daily_due:?}"
        );
        assert!(tasks[1].next_run.unwrap() > daily);
    }

    #[test]
    fn task_tick_skips_disabled_and_empty_command_and_drops_missed_time() {
        let now = 2_000_000;
        let mut tasks = vec![
            task_fixture(
                TaskKind::Command,
                "save-all",
                TaskSchedule::EveryMinutes { minutes: 5 },
            ),
            task_fixture(
                TaskKind::Backup,
                "",
                TaskSchedule::EveryMinutes { minutes: 5 },
            ),
        ];
        tasks[0].enabled = false;
        tasks[0].next_run = Some(now - 600);
        tasks[1].id = 8;
        tasks[1].next_run = Some(now - 600);

        let due = tick_tasks(&mut tasks, now, false);
        assert!(due.is_empty(), "a stopped server does not catch up");
        assert_eq!(tasks[0].next_run, None, "disabled is disarmed");
        assert_eq!(tasks[1].next_run, None, "missed time is dropped");

        tasks[1].next_run = Some(now);
        let due = tick_tasks(&mut tasks, now, true);
        assert_eq!(due, vec![(8, TaskKind::Backup, String::new())]);
        assert_eq!(tasks[1].next_run, Some(now + 5 * 60));

        tasks[1].enabled = false;
        tasks[1].next_run = Some(now + 300);
        assert!(tick_tasks(&mut tasks, now + 300, true).is_empty());
        assert_eq!(tasks[1].next_run, None, "turning off disarms");

        let mut blank = vec![task_fixture(
            TaskKind::Command,
            "   ",
            TaskSchedule::EveryMinutes { minutes: 5 },
        )];
        assert!(tick_tasks(&mut blank, now, true).is_empty());
        assert_eq!(blank[0].next_run, None);
    }

    #[test]
    fn task_replace_requires_explicit_disarm_and_keeps_history_and_ids() {
        let now = 3_000_000;
        let mut scheduler = Scheduler::default();
        let original = ServerSchedules {
            tasks: vec![task_fixture(
                TaskKind::Command,
                "say tick",
                TaskSchedule::EveryMinutes { minutes: 10 },
            )],
            ..Default::default()
        };
        scheduler.insert_loaded("s".to_string(), original.clone());
        let statuses = vec![("s".to_string(), true)];
        scheduler.advance_tasks(now, &statuses);
        scheduler.record_task(
            "s",
            7,
            now,
            RunOutcome::Success,
            "Command sent: say tick".to_string(),
            false,
        );
        let armed = scheduler.get("s");
        let next_run = armed.tasks[0].next_run;
        assert_eq!(next_run, Some(now + 10 * 60));

        scheduler.replace("s", armed.clone());
        assert_eq!(scheduler.get("s").tasks[0].next_run, next_run);
        assert_eq!(scheduler.get("s").task_runs.len(), 1);

        let mut edited = armed.clone();
        edited.tasks[0].schedule = TaskSchedule::EveryMinutes { minutes: 20 };
        scheduler.replace("s", edited);
        let updated = scheduler.get("s");
        assert_eq!(updated.tasks[0].next_run, None, "changed timing disarms");
        assert_eq!(
            updated.tasks[0].last_run.as_ref().unwrap().outcome,
            RunOutcome::Success
        );
        assert_eq!(
            updated.task_runs.len(),
            1,
            "history belongs to the scheduler"
        );

        let mut disabled = armed;
        disabled.tasks[0].enabled = false;
        scheduler.replace("s", disabled);
        assert_eq!(scheduler.get("s").tasks[0].next_run, None);

        let mut added = scheduler.get("s");
        added.tasks[0].enabled = true;
        added.tasks.push(ScheduledTask {
            id: 0,
            kind: TaskKind::Backup,
            command: String::new(),
            schedule: TaskSchedule::EveryMinutes { minutes: 30 },
            enabled: true,
            next_run: None,
            last_run: None,
        });
        scheduler.replace("s", added);
        let stored = scheduler.get("s");
        assert_eq!(stored.tasks[0].id, 7);
        assert!(stored.tasks[1].id > 7, "new tasks get a fresh id");
        assert_eq!(stored.task_runs.len(), 1);
    }

    #[test]
    fn task_record_keeps_last_run_and_caps_short_history() {
        let mut scheduler = Scheduler::default();
        scheduler.insert_loaded(
            "s".to_string(),
            ServerSchedules {
                tasks: vec![task_fixture(
                    TaskKind::Command,
                    "save-all",
                    TaskSchedule::EveryMinutes { minutes: 5 },
                )],
                ..Default::default()
            },
        );
        for index in 0..(MAX_TASK_RUNS + 3) {
            scheduler.record_task(
                "s",
                7,
                100 + index as i64,
                RunOutcome::Failed,
                format!("run {index}"),
                index % 2 == 1,
            );
        }
        let stored = scheduler.get("s");
        assert_eq!(stored.task_runs.len(), MAX_TASK_RUNS);
        assert_eq!(stored.task_runs[0].at, 103);
        assert_eq!(
            stored.task_runs.last().unwrap().at,
            100 + (MAX_TASK_RUNS + 2) as i64
        );
        assert_eq!(stored.task_runs.last().unwrap().label, "Command: save-all");
        assert!(!stored.task_runs.last().unwrap().manual);
        let last = stored.tasks[0].last_run.as_ref().unwrap();
        assert_eq!(last.outcome, RunOutcome::Failed);
        assert_eq!(last.detail, format!("run {}", MAX_TASK_RUNS + 2));
    }

    #[test]
    fn scheduler_advance_tasks_returns_task_action_and_does_not_consume_old_timers() {
        let now = 4_000_000;
        let mut scheduler = Scheduler::default();
        scheduler.insert_loaded(
            "s".to_string(),
            ServerSchedules {
                tasks: vec![task_fixture(
                    TaskKind::Backup,
                    "",
                    TaskSchedule::EveryMinutes { minutes: 30 },
                )],
                ..Default::default()
            },
        );
        let statuses = vec![("s".to_string(), true)];
        let armed = scheduler.advance_tasks(now, &statuses);
        assert!(armed.actions.is_empty());
        assert!(armed.changed, "arming the timer is persisted");
        let next = scheduler.get("s").tasks[0].next_run.unwrap();
        assert_eq!(next, now + 30 * 60);

        let policy = BackupPolicy::default();
        let tick = scheduler.advance_tasks(next, &statuses);
        assert!(tick.changed);
        assert_eq!(
            tick.actions,
            vec![ScheduleAction::Task {
                server_id: "s".to_string(),
                task_id: 7,
                kind: TaskKind::Backup,
                command: String::new(),
                keep: policy.retention.max(1),
                keep_days: policy.retention_days,
            }]
        );
    }
}
