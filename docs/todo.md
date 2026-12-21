# Open TODO and FIXME items

Checked the Rust sources for 0.4.2: no `TODO` or `FIXME` markers are open.
Real work that cannot be finished in a small cleanup goes here with the file
and the reason.

## Done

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
