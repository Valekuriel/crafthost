# Open TODO and FIXME items

Checked the Rust sources for 0.4.2: no `TODO` or `FIXME` markers are open.
Real work that cannot be finished in a small cleanup goes here with the file
and the reason.

Changes since 0.4.5 for the next release notes are kept in
[changelog.md](changelog.md). Publisher: Valekuriel.

## Open

- [ ] Step 10 still needs a manual remote-node run on two real machines.
  The automated LAN replacement in `tests/lan_node.rs` covers two Crafthost
  instances with separate data folders on one computer over its real LAN
  address (enroll, Start, Stop, console, files, node move). The remaining
  two-machine checklist is in `docs/node-agent.md`; only a second physical
  computer can verify two operating systems and disks, real LAN firewall and
  UDP discovery, Java setup on that computer, a real phone node and an
  internet-facing panel proxy or tunnel.

## Done

- [x] Mod permission check: the web panel reads `fabric.mod.json` from enabled jars in `mods/` when a server starts and lists client-only Fabric mods (`environment: client`) under Start warnings with the hint to remove the file. Server mods, jars without Fabric metadata, broken jars and disabled files are skipped, and the check never blocks a start. Covered by `content_check::tests::jar_check_flags_client_only_fabric_mods_and_skips_server_mods` and the extended `panel_web::tests::start_collects_content_warnings_and_panel_shows_them` and bundle test.
- [x] Discord bot setup guide and Application ID field: the Discord bot card now shows a visible Discord bot token label, an Application ID field with validation and Save application ID, Open Discord Developer Portal, the invite button using the saved or package Application ID, clearer Gateway/HTTP errors (401 Unauthorized, GUILDS intent) and a step-by-step setup guide with webhook and common errors. The English Guides page carries the same guide, and the site content manifest sets the real Application ID of the Developer Portal app Crafthost Test (`1588898321450410036`). Covered by `discord::tests::application_id_validation_trims_digits_clears_empty_and_rejects_text`, `discord::tests::fatal_gateway_errors_explain_token_and_intents`, the updated `discord_bot_settings` UI test and the site content tests. A live check on 2 January 2027 with the real Crafthost Test token reached Gateway status `Online as Crafthost Test`, registered all four slash commands on Discord and posted a test message in the server. Live in the channel: `/status` answered `Test server: Offline`, `/address` answered `Test server: no public invite address is active. Turn on the invite tunnel in Crafthost.`, and `/status server:NichtVorhanden` answered `No server named "NichtVorhanden" was found in Crafthost.`. A real Discord webhook posted `Test - Crafthost test notification` and was deleted again. Only real rate limits remain untested.
- [x] Android oversized-APK update dialog: the headless emulator run on 2 January 2027 used a 0.5.1-beta.2 debug test APK and a local beta feed whose APK is 170.0 MiB. The Updates card showed the 160.0 MB Android limit, the website install hint and the SHA-256 footer; no download started and the app stayed on 0.5.1-beta.2. The desktop check `update::tests::android_apk_can_be_larger_than_the_desktop_limit` confirms the same oversized APK does not block Windows or Linux updates. Details are in `docs/android-emulator-test.md`.
- [x] Resource alerts: desktop Dashboard polling and the web panel server overview record an in-app and Discord notification when RAM or disk usage reaches 85% of the server limit, at most once per day per server. Discord webhook setup now keeps the URL field visible before the switch is on, has Save webhook and Send test message buttons, and shows a clear error for an invalid URL in the desktop card and the web panel. Covered by `notify::tests::resource_alerts_warn_once_per_day_for_ram_and_disk_at_85_percent`, `notify::tests::test_message_uses_the_same_validation_and_posts_a_test_notification`, `ui::notifications::tests::webhook_card_rejects_a_bad_url_and_sends_a_loopback_test_message` and `panel_web::tests::notifications_test_message_posts_to_loopback_and_reports_bad_settings`.
- [x] Android default server folder and stored paths: the default server
  folder is now inside the private app folder (`MainActivity.dataDir`), backups,
  files, Java runtime, world imports and temporary downloads use the app
  storage, relative or unwritable stored server folders are moved into the app
  folder at startup and saved, and an unwritable folder shows a clear message
  with the path and next step instead of a raw `os error 30`. Covered by
  `model::tests::android_relative_and_external_server_dirs_are_moved_into_the_app_folder`,
  `platform::tests::write_error_explains_an_unwritable_folder_without_a_raw_os_error`
  and `platform::tests::default_servers_dir_matches_the_platform_storage`.
- [x] Per-server file manager in the web panel: browse folders, open and edit
  small text files with save and a too-large hint, upload/download with size
  limits, create folders, rename, delete files and folders recursively only
  after confirmation, upload and extract ZIP archives into a folder with a
  clear damaged-archive error and protection against paths outside the server
  folder. Viewer is read-only, Operator can change/upload, Admin and Owner can
  also delete; every change writes an audit entry with relative paths. Covered
  by `files::tests::extracting_zip_archives_validates_paths_and_corrupt_files`,
  `files::tests::deleting_entries_removes_folders_recursively_but_not_the_root`,
  `panel_service::tests::file_manager_rights_extraction_and_audit_are_enforced`,
  `panel_web::tests::role_tests::file_manager_rights_extraction_errors_limits_and_audit_in_web_panel`,
  `panel_web::tests::file_api_rejects_path_traversal_and_keeps_valid_paths_working`
  and `panel_web::tests::chunked_file_transfer_checks_paths_limits_and_audit`.
- [x] Node management: create/edit nodes with name, address, port, access
  token, total RAM, total disk space and maximum servers; per-node connection
  test (reachable, wrong token, timeout, version mismatch); status with
  online/offline, utilization, free space, running servers and last contact;
  capacity-filtered server creation with free space shown; confirmed removal
  only when no servers remain, with audit entry; Operator blocked, Admin and
  Owner allowed. Covered by `panel_service::tests::node_management_checks_capacity_connection_outcomes_and_rights`,
  `panel_web::tests::nodes_create_edit_test_and_remove_with_rights_and_audit_over_http`,
  and `node::enroll::tests::connection_test_errors_map_to_clear_messages`.
- [x] Per-server resource limits (RAM, CPU cores, maximum disk space) with
  sensible defaults, validation and warnings for high values, `-Xmx` and
  `-XX:ActiveProcessorCount` in the Java start arguments and start log,
  RAM/disk usage against limits on the server overview and node overview with
  a red warning from 85%, disk near-limit hints, and Operator/Admin rights in
  the desktop app and web panel. Covered by `limits::tests`,
  `runtime::launch_command_tests::ram_and_cpu_limits_are_in_launch_arguments_preview_and_start_log`,
  `dashboard::tests::usage_at_or_above_85_percent_sets_the_warning_state_and_disk_hint`,
  `permission_matrix_tests::desktop_resource_limits_operator_blocked_admin_allowed`
  and
  `panel_web::tests::role_tests::resource_limits_respect_roles_and_show_usage_warnings_in_web_panel`.

- [x] Per-server users and roles (Owner, Admin, Operator, Viewer) with
  one-time expiring invite codes/links, role change and removal confirmations,
  audit entries, and last-owner protection in the desktop app and web panel.
  Covered by the role matrix tests in `permission_matrix_tests`,
  `desktop_member_invites_roles_remove_last_owner_and_audit`, and
  `panel_web::tests::role_tests::server_roles_enforce_and_manage_members_in_web_panel`.

- [x] Per-server timed tasks (command, restart or backup, daily at a time or
  every X minutes) can be listed, switched on and off, edited, deleted and
  run once manually after a confirmation. Each run records its result in the
  audit log and a short recent-runs list. Covered by `schedule::tests` for
  arming, missed runs, timer preservation and the history cap, plus
  `panel_web::tests::web_tasks_crud_permissions_and_manual_runs_are_audited`
  and
  `panel_web::tests::web_task_worker_runs_due_command_restart_and_backup_with_audit_and_results`.

- [x] Mods and plugins from Modrinth install in the desktop app and web panel
  with filtered search, exact loader/version checks, offered required
  dependencies, an automatic before-install backup, installed list with update
  hint and confirmed delete, and server-start warnings shown in the panel.
  Covered by `content_check::tests`, `panel_web::tests::modrinth_search_versions_and_install_work_for_a_local_server`,
  `panel_web::tests::modrinth_rejects_mismatched_versions_and_installs_required_dependencies_with_backup`
  and `panel_web::tests::start_collects_content_warnings_and_panel_shows_them`.

- [x] Desktop Settings hides the local MOTD and icon editor for remote servers
  and points to the web panel or Files tab. Covered by
  `tests/ui.rs::remote_server_identity_card_does_not_edit_local_files`.

- [x] TUI Backups screen marks a view-only share before Create backup now is
  tried. Covered by
  `tui::tests::a_view_only_account_cannot_start_stop_or_back_up_from_the_tui`.

- [x] TUI marks view-only shares in the main server list and on the server
  screen. Covered by
  `tui::tests::a_view_only_account_cannot_start_stop_or_back_up_from_the_tui`.

- [x] `crafthost list` reads remote ports from the node and shows - for an
  offline node. Covered by
  `cli::tests::print_status_reads_the_remote_port_from_the_node`.

- [x] TUI server screen shows the node port for a remote server and loads
  server.properties from the node on open. Covered by
  `tui::tests::remote_server_screen_shows_the_node_port`.

- [x] `crafthost status` reads the port of a remote server from the node's
  server.properties instead of the local folder. Covered by
  `cli::tests::print_status_reads_the_remote_port_from_the_node`.

- [x] Desktop library summary says a server is on an offline node instead of
  counting it as stopped. Covered by
  `tests/ui.rs::server_list_summary_mentions_offline_nodes`.

- [x] TUI Backups and MOTD for a remote server no longer read or write the
  local folder; they explain that the web panel or desktop app lists backups
  and edits the MOTD on the node. Covered by
  `tui::tests::remote_backups_and_motd_do_not_touch_the_local_folder`.

- [x] TUI refreshes remote servers once a second and Live log shows the last
  node console lines for a remote server, with a Node offline note and last
  contact time. Covered by
  `tui::tests::remote_logs_show_the_last_node_console_lines`.

- [x] `crafthost logs` reads remote console lines from the server's node and
  supports --follow on them; an offline node fails with the node reason.
  Covered by `cli::tests::print_logs_reads_remote_console_lines_from_the_node`
  and `tests/cli.rs::cli_logs_explain_an_offline_node_and_fetch_remote_console_lines`.

- [x] Desktop Mods & Plugins shows a notice pointing to the web panel for
  servers on another node, instead of using the local folder path. Covered by
  `tests/ui.rs::remote_server_mods_tab_points_to_the_web_panel`.

- [x] Desktop Backups, Settings, scheduled commands and Server files show
  Node offline guidance when the server's node is unreachable instead of
  View only or owner-access hints. Covered by
  `tests/ui.rs::offline_node_tabs_explain_the_node_instead_of_view_only`.

- [x] CLI start, stop, restart and backup refuse a server on a missing,
  disabled or offline node at once with the node reason and a hint to open the
  Nodes tab, instead of waiting for the 60 second timeout. Covered by
  `tests/cli.rs::cli_server_actions_on_an_offline_node_fail_with_a_clear_hint`.

- [x] Web panel: a failed server load shows Servers could not be loaded in
  the main empty area when no server is open, so the mobile Servers view has
  a visible error instead of the old empty message. Covered by
  `panel_web::tests::static_bundle_shows_server_load_errors_when_no_server_is_open`.

- [x] Desktop server cards show a node chip with the node name for remote
  servers, and the library summary says in this library when a remote server
  is present. Covered by
  `tests/ui.rs::server_card_shows_the_node_name_for_remote_servers`.

- [x] `crafthost list` and `crafthost status` show Node offline for servers on
  a missing or disabled node, and status prints the last contact time.
  Covered by
  `tests/cli.rs::cli_list_and_status_mark_servers_on_an_offline_node`.

- [x] TUI servers on an offline node show Node offline in the main list and
  on the server screen, plus the last contact time. Covered by
  `tui::tests::offline_node_servers_are_marked_in_the_tui`.

- [x] The terminal interface has a Restart server action between Start/Stop
  and Live logs. It needs control access and reports a stopped server as not
  running. Covered by
  `tui::tests::a_view_only_account_cannot_start_stop_or_back_up_from_the_tui`
  and `tui::tests::starting_from_the_tui_writes_a_start_audit_entry`.

- [x] Web panel requests that lose the connection show a clear message:
  the panel cannot be reached, check that it is still running. Covered by
  `panel_web::tests::static_bundle_explains_a_lost_panel_connection`.

- [x] Web panel account load failures show in a dedicated error line at the
  top of the Your account page instead of inside the form success boxes.
  Covered by
  `panel_web::tests::static_bundle_has_accounts_and_own_account_views`.

- [x] CLI and TUI start attempts write the `Server start` audit entry under
  the signed-in account, matching the desktop and web paths. Covered by
  `cli::tests::start_and_wait_logs_a_start_audit_entry_before_the_launch_attempt`
  and `tui::tests::starting_from_the_tui_writes_a_start_audit_entry`.

- [x] The terminal interface enforces control access for Start, Stop, Backup
  and the Backups screen. A view-only account gets a clear refusal and the
  server stays stopped. Covered by
  `tui::tests::a_view_only_account_cannot_start_stop_or_back_up_from_the_tui`.

- [x] Tab completion for all four shells lists every documented command
  (`login`, `logout`, `gui`, `help`) and the current `node` and `create`
  options. Covered by
  `cli::tests::tab_completions_list_every_documented_command_and_option`.

- [x] Web panel create-server errors and audit errors show inside their own
  views. The create form has an inline error line, a node hint with the chosen
  node's free memory and disk space, a clear reason with Create disabled while
  no node is online, and a folder note that the path must be new or empty. The
  Audit page shows load failures in its own error line, and server or node
  list failures show under the server table and in the Nodes section. Covered
  by
  `src/panel_web/tests.rs::static_bundle_shows_create_and_audit_errors_inside_their_views`
  and
  `src/panel_web/tests.rs::static_bundle_shows_server_and_node_load_errors_inline`.

- [x] Real server round trip through the web panel. The ignored
  `src/panel_web/tests.rs::live_real_server_round_trip_through_the_web_panel`
  test passes with a real loopback Minecraft 1.21.4 server: start, console
  `list`, live offline whitelist add/remove, settings save with live
  `whitelist on` and values kept after stop, backup while running, restart,
  stop, corrupt `level.dat` plus restore, start, kill and closed port checks.
  Player-list edits and whitelist toggles now reach the running server by
  console command like the desktop app, and backups skip the locked
  `session.lock` file so Windows can archive a running world.
- [x] Web panel mods, settings and nodes reach desktop parity. Installed mods
  and plugins show name, version, source and an update hint checked against
  Modrinth with a clear offline fallback. Modrinth installs keep the shared
  source records, validate loader, Minecraft version and client-only projects,
  and uninstall removes the file and its record. Settings cover server name,
  properties, RAM, Java, start arguments and backup schedules with validation
  and inline errors; view-only and blocked states are disabled with a reason.
  Nodes show status, last heartbeat, load and servers, rotate a token with a
  one-time copy box and remove a remote node after confirmation; the local node
  keeps those actions disabled with a reason. Headless tests cover search
  against live Modrinth with an offline fallback, a test modpack install,
  settings save and reload, node list and token rotation/removal over HTTP.
- [x] Web panel server operations reach desktop parity. The server table shows
  name, version, status, port, node and player count with desktop status colors
  and state sorting. Start, stop, restart and kill are routed to the node that
  owns the server, keep a visible pending state and reject double clicks with a
  server-side lock. Remote token-only nodes and unavailable nodes disable the
  actions with a visible reason. The console reloads live output, sends commands
  only while the server is running and shows errors inline. The player list
  combines online players and the whitelist with clear online/offline badges
  and disables edits with a reason when view-only or blocked. Backups support
  list, manual create, restore, delete and retention with the desktop rules,
  including restore only while stopped. Headless tests cover panel HTTP against
  a real HTTPS instance, the start/stop/restart/kill flow with a test node, the
  double-click lock, console commands, player listing, backup rounds and a
  token-only node block.
- [x] `systemd-analyze verify` on real Linux. Covered by the `systemd-units`
  job in `.github/workflows/linux.yml` and
  `packaging/systemd/verify-units.sh`. Both templates are verified, missing
  `User=`/`Group=` accounts fail the check, and only the expected
  missing-binary lines for `/usr/local/bin/crafthost` and
  `/usr/local/bin/crafthost-panel` are filtered. Documented in
  `docs/linux-operations.md`.
- [x] Client-side modpacks and shaders are clearly marked in the Modrinth
  browser. Selecting one shows that it is not installed on this server and
  that every player must install it in their own client. Modpacks with a
  server part are recognized separately.
- [x] Automatic server-side installation of `.mrpack` modpacks. `src/mrpack.rs`
  reads `modrinth.index.json`, selects only the files the server needs, skips
  and reports client-only files, verifies every SHA-1 hash, applies
  `overrides/` and `server-overrides/` (never `client-overrides/`), stages
  everything in a temporary folder and moves the files into the server folder
  only after all checks pass. Failed downloads, wrong hashes and unexpected
  archive layouts show a clear error and leave the server folder untouched.
  Desktop, node and panel install paths use the same module. A fixture pack
  lives in `tests/fixtures/server-pack.mrpack`.
- [x] Simple node concept: `NodeRecord` now stores heartbeat fields (server
  count, server list, CPU, memory used/total) and the panel store migrates
  schema version 1 to 2 without loss. Token-only HTTP endpoints
  `POST /api/nodes/register` and `POST /api/nodes/heartbeat` authenticate with
  the node token hash only, a missing heartbeat turns the node offline after
  90 seconds, and the existing panel port is reused. The desktop Nodes dialog
  lists name, status, servers and load, adds a node by address and port, and
  shows the generated token once with a Copy token button.
- [x] Token node agent mode: `crafthost node` now runs an outbound heartbeat
  agent with no listening port. It resolves the token from `--token`,
  `CRAFTHOST_NODE_TOKEN` or the token file (never prints it), registers with the
  panel, measures CPU/RAM through the existing Windows/Linux platform APIs, and
  sends the server list and load every 30 seconds. Send errors retry with
  exponential backoff; a clean stop posts `/api/nodes/offline` at once. Panel
  token rotation replaces the hash and makes the old token invalid; expired,
  rotated and disabled tokens get clear console messages and tests. The
  desktop dialog reloads live records and has Rotate token, clear offline
  labels and server/load fallback; the web panel shows the server count column.
  Loopback HTTPS pins `panel_tls_cert.der`; remote panels require HTTPS. Setup
  steps for a second computer are in `docs/node-agent.md`.
- [x] Real server and file flow through the desktop UI. The ignored
  `live_server_flow_through_ui` test was outdated and is repaired: it creates a
  server through the dialog without auto-start, exercises the production Java
  21 copy into the server folder instead of the test-only shared-Java seam,
  reads the `level-name` derived from the server name, and redraws the header
  before looking for Start. The full test now passes in 502 s with a real
  Minecraft 1.21.4 server: create, Settings download without saving draft JVM
  arguments, Start, console `list`, Restart, Stop, Start again, Kill, Create
  backup, corrupt `level.dat`, Restore through confirmation and restored
  `level.dat`. Snapshots `16`-`19-live-*` are written under
  `target/ui-snapshots/`.
- [x] Real Modrinth modpacks were installed with the production installer by
  `src/mrpack.rs::tests::live_real_modpacks_apply_overrides_and_skip_client_overrides`:
  Hermitcraft Server 1.0.2 (`8WxsDORG`, Fabric 1.21.4, 705 KB archive, 21
  listed files) installed 21 files and 24 overrides (21 `overrides/` + 3
  `server-overrides/`): `datapacks/toggle-weather-1.2.zip`, the More Mob Heads
  datapack, `server.jar`, `run.sh` and `run.bat` landed at the server root and
  no `client-overrides` folder appeared. A Fabric server with these files
  started with Java 21 (`Loading 62 mods`, `Done (0.988s)!`) and stopped
  cleanly. Fastly Optimised r-21.4 (`ywm5IaoC`, 5 MB archive, 9 listed files)
  installed 9 files, skipped its real `client-overrides/mods/vulkanMod-android-libs-0.2.0.jar`
  and created no `client-overrides` folder; its server was not started because
  the pack lists no common/server overrides and only that client-only extra.
  No single small Modrinth Fabric 1.21.4 pack with both common overrides and
  `client-overrides` was found in the first ~180 hits; precedence is covered by
  the fixture tests and the two real packs cover both folders separately.
- [x] Pairing code works without an open node port. `crafthost node pair` stores
  the derived token in `node_token`; the Nodes dialog adds a token node from the
  code or pairing link without contacting a listener, and the outbound agent
  registers with that token. The same-device path is covered headless over
  loopback by `tests/cli.rs::same_device_pairing_connects_through_the_outbound_agent_without_a_listener`
  and `tests/ui.rs::pairing_code_adds_a_node_without_a_listener_and_locks_after_wrong_codes`.
  A missing panel service now prints a clear message instead of a raw OS error.
- [x] The server header no longer enlarges `server-icon.png` from the server
  folder into a backdrop (the image came from a user/modpack override file in
  the server folder, not from bundled assets). A neutral Crafthost motif is
  painted instead, covered by `tests/ui.rs::server_header_never_draws_the_raw_server_icon_as_banner`.
- [x] Loopback-bound servers skip the Windows Firewall prompt. `server-ip`
  values `127.x.x.x`, `::1` and `localhost` cannot be reached from another
  computer, so `src/app.rs::server_binds_loopback` skips the firewall question
  and rule check during Start; wildcard and LAN binds still ask. Covered by
  `tests/ui.rs::loopback_bound_server_skips_the_firewall_prompt` and documented
  in `README.md`.
