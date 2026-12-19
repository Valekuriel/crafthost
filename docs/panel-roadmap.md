# Crafthost panel roadmap

This plan starts from today's local Crafthost app and ends at a game server
panel with users, servers and remote nodes. It keeps the Rust code and the
existing egui screens. Each step is small enough to build, test and ship on its
own. No step needs a rewrite.

## Step 1: Local users, access and audit (this slice)

- Add local accounts with three roles: owner, admin and user.
- The first account is the owner. It takes the local user name and becomes the
  owner of the servers that already exist.
- Add server ownership. A server owner can share it with another account as
  **view** or **control**.
- The owner role can manage every user and every server. Admins can manage
  normal users. Server access still follows ownership and shares.
- Hash passwords with Argon2id. Keep the session file local. Add no listener
  and open no port.
- Record start, stop, config changes, file edits and user or role changes in a
  local audit log. Show the log and the user and sharing controls in the app.
- Keep the current single-user start working: one local owner, no login step
  until a password is set or another account is added.

## Step 2: Finish local access rules

- Apply the same role and share checks to every remaining action: installs,
  migrations, presets, tunnels, test join and scheduled commands.
- Add a small permission matrix in code and UI tests for every action.
- Let owners transfer server ownership and let users change their own password.
- Add session lock after idle time and a sign-out button on every screen.
- Add audit filters by user, action type and time range, plus a clear retention
  limit (the UI loads the newest 500 entries; `audit.jsonl` keeps the full log).
- Command-line login policy: the CLI keeps its own session in
  `cli_session.json` and enforces the same roles, ownership and shares as the
  desktop app. A single passwordless local owner (the default first-run setup)
  is signed in automatically with no extra step. After a password is set or a
  second account exists, `crafthost login [user]` reads the password from
  standard input and saves the CLI session; `crafthost logout` clears it.
  `list`, `status` and `logs` need view access; start, stop, restart and
  backup need control access; `create` assigns the signed-in account as the
  new server's owner. The terminal interface uses the same policy and filters
  its server list to servers the account can view.
  Reason: a local-owner-only CLI cannot work on a shared machine without
  bypassing the role rules, and a mandatory login on every install would add
  friction to the single-owner default. A separate saved session keeps the
  default setup frictionless, never changes the desktop session, and uses the
  same permission checks as the desktop UI.

## Step 3: Separate the node agent

- Move server start, stop, console, files, backups, Java and schedules behind
  one node interface in the library (`src/node`). Implementations only supply
  one typed request/response path; `LocalNode` calls the existing server
  modules and `LoopbackClient` sends the same requests over a local socket.
- Add a headless `crafthost node [--port <port>]` mode that implements that
  interface and runs servers on one machine. The desktop constructor starts an
  embedded local node on a loopback connection and uses it for every server
  control action, while headless tests and the CLI use the in-process node by
  default. The local default keeps working exactly as before.
- Bind the node listener to `127.0.0.1` only. Every other bind address is
  rejected before the bind call. Use a random token generated on first start in
  `node_token` (mode 0600 on Linux, never logged or shown in the UI), and keep a
  stable node id and name in `node.json`. Show the node name small in the top
  bar with the id on hover. Add no firewall rule and open no public port.
- Progress and cancellation for Java downloads stream over the loopback
  connection; a cancel request uses a second authenticated connection and is
  matched by request id. Token failures (missing, wrong or empty) are rejected
  before any operation runs.
- Unit tests cover the node interface, stable node identity, token persistence
  and permissions, valid/wrong/missing tokens, protocol round trips and the
  bind guard that proves a non-loopback bind is never attempted.

### Remote node connection (implemented in Step 4)

A future remote node will implement the same `Node` trait through a new
versioned HTTPS transport instead of the loopback JSON-line socket:

- The panel stores one node record per machine: node id, display name, address,
  agent version, last seen time, status and the SHA-256 hash of its bearer
  token. The plain token stays only in the node's private `node_token` file.
- Enrollment starts with a one-time join token created by the panel. An admin
  can either enter the node's address in the panel, or the node can make an
  outbound connection to the panel. Enrollment exchanges the one-time token for
  the node's long-lived node token and records its certificate fingerprint.
- Any non-loopback connection requires TLS on both sides. The panel verifies
  the node certificate fingerprint and sends the node bearer token; the node
  verifies the panel token. Plain HTTP is refused for remote addresses. The
  loopback agent keeps its strict `127.0.0.1` bind and never listens publicly.
- The transport maps the existing `NodeRequest`/`NodeReply` operations to
  versioned endpoints and keeps request ids for streaming progress events and
  cancellation. Path checks, size limits and permission checks stay on the node
  boundary. Server ports stay separate from the node agent port; opening a
  server to players never opens the node agent to the network.
- The desktop and future web panel address servers by `node_id`. Local servers
  continue to use the embedded loopback node. An offline node shows its last
  known state and rejects start, edit and restore actions until it reconnects.

## Step 4: Node protocol and enrollment

- Add a small versioned JSON protocol over HTTP: status, start, stop, command,
  file list, file read, file write, backup list, backup create and restore.
- Add node enrollment. The panel creates a one-time join token. The node sends
  an outbound request to the panel, or the panel connects to a node address the
  admin entered.
- Require TLS for any non-loopback connection. Verify node certificates and
  panel tokens on both sides.
- Add node records to the panel data: name, address, token hash, last seen,
  agent version and status.
- Show nodes in the desktop UI with add, test, disable and remove actions.

Implementation notes:

- `src/node/wire.rs` defines version 1 of the node protocol. `POST /v1/rpc`
  carries `WireRequest` / `WireResponse` JSON with ten operations (`status`,
  `start`, `stop`, `command`, `file_list`, `file_read`, `file_write`,
  `backup_list`, `backup_create`, `backup_restore`), reusing the Step 3
  `StartRequest`, `BackupCreateRequest`, `BackupRestoreRequest` and `NodeReply`
  shapes. A version mismatch is refused before any operation runs. Headers
  `x-crafthost-panel-token` and `x-crafthost-node-token` authenticate both
  directions. `/v1/enroll` carries enrollment messages.
- `src/node/tls.rs` generates a self-signed certificate per machine with
  `rcgen` and uses `rustls` with a pinned SHA-256 certificate fingerprint.
  Loopback addresses may use plain HTTP; any remote address requires HTTPS and
  a 64-hex fingerprint, and plain HTTP is refused. The panel and node each
  check the other's certificate pin and token (the panel keeps only token
  hashes).
- `src/node/enroll.rs` stores one-time join tokens in `join_tokens.json` as
  SHA-256 hashes with a 15 minute expiry; redeeming a token marks it used, and
  the one-time token becomes the node's long-lived token. Both directions are
  supported: `accept_node_offer` / `accept_outbound_enrollment` handles a node's
  outbound request to the panel, and `enroll_panel_to_node` connects to an
  address and fingerprint typed into the panel. Node-side access data in
  `node_access.json` keeps only the panel token hash and panel certificate
  fingerprint.
- `src/node/nodes.rs` keeps one record per machine in `nodes.json`: node id,
  name, address, certificate fingerprint, agent version, protocol version,
  last seen, status and token hash. The local record is implicit, always on
  `127.0.0.1`, and cannot be added, disabled or removed.
- The desktop **Nodes** screen (opened from App settings) lists the local node
  and remote records, creates join tokens, and adds, tests, disables and
  removes remote nodes. Owners and admins only can manage nodes; normal users
  see a disabled screen. Actions and enrollment are written to the audit log.
- Tests cover all ten protocol operations and HTTP round trips, version
  mismatch, token headers, join token single use and expiry, hash-only storage
  on panel and node sides, remote HTTPS and plain HTTP refusal, fingerprint
  pinning, both enrollment directions, node records, and role checks for add,
  test, disable and remove plus local-node protection.

## Step 5: Servers on remote nodes

- Add a `node_id` to each server record. A local server uses the local node.
- Route start, stop, console, players, files, backups and settings through the
  node client instead of direct folder access.
- Stream console lines over a polling or server-sent-events connection. Keep a
  short replay buffer on the node for reconnects.
- Add a node offline state. A server on an offline node cannot be started or
  edited; show the last known state and the last contact time.
- Keep one owner and the same share rules for every server, local or remote.

### Remote servers on nodes (implemented in Step 5)

- Every `ServerConfig` has a `node_id`. An empty value, the literal `local`
  id or this panel's local node id keeps the server local and uses the same
  folder path and local node behaviour as before.
- `App::node_for_server` returns the existing local `Node` for local servers
  and an authenticated `RemoteNode` pinned to the enrolled node record for
  remote servers. Start, stop, kill, restart, commands, console lines,
  players, files, settings and backups all go through that node client
  instead of direct folder access. Local firewall and Java preflight work is
  skipped for remote starts.
- The node protocol adds `Console { after_seq }` and `Players` replies. The
  node answers console polling from its runtime log with the last 200 lines
  on a fresh cursor (or a reset frame when the panel cursor is stale), so a
  reconnected panel rebuilds its console without losing the tail. The app
  polls remote nodes once per second while any remote server exists.
- `NodeHealth` tracks whether each enrolled node answered and its last
  successful contact time. A remote server on a missing, disabled, offline or
  failing node is in the offline state: start, stop, commands, edits, restore
  and backups are refused, while the UI shows the last known status and last
  contact time. The Nodes screen offers Reconnect, and the frame tick probes
  offline nodes so a returning node comes back without an app restart.
- Ownership and shares are unchanged and enforced on every remote path with
  the same owner, view and control rules as local servers. Remote node
  requests ride the existing pinned TLS transport; the loopback listener
  stays on `127.0.0.1` and tests use in-memory transports without opening a
  socket.
- Headless tests cover local `node_id` defaults, remote routing for every
  control surface, the 200-line replay cursor/reset, offline refusal with
  last contact display, reconnect, remote tabs without local folder access
  and view/control share checks.

## Step 6: Panel core and data store

- Split panel state out of the desktop `App` into a `panel` crate or module:
  users, sessions, nodes, servers, shares, audit and settings.
- Move panel records from JSON files to SQLite behind a small storage trait.
  Keep JSON import for existing installs.
- Add schema migrations and a tested backup and restore path for the panel
  database.
- Keep `App` as the desktop view. It reads panel state through the same service
  functions that a future web server will use.

### Step 6 implementation notes

- `src/panel.rs` is the panel core and the one read/write path for panel data.
  `PanelData` holds settings, servers (local and remote in the same list),
  shares, users, nodes, join tokens, desktop and CLI sessions, backup metadata
  and the audit log. It is stored in the versioned `config.json` document
  (`schema_version: 1`); settings fields stay at the top level so existing
  `AppConfig` readers and the config watcher continue to work.
- `AppConfig`, `UserStore`, `NodeRegistry`, `JoinTokens`, sessions, audit and
  backup refreshes call the `panel` helpers instead of writing side files.
  Every write loads the current document, changes one section and swaps a
  flushed `config.json.tmp` over `config.json` in one rename. A failed or
  partial write leaves the last good document and the in-memory rollback
  unchanged; backup entries are pruned with their server.
- Legacy installs are imported once on first load: the unversioned
  `config.json` plus `users.json`, `session.json`, `cli_session.json`,
  `nodes.json`, `join_tokens.json`, `audit.jsonl` and local backup folders are
  merged and normalised, written atomically with the version marker, and the
  old side files are removed only after that swap succeeds. `audit.jsonl` is
  kept and mirrored with the full history on every save; a failed migration
  leaves every old file untouched so the next start retries.
- Ownership rules are shared by local and remote servers through
  `PanelData::server_access` (`users::server_access`) and
  `PanelData::normalize_ownership`, which assigns missing owners, prunes
  shares for gone servers/accounts and clears stale sessions. Shares remain
  stored in the same `shares` list for both node kinds.
- Unit tests in `panel`, `users`, `nodes`, `enroll` and `audit` cover legacy
  migration without loss, one-time migration, failed migration/save leaving
  the old document intact, local/remote ownership and share parity, and
  section updates preserving the other sections.

## Step 7: Web panel

- Add a separate `crafthost-panel` binary that serves the panel over HTTPS.
- Start with sign-in, server list, console, start and stop, files and backups.
  Reuse the panel service functions and permission checks. Do not call desktop
  code from HTTP handlers.
- Use server-side sessions with random tokens, `HttpOnly` cookies, CSRF tokens
  and rate-limited sign-in.
- Serve one static bundle for the browser UI. Keep the same dark grey and amber
  look and dense tables as the desktop app.
- Keep desktop and web sessions separate. Both write the same audit log.

### Step 7 implementation notes

- `src/bin/crafthost-panel.rs` is the separate `crafthost-panel` binary. It
  takes `--port` (default `8443`), `--data-dir`, `--help` and `--version`.
  It only starts listening when the owner runs it; the desktop app and login
  flow never call the panel starter. The listener always binds
  `127.0.0.1` through a loopback guard, and it serves HTTPS with the panel's
  self-signed certificate and key (`panel_tls_cert.der`, `panel_tls_key.der`)
  from the data folder. The startup line prints the local HTTPS address.
  Version stays `0.3.7`; there is no tag, release or website change.
- `src/panel_service.rs` is the permission-checked service layer shared by the
  web handlers. `PanelService` takes a `PanelStore` and `ServerNodes`:
  `FsPanelStore` reads and updates the same versioned `config.json`
  `PanelData` document through `panel::update`, while `MemoryPanelStore`
  backs the headless tests. Every operation loads a fresh document and checks
  `PanelData::server_access` (`View` for list, console, files and backups;
  `Control` for start, stop, file edits and backup create/delete). Local
  servers use the in-process node; enrolled remote servers use the existing
  pinned `RemoteNode` transport, and an unreachable node leaves its server in
  the list as Offline with a reason. Supported operations are server list,
  console cursor/read, start (resolving Java and the launch port through the
  node), stop, file list, text file read/write, and backup list/create/delete.
  File paths pass `safe_relative_path` before the node's own canonical path
  checks, and backup deletion only accepts a listed archive name, never a
  caller-supplied path. Successful sign-in, sign-out, start, stop, file edit,
  backup create and backup delete append entries to the shared `audit`
  section with the same `audit::action` constants as the desktop app.
- `src/panel_web.rs` holds the in-memory-testable HTTP handler, session logic,
  minimal bounded HTTP/1.1 parser and loopback HTTPS listener. Routes: static
  `/`, `/assets/panel.css`, `/assets/panel.js`; API `/api/login`,
  `/api/session`, `/api/logout`, `/api/feedback`, `/api/servers`, console,
  start, stop, files (`files` list, `file` read/write), backups (`backups`
  list/create, `backups/delete`). The desktop `App` is never imported by HTTP
  handlers.
- Web sessions live in `PanelData.web_sessions`, separate from the desktop
  `session` and `cli_session` fields. A session cookie carries a random
  64-hex token (`OsRng`); only its SHA-256 hash is stored. Cookies are
  `HttpOnly; Secure; SameSite=Strict; Path=/` with a 12-hour expiry, at most
  16 sessions per account, and expired sessions are rejected. Every
  state-changing POST except sign-in requires the session's random CSRF token
  in `X-CSRF-Token`; `GET /api/session` returns the token for the signed-in
  page. Sign-in is limited to 5 failed attempts per 5 minutes per remote IP
  and user name, answers with `429` and `Retry-After`, and resets after a
  successful sign-in or the window. Accounts without a password hash cannot
  sign in from the web panel until the owner sets a password in the desktop
  app or CLI. Responses carry `Cache-Control: no-store`, `nosniff`,
  `X-Frame-Options: DENY`, `Referrer-Policy: no-referrer` and a strict CSP.
- Feedback is available to every signed-in account from the top bar and the
  phone navigation bar. The modal form sends `category` (`bug`, `idea` or
  `praise`), `rating` (1-5) and `message` (10-2000 UTF-16 units after trimming)
  as JSON to `POST /api/feedback`. The handler applies the same auth and CSRF
  checks as every other POST, validates those rules before any network call,
  and limits each account to 5 messages per hour with `429` and `Retry-After`.
  It relays one URL-encoded form request to
  `https://crafthost.freebuff.site/api/feedback` with that site's `Origin` and
  empty `name`, `email` and `website` fields, then maps a site error to a
  clear `502` JSON error. The message is kept only in memory for the request:
  it is not written to `PanelData`, the audit log or browser storage, and no
  admin feedback list is exposed. The browser only calls the panel because the
  CSP keeps `connect-src 'self'`. The dialog shows sending, sent thanks and an
  error state, uses 44 px touch targets on phones and clears the message when
  sent or closed.
- Request limits are enforced twice: in `PanelWeb::handle_at` for in-memory
  callers and in `read_http_request` before body allocation (16 KiB headers,
  100 headers, 2 MiB body, 16 KiB login body, 4096-byte target, 1 MiB editor
  text). The parser rejects chunked bodies, conflicting `Content-Length`
  headers and bad framing. Static browser assets are embedded in the binary
  from `src/panel_assets/` as one plain HTML/CSS/JS bundle with no build step,
  using the desktop warm-dark grey and amber colours and dense tables.
- Headless tests in `panel_web` and `panel_service` cover: hashed session
  tokens and strict cookie flags, separate desktop/CLI sessions, token
  randomness, session expiry, logout revocation, passwordless sign-in refusal,
  CSRF rejection on start/stop/file writes/logout, sign-in rate limiting and
  window expiry, share/permission checks for owners, view-only users and
  unrelated users, path traversal and encoded traversal on file list/read/write,
  request body/header/editor size limits, parser framing limits, backup and
  file round trips, shared audit entries, embedded static bundle and the
  loopback guard. Feedback tests cover validation of category, rating and
  message; auth and CSRF; a non-admin sender; success, upstream error and the
  hourly per-account limit against a loopback site stub; and no local copy of
  the message. The static bundle test checks the feedback entry and phone
  layout. No test opens the panel listener or a real TLS connection; only the
  feedback relay tests bind a loopback stub socket.
- Deferred: SQLite stays out of Step 7. The versioned JSON `PanelData`
  document remains the store behind `PanelStore`; moving panel records to
  SQLite behind a storage trait, schema migrations and database backup/restore
  remain a later core step. Also deferred: backup restore (Step 8), chunked
  uploads/downloads, server creation, account management, audit filters and
  password reset. The owner still has to set a password for the account,
  start the binary deliberately, and accept the self-signed certificate in the
  browser on first use.

## Step 8: Remote files, backups and provisioning

- Add chunked file upload and download with size limits and path checks on the
  node.
- Add backup retention and restore over the node protocol, with progress events
  and an undo copy kept on the node.
- Add a server creation wizard for a chosen node: software, version, port,
  memory and folder. The node does the download and reports progress.
- Show disk, memory and CPU per node so an admin can pick a node with free
  capacity.
- Add permission checks for every new endpoint and record them in the audit log.

Implementation notes:

- The node protocol stays at version 1 and adds `FileDownload`, `FileUpload`,
  `Provision`, `NodeStats` and `PruneBackups` operations. Chunked transfers use
  base64 JSON chunks of 512 KiB with a 64 MiB file limit; the node canonicalises
  every path, rejects anything outside the server folder, enforces chunk order
  and swaps completed uploads into place from a hidden temp file.
- Backup restore and retention run on the node. Restore keeps a
  `before-restore-*` undo copy and reports progress; retention removes only
  scheduled archives. Loopback and remote clients stream restore and provision
  progress (remote TLS currently reports coarse start/finish progress).
- Node provisioning supports Vanilla and direct-download flavors (Paper, Folia,
  Purpur, Pufferfish, Leaf, Velocity); loader/build-tool flavors are refused.
  The node creates the folder, writes settings and downloads the jar, and
  removes the folder again when any step fails.
- Node capacity samples CPU, memory and disk on the node. The desktop Nodes
  screen and wizard node picker show the samples; the web panel adds
  `/api/nodes` (owner/admin only), `/api/servers` provisioning, chunked file
  download/upload and backup restore/prune endpoints, each permission-checked
  and audited.
- Tests cover chunk round trips, traversal and size limits, restore with undo
  copy, retention, provisioning, node stats, permissions and audit entries.
  No test opens a listening socket; all network tests stay on loopback.

## Step 9: Operations and safety

- Add node health checks, reconnect backoff and an alert when a node goes
  offline.
- Reconcile panel records with node processes after a restart on either side.
- Add audit retention, export and a filter page in both desktop and web.
- Add admin controls for password reset, disabling accounts, API keys and
  optional two-factor sign-in for the web panel.
- Add a security checklist: CSRF, session fixation, brute-force limits, path
  traversal, request size limits, TLS checks and secret storage.

### Step 9 implementation notes

- Node health polling, reconnect backoff, offline notices and process
  reconciliation are implemented and covered by headless tests; the loopback
  panel and node tests never bind public interfaces or open firewall rules.
- Security hardening: all writing panel routes require the session CSRF token
  and the static bundle sends it on every non-GET fetch/form; sign-in revokes
  any presented session token and issues fresh session and CSRF tokens;
  cookies stay `HttpOnly; Secure; SameSite=Strict`. Sign-in failures are
  limited per IP and per account, with 30 seconds after 5 failures doubling
  up to 15 minutes and generic errors for unknown, passwordless, disabled and
  wrong-password cases. Panel and node return `413` for oversized bodies,
  uploads and editor writes. File paths are canonicalised and symlink escapes
  are refused across all panel and node RPC operations. TLS pinning remains
  mandatory for remote nodes with no release opt-out. Tokens and password
  hashes never appear in logs, errors or responses; token/session/audit files
  stay private (`0600` on Unix).
- Audit: desktop and web filters cover user, action type and time range, and
  export the filtered subset as CSV/JSON (web also JSONL). Both views load the
  newest 500 entries, while `audit.jsonl` keeps the full history; legacy
  `audit.jsonl` is preserved during migration. Explicit retention pruning
  remains the only automatic shrinking of the log.
- Accounts and web sign-in: admin password resets set `must_change_password`
  on the target account; Desktop blocks on a change dialog and the web panel
  limits the session to `/api/account` until the password changes, while the
  normal own-password path clears the flag. Disabling an account clears its
  Desktop, CLI, web and pending sign-in state, keeps servers and shares, and
  still protects the last enabled owner. Web API keys accept an optional
  expiry, keep showing the raw key only once, store only the SHA-256 hash,
  reject expired or revoked keys immediately and audit create/revoke. TOTP
  setup returns a locally rendered inline SVG QR code for the exact
  `otpauth://` URI plus the secret and link as text, confirms with a code, and
  stores eight hashed single-use recovery codes; login accepts a valid TOTP
  code or an unused recovery code, which is consumed atomically. No cloud or
  SMS service, extra port or Windows notification is used.
- Headless tests cover CSRF rejection, fresh session after login with the old
  cookie rejected, escalating lockout per account and IP, traversal and symlink
  escapes across node RPCs, panel/node `413` responses, audit filters, export
  contents and the 500-entry view limit against the full `audit.jsonl`, plus
  forced password reset, disabled-account login/session/last-owner protection,
  API key expiry/revoke/audit and TOTP correct/wrong/recovery-code-once paths.

## Step 10: Release and packaging

- Package the panel and node binaries for Linux. Keep Windows desktop support.
- Add systemd units and a documented reverse-proxy setup for TLS.
- Add upgrade and rollback steps for panel and node versions.
- Test with real remote nodes on separate machines, then publish a release.
