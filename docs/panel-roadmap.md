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
  one node interface in the library.
- Add a headless `crafthost node` mode that implements that interface and runs
  servers on one machine.
- The desktop app uses the same interface through a local connection. This
  proves the interface before any network code exists.
- Bind the local node listener to loopback only. Use a random token stored in a
  private file. Add no firewall rule.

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

## Step 5: Servers on remote nodes

- Add a `node_id` to each server record. A local server uses the local node.
- Route start, stop, console, players, files, backups and settings through the
  node client instead of direct folder access.
- Stream console lines over a polling or server-sent-events connection. Keep a
  short replay buffer on the node for reconnects.
- Add a node offline state. A server on an offline node cannot be started or
  edited; show the last known state and the last contact time.
- Keep one owner and the same share rules for every server, local or remote.

## Step 6: Panel core and data store

- Split panel state out of the desktop `App` into a `panel` crate or module:
  users, sessions, nodes, servers, shares, audit and settings.
- Move panel records from JSON files to SQLite behind a small storage trait.
  Keep JSON import for existing installs.
- Add schema migrations and a tested backup and restore path for the panel
  database.
- Keep `App` as the desktop view. It reads panel state through the same service
  functions that a future web server will use.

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

## Step 9: Operations and safety

- Add node health checks, reconnect backoff and an alert when a node goes
  offline.
- Reconcile panel records with node processes after a restart on either side.
- Add audit retention, export and a filter page in both desktop and web.
- Add admin controls for password reset, disabling accounts, API keys and
  optional two-factor sign-in for the web panel.
- Add a security checklist: CSRF, session fixation, brute-force limits, path
  traversal, request size limits, TLS checks and secret storage.

## Step 10: Release and packaging

- Package the panel and node binaries for Linux. Keep Windows desktop support.
- Add systemd units and a documented reverse-proxy setup for TLS.
- Add upgrade and rollback steps for panel and node versions.
- Test with real remote nodes on separate machines, then publish a release.
