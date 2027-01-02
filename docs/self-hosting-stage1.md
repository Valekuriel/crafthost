# Self-hosting Stage 1 — service mode (implementation plan)

Status: planning document only. No code from this plan is implemented, and no
release version is assigned. This plan is written to be worked through in order
after the 0.5.1 release.

Scope: run Crafthost and the node agent as long-running services on Windows and
Linux. This stage does not add customer accounts, quotas, an operator API,
billing or tenant isolation. Those belong to Stage 2 and later.

## 1. Current state (facts to build on)

- `crafthost` is one console/GUI binary (`src/main.rs`): CLI, TUI, desktop and
  hidden `__server-host` mode. `src/bin/crafthost-panel.rs` is a separate
  foreground web-panel binary.
- `crafthost node` runs the outbound node agent (`src/cli.rs`,
  `src/node/agent_loop.rs`); it prints to the console and stops when its stop
  flag or platform shutdown handler fires.
- `packaging/systemd/crafthost-panel.service` and
  `packaging/systemd/crafthost-node.service` exist as templates with
  `Restart=on-failure`, `RestartSec=5`, a dedicated `crafthost` user and
  read-only system paths. `packaging/linux/build-packages.sh` currently
  packages only `crafthost`, not `crafthost-panel`.
- Servers are child processes started with the hidden `__server-host`
  argument. `src/process_state.rs` writes per-server state and a control folder
  under the data folder; `src/runtime.rs` can reattach to a running process
  after a restart. There is no service control, status file or service
  self-update yet.
- `src/applog.rs` writes a 512 KiB `crafthost.log` with one rotated backup and
  redaction. `src/update.rs` validates the signed feed, verifies size and
  SHA-256, stages an update and replaces the executable through helper mode.
  The helper waits for the old PID and starts the new executable as a normal
  desktop app, not as a service.

## 2. What the user gets

After Stage 1 an operator can install Crafthost on a machine without a
logged-in desktop session:

- `crafthost service install panel ...` registers the panel service.
- `crafthost service install node ...` registers the node agent service.
- Services start at boot, restart after a crash, and stop cleanly.
- `crafthost service status` shows a readable summary from the status file.
- Logs are written to a known file and to journald/Windows Event Log.
- `crafthost service update` updates the service binary safely, verifies the
  new version's status file and rolls back on a failed start.
- The desktop app is not opened and no console window stays on screen.

No customer-facing UI is added in this stage. The operator still uses the CLI,
the existing local panel or the desktop app where appropriate.

## 3. Command surface and service registration

Add a `service` subcommand to `src/cli.rs`:

```
crafthost service install panel [--data-dir <dir>] [--port <port>] [--service-name <name>]
crafthost service install node  [--panel <url>] [--token-file <path>] [--data-dir <dir>] [--name <node>]
crafthost service uninstall <panel|node>
crafthost service start <panel|node>
crafthost service stop <panel|node>
crafthost service restart <panel|node>
crafthost service status [panel|node] [--json]
crafthost service update [panel|node] [--check] [--version <version>]
crafthost service run --role <panel|node> ...   # internal, started by the OS service manager
```

`service run` is the only path invoked by SCM/systemd. It must skip
`attach_parent_console()` and any GUI/update-relaunch path in `src/main.rs`.

### Windows service registration

- Default display names: `Crafthost Panel` and `Crafthost Node`; service names
  `CrafthostPanel` and `CrafthostNode`.
- Image path: `"C:\Program Files\Crafthost\crafthost.exe" service run --role panel --data-dir "C:\ProgramData\Crafthost"`.
  For the node role add `--panel <url> --token-file <path>`.
- Install with the Service Control Manager (SCM) through `windows-sys`
  (`OpenSCManagerW`, `CreateServiceW`, `ChangeServiceConfig2W`), not by editing
  the registry by hand. Equivalent fallback for documentation and verification:
  `sc.exe create CrafthostPanel binPath= "..." start= auto DisplayName= "Crafthost Panel"`,
  then `sc.exe failure CrafthostPanel reset= 86400 actions= restart/5000/restart/15000/restart/60000`
  and `sc.exe failureflag CrafthostPanel 1`.
- Run under a dedicated local account `CrafthostSvc` (or the built-in
  `NT AUTHORITY\LocalService` only if the operator accepts its limited profile).
  Grant `Modify` only on the data folder, server root and the install folder if
  the install folder is owned by the service for self-update. Do not run as the
  interactive user.
- The installer needs administrator rights. Without elevation `install`
  returns a clear error and the exact command to run as administrator; it never
  shows a UAC prompt from the running app.
- The service reports `SERVICE_STOP_PENDING` with a checkpoint while stopping
  servers. Document that a slow Minecraft shutdown can need up to the
  configured grace period; keep the default grace period at 30 seconds and
  make `--shutdown-grace <seconds>` configurable for panel install (and the
  Windows `ServicesPipeTimeout` if the operator needs longer).

### Linux systemd registration

- Install `crafthost` to `/usr/local/bin/crafthost` (or `/opt/crafthost/current`).
- Write `/etc/systemd/system/crafthost-panel.service` and
  `/etc/systemd/system/crafthost-node.service` from the templates in
  `packaging/systemd/`:
  - `User=crafthost`, `Group=crafthost`, `UMask=0077`,
    `StateDirectory=crafthost`, `StateDirectoryMode=0700`.
  - Panel: `ExecStart=/usr/local/bin/crafthost service run --role panel --data-dir /var/lib/crafthost --port 8443`.
  - Node: `ExecStart=/usr/local/bin/crafthost service run --role node --data-dir /var/lib/crafthost --panel https://panel.example.invalid --token-file /var/lib/crafthost/node_token`.
  - `Restart=on-failure`, `RestartSec=5`, `StartLimitIntervalSec=300`,
    `StartLimitBurst=5`, `TimeoutStopSec=45`, `KillMode=mixed`, `SendSIGKILL=yes`
    only after the grace period.
  - Keep `NoNewPrivileges=yes`, `PrivateTmp=yes`, `ProtectSystem=strict`,
    `ProtectHome=yes`, `ReadWritePaths=/var/lib/crafthost` (and configured server
    roots), no capabilities and no wildcard binds.
- `service install` writes the unit, calls `systemctl daemon-reload` and
  `systemctl enable --now`. It refuses to continue with a clear message when
  not run as root.
- The node token stays in a `0600` file owned by `crafthost`, never in the unit
  file or status file.

## 4. Files and modules

### New files

- `src/service/mod.rs` — `ServiceRole`, `ServiceOptions`, command dispatch and
  the platform supervisor interface.
- `src/service/status.rs` — status file model, atomic write, read, stale check.
- `src/service/log.rs` — service log writer, rotation, structured fields and
  redaction wrapper around `crate::redact::text`.
- `src/service/shutdown.rs` — stop-token handling, ordered startup/shutdown,
  server stop/terminate and node offline report.
- `src/service/reconcile.rs` — startup reconciliation of `process_state` and
  running server children.
- `src/service/manager/mod.rs` — service manager abstraction.
- `src/service/manager/windows.rs` — SCM registration, dispatcher, stop control,
  failure actions.
- `src/service/manager/linux.rs` — systemd unit generation and
  `systemctl`/`daemon-reload` calls; signal handling through `libc`.
- `src/service/updater.rs` — service-aware update orchestration, update state
  file, helper arguments, health check and rollback.
- `packaging/windows/install-service.ps1` — optional documentation/helper
  script mirroring the Rust installer for manual checks.
- `docs/self-hosting-service-operations.md` — operator runbook (install,
  status, logs, update, rollback, uninstall).

### Existing files to change

- `src/main.rs` — dispatch `service run` before console attach/GUI; panic hook
  that logs and exits nonzero.
- `src/cli.rs` — parse/help/execute `service ...` commands.
- `src/lib.rs` — declare `pub mod service;`.
- `src/platform/mod.rs`, `src/platform/sys_windows.rs`,
  `src/platform/sys_linux.rs` — signal/service hooks and platform helpers.
- `src/bin/crafthost-panel.rs` — use the shared panel runner; keep foreground
  mode for manual starts and tests.
- `src/panel_web.rs` — make the listen/stop handle reusable and add a
  coordinated shutdown method; `PanelServer::wait_forever` remains for the
  standalone binary.
- `src/panel_service.rs` — add a service shutdown path that refuses new
  state-changing work and lets active file/backup jobs finish or stop safely.
- `src/runtime.rs` — expose a headless local server stop/terminate path that
  does not need an egui context; reuse `process_state` control commands and the
  existing graceful `stop` command.
- `src/node/agent_loop.rs` — accept an external stop token and flush the
  offline heartbeat before returning.
- `src/update.rs` — reuse manifest validation, download and verification;
  split helper mode so service updates use a service helper instead of the
  desktop relaunch; keep the desktop helper path unchanged.
- `src/applog.rs` — add a structured service log mode (or delegate to
  `service/log.rs`) while keeping existing `crafthost.log` behavior for the
  desktop app.
- `packaging/systemd/crafthost-panel.service`,
  `packaging/systemd/crafthost-node.service`,
  `packaging/systemd/verify-units.sh` — update ExecStart and checks.
- `packaging/linux/build-packages.sh` and the Windows release asset publishing
  flow — ensure the binary that `service run` lives in is present in the
  service install path. A separate `crafthost-panel.exe` is not needed if the
  service entry is in `crafthost.exe`.
- `Cargo.toml` — later, when implemented, add only the required `windows-sys`
  service features (`Win32_System_Services` and related). Do not change it in
  this planning round.

## 5. Status file

Path: `<data-dir>/status.json` (for example `/var/lib/crafthost/status.json`
or `C:\ProgramData\Crafthost\status.json`). Write atomically: temp file in the
same folder, flush/sync, then rename. Permissions `0600` (or the Windows ACL
equivalent). Update on every state change and at least every 5 seconds as a
heartbeat.

Schema (versioned, integers in bytes/MiB as noted):

```json
{
  "schema": 1,
  "updated_at": "2027-01-02T18:00:00Z",
  "started_at": "2027-01-02T17:59:58Z",
  "state": "running",
  "role": "panel",
  "service_name": "CrafthostPanel",
  "version": "0.5.1",
  "pid": 4242,
  "data_dir": "C:\\ProgramData\\Crafthost",
  "listen": "https://127.0.0.1:8443",
  "node_name": null,
  "node_id": null,
  "servers": { "total": 3, "running": 1, "stopping": 0, "failed": 0 },
  "last_error": null,
  "last_shutdown": { "at": null, "reason": null, "servers_stopped": 0 }
}
```

- `state` is one of `starting`, `running`, `stopping`, `stopped`, `degraded`.
- `listen` is only present for the panel role; the node opens no listener.
- `last_error` and logs never contain tokens, passwords, TOTP secrets, webhook
  URLs or server file contents.
- A reader treats a status file as stale when `updated_at` is older than 30
  seconds and the PID is gone or does not match the recorded process start
  time. `service status` prints `not running` in that case and a hint to check
  the service manager and logs.

## 6. Logs

- Service log file: `<data-dir>/logs/service.log` (Windows) and
  `<data-dir>/logs/service.log` plus stdout/journald on Linux.
- Line format: `2027-01-02T18:00:00Z INFO service started role=panel version=0.5.1 pid=4242`.
  Levels: `INFO`, `WARN`, `ERROR`; optional component `service`, `panel`,
  `node`, `update`, `server`.
- Rotate at 10 MiB, keep 7 compressed or plain files (`service.log.1` …
  `service.log.7`), rotate on startup and before a write that would exceed the
  limit. Old logs are deleted after the retention count.
- Every line goes through `crate::redact::text`; add tests with bearer tokens,
  cookies, `node_token`, `password=`, Windows user paths and secret file names.
- Windows also reports `ERROR`/`WARN` summaries to the Windows Event Log under
  source `Crafthost` (install/uninstall registers the source). Linux writes to
  stdout so journald captures it; the file is the durable copy.
- Per-server stdout/stderr remains in the server folder as today. The service
  log records only metadata (server id/name, action, result), not console spam.

## 7. Startup, crash restart and clean shutdown

### Startup / reconcile

1. Supervisor starts `service run --role ...`.
2. Parse and validate options; create data/log folders with private
   permissions; load config; write `status.json` with `state: "starting"`.
3. Acquire a single-instance lock (`service.lock` with PID and start time).
   A second instance for the same data folder and role exits with a clear error.
4. Panel: bind only `127.0.0.1` (or the configured single address), start
   health and scheduler threads. Node: validate panel URL and token, register.
5. Reconcile running servers from `process_state` files: reattach live child
   PIDs, remove stale control files, mark dead processes `stopped`, log every
   decision. Do not blind-start servers on a daemon crash; the operator starts
   them explicitly (a later stage may add desired-state auto-start).
6. Write `state: "running"` with counts and heartbeat.

### Crash restart

- Any unexpected panic returns a nonzero exit after logging the panic message
  through the redacted service log. SCM failure actions and systemd
  `Restart=on-failure` restart the service after 5 seconds, then 15 seconds,
  then 60 seconds as configured. systemd `StartLimit*` stops an endless crash
  loop and leaves a clear `failed` state for `systemctl status`.
- The service never calls `std::process::exit(0)` on a handled panic; it logs
  and exits `1` so the supervisor restarts it.
- After a restart the status file shows the new PID and start time, and
  reconcile decides what is still alive.

### Clean shutdown

Triggered by SCM stop, systemd `SIGTERM`, `Ctrl+C` foreground, or
`crafthost service stop`:

1. Set the shared stop flag and write `state: "stopping"`.
2. Stop accepting new panel requests / stop scheduling new backups and tasks.
3. For each local server marked running, send the normal graceful `stop`
   command through the existing control path and wait up to the configured
   grace period (default 30 seconds). Send `save-all`/stop as the existing
   runtime does; do not kill first.
4. After the grace period terminate remaining managed server processes, wait
   for the child host/waiter threads, and remove only stale control state.
   Report any forced termination in `status.json` and the log.
5. Node role sends its offline heartbeat to the panel.
6. Flush status with `state: "stopped"` and `last_shutdown`, close logs, release
   the lock and exit 0. SCM/systemd must not restart on a clean stop
   (`Restart=on-failure`, not `always`).

The desktop app's active-window behavior must not be invoked: there is no
egui context and no window in service mode. Tests use the headless shutdown
path with a real or fake server process.

## 8. Self-update in service mode

Reuse `src/update.rs` for manifest validation, channel selection, download,
size/SHA-256 checks and staging. Add a service-specific policy:

1. `crafthost service update --check` prints the available version without
   changing files. `service update` downloads into `<data-dir>/updates/` and
   verifies the asset before touching the running binary.
2. Refuse the update while a server is starting, restoring a backup, or
   installing content. The operator can retry; a maintenance window is
   optional.
3. Stop all managed servers through the same graceful shutdown path. Write
   `state: "stopping"` and an `update.json` state file
   (`checking`, `downloading`, `verified`, `stopping`, `swapping`,
   `restarting`, `healthy`, `rolled_back`, `error`).
4. Start a detached helper process from the verified new executable or a small
   stable updater beside it. The helper:
   - waits for the old service PID/process to exit;
   - keeps the old binary as `.old` and swaps the new one atomically
     (`ReplaceFileW` on Windows, rename/atomic symlink switch on Linux);
   - starts the service through SCM (`StartServiceW`) or
     `systemctl start <unit>`;
   - polls `<data-dir>/status.json` for the new version and `state: "running"`
     within 60 seconds; if it does not appear, stops the new service, restores
     the old binary and starts the old service again;
   - writes the final result to `<data-dir>/update.json` and the service log.
5. The running service never overwrites its own executable and never opens a
   desktop window after an update. There is no UAC prompt from the service.

Install-layout rules and limits:

- Windows: the service binary and data live under an install folder owned by
  the service account (or updated by an administrator-run service helper).
  Self-update requires write permission on that folder; if missing, return a
  clear permission message and the exact admin command, not a silent failure.
- Linux standalone/systemd install: use `/opt/crafthost/releases/<version>/`
  with a `current` symlink; the service account owns the releases folder and
  the helper switches the symlink and restarts the unit.
- Linux `.deb`/`.rpm` installs stay owned by the package manager. `service
  update` reports the package-manager command (`apt install`/`dnf upgrade`) and
  does not replace files behind `dpkg`/`rpm`. A package post-install hook or
  the operator restarts the unit after the package update.

## 9. Tests and real checks

### Automated tests (must pass in normal `cargo test` / CI where possible)

- Status file: schema round-trip, atomic replace leaves no half file, private
  permissions, stale detection with PID/start time, secret redaction in
  `last_error`.
- Log rotation: size limit, 7 backups, old log deletion, redaction tests for
  tokens/passwords/cookies/paths, structured line format.
- CLI parsing: every `service` subcommand/option, missing values, invalid port,
  missing admin/root errors; help text lists commands.
- Service manager command/unit generation: Windows ImagePath quoting, failure
  actions, Linux ExecStart/unit content with loopback default and hardening;
  existing systemd template assertions updated.
- Shutdown state machine with a fake runtime and fake service manager: order of
  stop-accepting, graceful server stop, grace timeout, forced kill, node
  offline, status transitions, exit code 0 only after cleanup. A stubborn fake
  child must be killed after the grace period.
- Reconcile: live PID reattach, dead PID marked stopped, stale control files
  removed, second instance rejected by the lock.
- Update: helper argument list, hash/size refusal, rollback decision on failed
  health check, update state transitions with a fake manager; existing desktop
  helper tests stay unchanged.
- Headless panel start/stop with a free loopback port; node agent stop sends
  offline and returns promptly.
- `src/lib.rs`/`tests` checks that service mode never touches egui and that
  `service run` skips console attach.

### Real checks (manual/CI runner, not faked)

- Windows (elevated shell): install panel and node services, verify entries in
  `sc query`/Services, reboot or sign out and verify autostart, kill the service
  process and verify SCM restarts it within the configured policy, stop the
  service while a real Paper server is running and verify a clean world save
  and no zombie Java process, inspect status/logs/Event Log, update to a good
  build and to a deliberately broken build to verify rollback, uninstall.
- Linux (systemd VM/container with systemd): install via the generated units,
  reboot, `systemctl status`, `journalctl`, kill the main PID and verify
  restart, stop with a running server and verify graceful save, self-update
  symlink switch and rollback, uninstall.
- Both: verify no desktop window appears, no UAC prompt appears in service
  operation, no secrets appear in status/log/audit output, and the panel still
  binds loopback only.

## 10. Out of scope for Stage 1

- Customer accounts, quotas, audit tenancy, operator API and disabling the
  friends web panel (Stage 2).
- Idle stop, 24/7 flag, schedules through API, concurrent-start queue
  (Stage 3).
- DNS, sandbox/containers, extension store. Stage 1 must not claim any of them.
