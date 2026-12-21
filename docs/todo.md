# Open TODO and FIXME items

Checked the Rust sources for 0.4.2: no `TODO` or `FIXME` markers are open.
Real work that cannot be finished in a small cleanup goes here with the file
and the reason.

## Done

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
