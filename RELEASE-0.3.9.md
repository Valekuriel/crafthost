Crafthost 0.3.9 by Valekuriel

This is a normal update, not a mandatory one.

Web panel on phones
- The web panel has a phone-first navigation bar with Dashboard, Servers, Nodes
  and Create. The Dashboard shows server status cards, and opening a server
  keeps its console, files and backups.
- On narrow screens, tables become stacked cards and forms, buttons, tabs,
  text inputs and console output are sized for 360-430 px displays without
  horizontal scrolling. Buttons and tabs use 44 px touch targets, and input
  text is 16 px so phone browsers do not zoom on focus.
- The desktop layout is unchanged.

Web panel and remote nodes
- The Files tab can upload and download files through the node protocol.
  Transfers use 512 KiB chunks with a 64 MiB file limit. The node checks every
  path is inside the server folder, enforces chunk order and swaps a finished
  upload into place from a hidden temporary file.
- The Backups tab can restore a backup and apply automatic retention. Restore
  keeps a `before-restore-*` undo copy and reports progress. Retention removes
  only scheduled archives; manual and before-restore copies are kept.
- The desktop wizard, the Nodes screen and the web panel can create a server
  on a chosen node. Vanilla and direct-download flavors are supported: Paper,
  Folia, Purpur, Pufferfish, Leaf and Velocity. Loader and BuildTools flavors
  are refused on remote nodes. The node creates the folder, writes settings
  and downloads the jar, and removes the folder again if any step fails.
- The Nodes table shows CPU, memory and disk samples from each node. The web
  panel adds `/api/nodes` for owners and admins, server creation through
  `/api/servers`, chunked file download and upload, and backup restore and
  prune endpoints. Every new web endpoint checks permissions and writes an
  audit entry.

Void Hosting partner card
- The Dashboard shows one compact, clearly marked sponsored card below the
  server table, with the plan facts from Void Hosting and a disclosure that
  plans and availability are on their site.
- View plans opens `https://voidhosting.vip/minecraft` in the default browser.
  The promotion data and its on/off switch live in one constant in
  `src/partners.rs`. The app makes no tracking or network calls for the card.

Resource packs
- Every installed resource-pack ZIP is checked when the Installed list loads.
  A pack must be a valid ZIP with `pack.mcmeta` at the root, valid JSON, a
  `pack` section and a valid format declaration. A bad pack is marked
  `Cannot serve: <reason>.` and its Use checkbox and Serve this pack button are
  disabled.
- The check accepts the old `pack_format` and `supported_formats` metadata and
  the modern `min_format` and `max_format` pair added in Minecraft 1.21.9.
  Modern values can be an integer, `[major]` or `[major, minor]`, and the
  minimum must not be above the maximum.
- Merging required packs runs the same check and keeps `min_format` and
  `max_format` in the merged `pack.mcmeta`.

Open CLI on Windows
- Open CLI now starts the terminal UI in a PowerShell console that waits for
  the TUI with `Start-Process -NoNewWindow` and `WaitForExit`, then exits with
  the TUI exit code. No `-NoExit` prompt is left behind. The cmd fallback uses
  `start /B /WAIT` instead of `/K`.
- The terminal UI now reads its keys on its own reader thread without the CLI
  dispatcher holding the process stdin lock first.
- New tests check the exact PowerShell and cmd arguments. The real windowed
  release exe still needs one manual check in a PowerShell console.

Account rename
- Every signed-in account can rename itself. The owner can rename any account,
  and an admin can rename normal users. The new name follows the same rules as
  a new account and cannot match another account, ignoring case. Saving the
  same name is a no-op.
- A successful rename is saved to the user store and writes a `User rename`
  audit entry with the old and new name. A failed save restores the old name.

Checks and limits
- `cargo fmt --all --check`, `cargo clippy --all-targets -- -D warnings`,
  `cargo test --lib`, `cargo test --test ui`, `cargo test --test cli` and
  `cargo test --test packaging` are green on Windows, and the Linux workflow
  runs the same checks, smoke-starts the Linux app and builds the three Linux
  packages.
- The site's `bun test` and Worker request-limit check are green.
- The tests are headless. They do not open a real phone browser, a real
  PowerShell console or a real Minecraft client. The phone layout, the Open
  CLI terminal in the release exe and actual serving of a modern resource pack
  still need one manual check.

Unchanged rules
- Version 0.3.9 follows 0.3.8 by one patch step. No new dependency was added.
- Crafthost and its tests still use loopback only. The web panel only listens
  on `127.0.0.1` when the owner starts `crafthost-panel`, and no listening
  socket is opened before a server starts.

Publisher: Valekuriel. All texts are English.
