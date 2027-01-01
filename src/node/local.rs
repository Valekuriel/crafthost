//! In-process node implementation. Every operation calls the existing server
//! modules from this single place.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use base64::Engine as _;

use crate::backup::{self, RestoreOutcome};
use crate::files::{self, InstallPlan};
use crate::java_cleanup;
use crate::java_runtime::{self, Prepared};
use crate::node::identity::NodeIdentity;
use crate::node::protocol::{
    CleanupJavaRequest, ConsoleLine, FileChunk, InstallJavaRequest, NodeReply, NodeRequest,
    NodeStats, ProvisionRequest, ProvisionResult, CONSOLE_REPLAY_LINES,
};
use crate::node::Node;
use crate::runtime::Runtime;

pub struct LocalNode {
    identity: RwLock<NodeIdentity>,
    ctx: egui::Context,
    state_root: PathBuf,
    data_root: PathBuf,
    runtimes: Mutex<HashMap<String, Runtime>>,
    usage_cpu: Mutex<HashMap<String, (Instant, u64)>>,
    usage_disk: Mutex<HashMap<String, (Instant, Option<u64>)>>,
}

impl LocalNode {
    pub fn new(ctx: &egui::Context, identity: NodeIdentity, state_root: PathBuf) -> Self {
        Self::with_data_root(ctx, identity, state_root.clone(), state_root)
    }

    /// Builds a node whose destructive node operations are limited to
    /// `data_root`. A standalone agent sets this to its own data folder.
    pub fn with_data_root(
        ctx: &egui::Context,
        identity: NodeIdentity,
        state_root: PathBuf,
        data_root: PathBuf,
    ) -> Self {
        Self {
            identity: RwLock::new(identity),
            ctx: egui::Context::clone(ctx),
            state_root,
            data_root,
            runtimes: Mutex::new(HashMap::new()),
            usage_cpu: Mutex::new(HashMap::new()),
            usage_disk: Mutex::new(HashMap::new()),
        }
    }

    fn with_runtime<T>(&self, id: &str, use_runtime: impl FnOnce(&Runtime) -> T) -> Option<T> {
        let runtimes = self.runtimes.lock().unwrap_or_else(|e| e.into_inner());
        runtimes.get(id).map(use_runtime)
    }

    /// Finds a saved server process that is still alive but has no runtime
    /// handle in this node instance (for example after a panel restart). Stale
    /// state files whose process is gone are removed so the server reads as
    /// stopped.
    fn untracked_process(
        &self,
        server_id: &str,
    ) -> Option<crate::process_state::ServerProcessState> {
        let state = crate::process_state::load_from(&self.state_root, server_id)
            .ok()
            .flatten()?;
        if state.id != server_id {
            return None;
        }
        match crate::process_state::check(&state) {
            crate::process_state::ProcessCheck::Alive => Some(state),
            _ => {
                crate::process_state::remove_in(&self.state_root, server_id);
                None
            }
        }
    }
}

impl Node for LocalNode {
    fn set_identity(&self, identity: NodeIdentity) {
        *self.identity.write().unwrap_or_else(|e| e.into_inner()) = identity;
    }

    fn attach_runtime(&self, server_id: &str, runtime: Runtime) {
        let mut runtimes = self.runtimes.lock().unwrap_or_else(|e| e.into_inner());
        runtimes.insert(server_id.to_string(), runtime);
    }

    fn execute(&self, request: NodeRequest) -> Result<NodeReply, String> {
        match request {
            NodeRequest::Identity => Ok(NodeReply::Identity(
                self.identity
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone(),
            )),
            NodeRequest::Health => Ok(NodeReply::Health(crate::node::NodeHealthInfo {
                agent_version: crate::version::VERSION.to_string(),
                protocol_version: crate::node::PROTOCOL_VERSION,
            })),
            NodeRequest::Start(request) => {
                let mut runtimes = self.runtimes.lock().unwrap_or_else(|e| e.into_inner());
                let active = runtimes
                    .get(&request.config.id)
                    .is_some_and(|runtime| runtime.live_status().is_active());
                if !active && self.untracked_process(&request.config.id).is_some() {
                    return Err(format!(
                        "{} is already running (untracked). Stop the existing process before starting it again.",
                        request.config.name
                    ));
                }
                let runtime = runtimes
                    .entry(request.config.id.clone())
                    .or_insert_with(|| Runtime::with_state_dir(&self.ctx, self.state_root.clone()));
                runtime.start(
                    &request.config,
                    &request.java,
                    request.java_major,
                    request.port,
                )?;
                Ok(NodeReply::Unit)
            }
            NodeRequest::Stop { server_id } => {
                if let Some(outcome) = self.with_runtime(&server_id, Runtime::stop) {
                    return Ok(NodeReply::Stopped(outcome));
                }
                if let Some(state) = self.untracked_process(&server_id) {
                    let stopped = crate::process_state::terminate(&state);
                    if stopped {
                        crate::process_state::remove_in(&self.state_root, &server_id);
                        return Ok(NodeReply::Stopped(crate::runtime::StopOutcome::Sent));
                    }
                    return Ok(NodeReply::Stopped(crate::runtime::StopOutcome::Failed(
                        "could not stop the untracked server process".to_string(),
                    )));
                }
                Ok(NodeReply::Stopped(crate::runtime::StopOutcome::NotRunning))
            }
            NodeRequest::Kill { server_id } => {
                if let Some(runtime) = self
                    .runtimes
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&server_id)
                {
                    runtime.kill();
                }
                Ok(NodeReply::Unit)
            }
            NodeRequest::Command { server_id, command } => {
                let delivered = self
                    .with_runtime(&server_id, |runtime| runtime.send(&command))
                    .unwrap_or(false);
                Ok(NodeReply::Delivered(delivered))
            }
            NodeRequest::CommandAndWait { server_id, command } => {
                let confirmed = self
                    .with_runtime(&server_id, |runtime| {
                        runtime.send_whitelist_and_wait(&command)
                    })
                    .flatten();
                Ok(NodeReply::Confirmed(confirmed))
            }
            NodeRequest::Status { server_id } => {
                let status = match self.with_runtime(&server_id, Runtime::live_status) {
                    Some(status) => status,
                    None if self.untracked_process(&server_id).is_some() => {
                        crate::runtime::Status::RunningUntracked
                    }
                    None => crate::runtime::Status::Stopped,
                };
                Ok(NodeReply::Status(status))
            }
            NodeRequest::Console {
                server_id,
                after_seq,
            } => {
                let answer = self.with_runtime(&server_id, |runtime| {
                    let g = runtime.shared.lock();
                    let lines: Vec<ConsoleLine> = g
                        .logs
                        .iter()
                        .map(|line| ConsoleLine {
                            seq: line.seq,
                            kind: line.kind,
                            text: line.text.clone(),
                        })
                        .collect();
                    // Serve only the short replay tail. A cursor outside that
                    // window is stale (a reconnected panel or a restarted
                    // runtime), so answer with a reset frame and the tail.
                    let skip = lines.len().saturating_sub(CONSOLE_REPLAY_LINES);
                    let replay: Vec<ConsoleLine> = lines[skip..].to_vec();
                    let first_seq = replay.first().map(|line| line.seq).unwrap_or(0);
                    let last_seq = replay.last().map(|line| line.seq).unwrap_or(0);
                    let reset = after_seq > 0 && (after_seq > last_seq || after_seq < first_seq);
                    let selected: Vec<ConsoleLine> = if after_seq == 0 || reset {
                        replay
                    } else {
                        replay
                            .into_iter()
                            .filter(|line| line.seq > after_seq)
                            .collect()
                    };
                    let cursor = selected.last().map(|line| line.seq).unwrap_or(if reset {
                        0
                    } else {
                        after_seq.min(last_seq)
                    });
                    (selected, cursor, reset)
                });
                let (lines, cursor, reset) = answer.unwrap_or((Vec::new(), 0, false));
                Ok(NodeReply::Console {
                    lines,
                    cursor,
                    reset,
                })
            }
            NodeRequest::ServerUsage {
                server_id,
                server_dir,
            } => {
                let untracked = self.untracked_process(&server_id);
                let pid = self
                    .with_runtime(&server_id, |runtime| runtime.pid())
                    .flatten()
                    .or_else(|| untracked.as_ref().map(|state| state.pid));
                let usage = pid.and_then(crate::resources::process_usage);
                let ram_bytes = usage.map(|(_, ram)| ram);
                let now = Instant::now();
                let cpu_percent = match usage.map(|(ticks, _)| ticks) {
                    Some(ticks) => {
                        let mut samples = self.usage_cpu.lock().unwrap_or_else(|e| e.into_inner());
                        let previous = samples.insert(server_id.clone(), (now, ticks));
                        previous.and_then(|(last_at, last_ticks)| {
                            crate::resources::process_percent(
                                ticks.saturating_sub(last_ticks),
                                now.saturating_duration_since(last_at),
                            )
                        })
                    }
                    None => {
                        self.usage_cpu
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .remove(&server_id);
                        None
                    }
                };
                let disk_bytes = {
                    let cached = self
                        .usage_disk
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get(&server_id)
                        .copied()
                        .filter(|(at, _)| at.elapsed() < Duration::from_secs(30));
                    match cached {
                        Some((_, bytes)) => bytes,
                        None => {
                            let bytes = crate::resources::folder_size(&server_dir);
                            self.usage_disk
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .insert(server_id.clone(), (now, bytes));
                            bytes
                        }
                    }
                };
                let (players_online, uptime_seconds) = self
                    .with_runtime(&server_id, |runtime| {
                        let g = runtime.shared.lock();
                        if !g.status.is_active() {
                            return (None, None);
                        }
                        let players = g.online_count;
                        let uptime = if let Some(started) = g.started_unix_ms {
                            Some(
                                crate::process_state::unix_ms()
                                    .saturating_sub(started)
                                    .checked_div(1000)
                                    .unwrap_or(0),
                            )
                        } else {
                            g.started_at.map(|at| at.elapsed().as_secs())
                        };
                        (players, uptime)
                    })
                    .unwrap_or_else(|| {
                        let uptime = untracked.as_ref().and_then(|state| {
                            (state.started_unix_ms > 0).then(|| {
                                crate::process_state::unix_ms()
                                    .saturating_sub(state.started_unix_ms)
                                    .checked_div(1000)
                                    .unwrap_or(0)
                            })
                        });
                        (None, uptime)
                    });
                Ok(NodeReply::ServerUsage(crate::node::ServerUsageInfo {
                    ram_bytes,
                    disk_bytes,
                    cpu_percent,
                    players_online,
                    uptime_seconds,
                }))
            }
            NodeRequest::Players { server_id } => {
                let answer = self.with_runtime(&server_id, |runtime| {
                    let g = runtime.shared.lock();
                    (g.players.clone(), g.online_count, g.refused.clone())
                });
                let (players, online_count, refused) =
                    answer.unwrap_or((Vec::new(), None, Vec::new()));
                Ok(NodeReply::Players {
                    players,
                    online_count,
                    refused,
                })
            }
            NodeRequest::ListFiles { root, relative } => {
                files::list_directory(&root, &relative).map(NodeReply::Files)
            }
            NodeRequest::ReadFile { root, relative } => {
                files::read_text(&root, &relative).map(NodeReply::Text)
            }
            NodeRequest::WriteFile {
                root,
                relative,
                original,
                text,
            } => {
                files::write_text_checked(&root, &relative, &original, &text)?;
                Ok(NodeReply::Unit)
            }
            NodeRequest::WriteProperties { dir, properties } => {
                properties
                    .save(&dir)
                    .map_err(|error| format!("could not write server.properties: {error:#}"))?;
                Ok(NodeReply::Unit)
            }
            NodeRequest::CreateFolder {
                root,
                relative,
                name,
            } => files::create_directory(&root, &relative, &name).map(NodeReply::Path),
            NodeRequest::RenameEntry {
                root,
                relative,
                new_name,
            } => files::rename_entry(&root, &relative, &new_name).map(NodeReply::Path),
            NodeRequest::DeleteFile { root, relative } => {
                files::delete_entry(&root, &relative)?;
                Ok(NodeReply::Unit)
            }
            NodeRequest::ExtractZip {
                root,
                relative,
                destination,
            } => files::extract_zip(&root, &relative, &destination).map(NodeReply::Extracted),
            NodeRequest::InstallFile(request) => {
                let plan = InstallPlan {
                    root: request.root,
                    source: request.source,
                    relative: request.relative,
                    destination_kind: request.destination,
                    overwrite: request.overwrite,
                };
                files::copy_install(&plan, &mut |_, _| {}).map_err(|error| error.to_string())?;
                Ok(NodeReply::Unit)
            }
            NodeRequest::InstallModrinth(request) => {
                let result = crate::node::content::install_modrinth(
                    &request,
                    &AtomicBool::new(false),
                    &mut |_, _| {},
                )?;
                Ok(NodeReply::ModrinthInstalled(result))
            }
            NodeRequest::FileDownload {
                root,
                relative,
                offset,
                max_bytes,
            } => {
                let (data, total, eof) = files::read_chunk(&root, &relative, offset, max_bytes)?;
                Ok(NodeReply::FileChunk(FileChunk {
                    offset,
                    total,
                    data: base64::engine::general_purpose::STANDARD.encode(data),
                    eof,
                }))
            }
            NodeRequest::FileUpload(request) => {
                let data = base64::engine::general_purpose::STANDARD
                    .decode(request.data.as_bytes())
                    .map_err(|_| "The upload chunk is not valid base64.".to_string())?;
                let size = files::write_chunk(
                    &request.root,
                    &request.relative,
                    &request.upload_id,
                    request.offset,
                    &data,
                    request.total,
                    request.last,
                )?;
                Ok(NodeReply::FileWritten(size))
            }
            NodeRequest::Provision(request) => {
                let result = self.provision(request, &AtomicBool::new(false), &mut |_, _| {})?;
                Ok(NodeReply::Provisioned(result))
            }
            NodeRequest::MigrateServer(request) => {
                let runner: crate::loader::InstallerRunner = Arc::new(crate::loader::run_installer);
                let context = crate::migration::SwitchContext {
                    java: request.java.clone(),
                    installer_runner: &runner,
                    modrinth_base: &request.modrinth_base,
                    app_data: Path::new(""),
                    server_id: "",
                    records: Some(&request.records),
                };
                let report = crate::migration::migrate_cancellable(
                    &request.dir,
                    &request.jar_name,
                    &request.source_version,
                    request.source_software,
                    &request.target_version,
                    request.software,
                    &context,
                    Arc::new(AtomicBool::new(false)),
                    &mut |_, _| {},
                )
                .map_err(|error| format!("{error:#}"))?;
                Ok(NodeReply::Migrated(Box::new(report)))
            }
            NodeRequest::CrashExplanation { server_dir } => {
                Ok(NodeReply::Crash(crate::crash::explain(&server_dir)))
            }
            NodeRequest::DeleteServerFolder { server_dir } => {
                crate::node::cleanup::delete_server_folder(&self.data_root, &server_dir)?;
                Ok(NodeReply::Unit)
            }
            NodeRequest::EnsureServerFolder { dir } => {
                crate::files::ensure_empty_folder(&dir)?;
                Ok(NodeReply::Unit)
            }
            NodeRequest::NodeStats => Ok(NodeReply::Stats(crate::node::stats::collect(
                &self.state_root,
            ))),
            NodeRequest::ListBackups { server_dir } => {
                Ok(NodeReply::Backups(backup::list(&server_dir)))
            }
            NodeRequest::CreateBackup(request) => backup::create(
                &request.server_dir,
                &request.context,
                &request.level,
                request.world_only,
                request.reason,
            )
            .map(NodeReply::BackupCreated)
            .map_err(|error| format!("{error:#}")),
            NodeRequest::RestoreBackup(request) => self
                .restore_backup_with_progress(request, &mut |_, _| {})
                .map(NodeReply::Restored),
            NodeRequest::DeleteBackup { path } => {
                backup::delete(&path).map_err(|error| format!("{error:#}"))?;
                Ok(NodeReply::Unit)
            }
            NodeRequest::PruneBackups(request) => Ok(NodeReply::PruneOutcome(
                backup::apply_retention_logged(&request.server_dir, request.retention, request.now),
            )),
            NodeRequest::ScanJava { servers } => Ok(NodeReply::JavaInstalls(
                java_runtime::scan_available(&servers),
            )),
            NodeRequest::JavaInventory { servers } => Ok(NodeReply::JavaEntries(
                java_runtime::runtime_inventory(&servers),
            )),
            NodeRequest::ServerJavaRuntime { server } => Ok(NodeReply::JavaRuntime(
                java_runtime::server_runtime(&server),
            )),
            NodeRequest::InstallJava(request) => {
                let path = self.install_java(request, &AtomicBool::new(false), &mut |_, _| {})?;
                Ok(NodeReply::JavaPath(path))
            }
            NodeRequest::RemoveSharedJava { major } => {
                java_runtime::remove_shared_runtime(major).map(NodeReply::Bytes)
            }
            NodeRequest::RemoveServerJava { server } => {
                java_runtime::remove_server_runtime(&server).map(NodeReply::Bytes)
            }
            NodeRequest::InspectJava { root, major } => {
                Ok(NodeReply::JavaRuntime(java_runtime::inspect(&root, major)))
            }
            NodeRequest::VerifyJava { root, major, quick } => {
                let verified = if quick {
                    java_runtime::verify_quick(&root, major)
                } else {
                    java_runtime::verify(&root, major)
                };
                verified.map(NodeReply::VerifiedJava)
            }
            NodeRequest::AllServerJavaRuntimes { servers } => Ok(NodeReply::ServerJavaRuntimes(
                java_runtime::all_server_runtimes(&servers),
            )),
            NodeRequest::SharedJavaRuntimes => Ok(NodeReply::SharedJavaRuntimes(
                java_runtime::shared_runtimes(),
            )),
            NodeRequest::SharedUnverifiedJava => Ok(NodeReply::SharedUnverifiedJava(
                java_runtime::shared_unverified(),
            )),
            NodeRequest::NormalizeSchedules { mut schedules, now } => {
                let changed = schedules.normalize(now);
                Ok(NodeReply::Schedules {
                    schedules,
                    changed,
                    actions: Vec::new(),
                })
            }
            NodeRequest::ReplaceSchedule {
                mut schedules,
                id,
                next,
            } => {
                schedules.replace(&id, next);
                Ok(NodeReply::Schedules {
                    schedules,
                    changed: true,
                    actions: Vec::new(),
                })
            }
            NodeRequest::AdvanceSchedules {
                mut schedules,
                now,
                statuses,
            } => {
                let tick = schedules.advance(now, &statuses);
                Ok(NodeReply::Schedules {
                    schedules,
                    changed: tick.changed,
                    actions: tick.actions,
                })
            }
            NodeRequest::RecordBackupSchedule {
                mut schedules,
                id,
                at,
                outcome,
                detail,
            } => {
                schedules.record_backup(&id, at, outcome, detail);
                Ok(NodeReply::Schedules {
                    schedules,
                    changed: true,
                    actions: Vec::new(),
                })
            }
            NodeRequest::RecordRestartSchedule {
                mut schedules,
                id,
                at,
                result,
            } => {
                schedules.record_restart(&id, at, result);
                Ok(NodeReply::Schedules {
                    schedules,
                    changed: true,
                    actions: Vec::new(),
                })
            }
            NodeRequest::RecordCommandSchedule {
                mut schedules,
                id,
                task_id,
                at,
                outcome,
                detail,
            } => {
                schedules.record_command(&id, task_id, at, outcome, detail);
                Ok(NodeReply::Schedules {
                    schedules,
                    changed: true,
                    actions: Vec::new(),
                })
            }
            NodeRequest::CleanupJava(request) => {
                Ok(NodeReply::Cleanup(self.cleanup_java(request)?))
            }
            NodeRequest::DiscordBotConfigure { .. } => Err(
                "Discord bot setup is only available through the enrolled node agent.".to_string(),
            ),
        }
    }

    fn restore_backup_with_progress(
        &self,
        request: crate::node::BackupRestoreRequest,
        progress: &mut dyn FnMut(f32, &str),
    ) -> Result<RestoreOutcome, String> {
        let backups = std::fs::canonicalize(backup::backups_dir(&request.server_dir))
            .map_err(|error| format!("Could not open the backups folder: {error}"))?;
        let archive = std::fs::canonicalize(&request.archive)
            .map_err(|error| format!("Could not open the backup: {error}"))?;
        if !archive.starts_with(&backups) {
            return Err("That path is outside the server folder.".to_string());
        }
        backup::restore_with_snapshot(
            &request.server_dir,
            &request.archive,
            &request.context,
            &request.level,
            progress,
        )
        .map_err(|error| format!("{error:#}"))
    }

    fn provision(
        &self,
        request: ProvisionRequest,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(f32, &str),
    ) -> Result<ProvisionResult, String> {
        crate::node::provision::provision(&request, cancel, progress)
    }

    fn node_stats(&self) -> NodeStats {
        crate::node::stats::collect(&self.state_root)
    }

    fn install_java(
        &self,
        request: InstallJavaRequest,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(f32, &str),
    ) -> Result<PathBuf, String> {
        let target = request.server.as_ref();
        let servers = request.servers;
        let major = request.major;
        let prepared = if let Some(cfg) = target {
            match java_runtime::prepare_for_server(
                cfg,
                &servers,
                major,
                cancel,
                &mut |fraction, note| {
                    progress(fraction * 0.65, note);
                },
            )? {
                Prepared::Ready(info) | Prepared::Prepared(info) => Some(info.java),
                Prepared::Missing { .. } => None,
            }
        } else {
            None
        };
        let shared = match prepared {
            Some(path) => path,
            None => java_runtime::ensure_shared_java(
                major,
                &request.api_base,
                cancel,
                &mut |fraction, note| progress(fraction * 0.65, note),
            )?,
        };
        let installed = if let Some(cfg) = target {
            if java_runtime::server_runtime(cfg).is_some_and(|info| info.java == shared) {
                progress(1.0, "Java runtime is ready in the server folder");
                shared
            } else {
                java_runtime::install_after_download(cfg, major, cancel, &mut |fraction, note| {
                    progress(0.65 + fraction * 0.35, note);
                })?
                .java
            }
        } else {
            progress(
                1.0,
                &format!("Java {major} is verified in the shared cache"),
            );
            shared
        };
        Ok(installed)
    }

    fn cleanup_java(
        &self,
        request: CleanupJavaRequest,
    ) -> Result<crate::java_cleanup::CleanupReport, String> {
        let mut report = java_cleanup::cleanup_at(
            &request.servers,
            &request.cache_dir,
            request.next_minecraft.as_deref(),
            request.next_java,
        );
        report.automatic = request.automatic;
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::identity::NodeIdentity;
    use crate::runtime::Runtime;

    #[test]
    fn server_usage_reports_disk_players_and_uptime_and_caches_disk() {
        let ctx = egui::Context::default();
        let runtime = Runtime::new(&ctx);
        {
            let mut shared = runtime.shared.lock();
            shared.status = crate::runtime::Status::Running;
            shared.online_count = Some(3);
            shared.started_unix_ms = Some(crate::process_state::unix_ms().saturating_sub(65_000));
        }
        let root = std::env::temp_dir().join(format!(
            "crafthost-node-usage-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("world.dat");
        std::fs::write(&file, [7u8; 21]).unwrap();
        let node = LocalNode::new(&ctx, NodeIdentity::local_default(), root.clone());
        node.attach_runtime("srv", runtime);
        let usage = |node: &LocalNode| match node
            .execute(NodeRequest::ServerUsage {
                server_id: "srv".to_string(),
                server_dir: root.clone(),
            })
            .unwrap()
        {
            NodeReply::ServerUsage(usage) => usage,
            _ => panic!("expected usage reply"),
        };
        let first = usage(&node);
        assert!(first.disk_bytes.unwrap_or(0) >= 21);
        assert_eq!(first.players_online, Some(3));
        assert!(first.uptime_seconds.unwrap_or(0) >= 65);

        // The disk value stays cached inside 30 seconds, even when the folder changes.
        std::fs::write(&file, [7u8; 200]).unwrap();
        let second = usage(&node);
        assert_eq!(second.disk_bytes, first.disk_bytes);
        assert_eq!(second.players_online, Some(3));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn console_replay_keeps_the_short_tail_and_incremental_cursor() {
        let ctx = egui::Context::default();
        let runtime = Runtime::new(&ctx);
        for index in 0..250 {
            runtime.shared.ingest(&format!("line {index}"));
        }
        let node = LocalNode::new(&ctx, NodeIdentity::local_default(), std::env::temp_dir());
        node.attach_runtime("srv", runtime);

        let (lines, cursor, reset) = match node
            .execute(NodeRequest::Console {
                server_id: "srv".to_string(),
                after_seq: 0,
            })
            .unwrap()
        {
            NodeReply::Console {
                lines,
                cursor,
                reset,
            } => (lines, cursor, reset),
            _ => panic!("expected console reply"),
        };
        assert_eq!(lines.len(), CONSOLE_REPLAY_LINES);
        assert_eq!(lines.first().unwrap().text, "line 50");
        assert_eq!(lines.last().unwrap().text, "line 249");
        assert_eq!(cursor, 250);
        assert!(!reset);

        let (lines, cursor, reset) = match node
            .execute(NodeRequest::Console {
                server_id: "srv".to_string(),
                after_seq: cursor,
            })
            .unwrap()
        {
            NodeReply::Console {
                lines,
                cursor,
                reset,
            } => (lines, cursor, reset),
            _ => panic!("expected console reply"),
        };
        assert!(lines.is_empty());
        assert_eq!(cursor, 250);
        assert!(!reset);

        let (lines, cursor, reset) = match node
            .execute(NodeRequest::Console {
                server_id: "srv".to_string(),
                after_seq: 400,
            })
            .unwrap()
        {
            NodeReply::Console {
                lines,
                cursor,
                reset,
            } => (lines, cursor, reset),
            _ => panic!("expected console reply"),
        };
        assert_eq!(lines.len(), CONSOLE_REPLAY_LINES);
        assert_eq!(cursor, 250);
        assert!(reset);

        let (lines, cursor, reset) = match node
            .execute(NodeRequest::Console {
                server_id: "srv".to_string(),
                after_seq: 10,
            })
            .unwrap()
        {
            NodeReply::Console {
                lines,
                cursor,
                reset,
            } => (lines, cursor, reset),
            _ => panic!("expected console reply"),
        };
        assert_eq!(lines.len(), CONSOLE_REPLAY_LINES);
        assert_eq!(lines.first().unwrap().text, "line 50");
        assert_eq!(cursor, 250);
        assert!(reset);
    }
}
