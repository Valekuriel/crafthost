# GitHub release notes

These are the release bodies for the Windows builds already published on the
Crafthost website. The attached binaries are those published artifacts. The
repository source is the current source tree.

## v0.2.8 — 12 December 2026

- The flat warm-grey redesign now covers all screens: title bar, sidebar,
  server view, tabs, dialogs and empty states.
- The server list is a dense table. Status, players, uptime, memory and actions
  are in one row for each server.
- Mods and plugins results use a single-column list.
- Long Players and Settings pages scroll, so their controls stay reachable at
  the minimum window size.

Asset: `crafthost-0.2.8-windows-x64.exe`

- Size: 14,925,312 bytes
- SHA-256: `94f07b3d9c80ec302caef791130bc111c2388abe61744a833c1967b6dd829098`

## v0.2.7 — 12 December 2026

- **Resource monitor.** See CPU, RAM and disk for the running server, plus CPU,
  RAM and free disk for the whole computer, refreshed every two seconds. A
  stopped server shows “—”.
- **Switch software and version.** Move an existing server between Vanilla,
  Paper, Fabric, Quilt, Forge and NeoForge. Matching plugins and mods move over;
  the rest go to a visible disabled folder with a reason, and a readable report
  stays in the app afterwards. Worlds, properties, whitelist, ops and the
  playit setting stay untouched.
- **Mods browser.** It starts on the server's own game version and loader. The
  result count is the real one.
- **Resource packs.** Crafthost hosts required packs itself and fills in the
  reachable address, on the local network or through the tunnel. Several
  required packs merge into one custom pack.
- **Pack actions.** The serve dialog always acts on the row that was clicked,
  and data packs no longer show resource-pack text.

Asset: `crafthost-0.2.7-windows-x64.exe`

- Size: 14,929,408 bytes
- SHA-256: `fd0219af1863b31ba19a61f95e6471650a6a2fa6af0a6b07a44465852b45c1f9`

## v0.2.6 — 12 December 2026

- **Mods & Plugins.** The tab is now a three-column Modrinth browser:
  server-type categories on the left, a dense result grid in the middle and
  live game-version, loader and category filters on the right. Search updates
  as you type, results keep loading as you scroll, and a project page loads
  every published version. When the server's exact game version is missing,
  the page names the closest older or newer build and the difference. A
  resource pack can be served to players with its public URL and real SHA-1
  written to `server.properties`.
- **playit.gg states.** Crafthost now separates no account, linked but email
  not verified, linked with no tunnel, and tunnel present. The hint says what
  is missing and offers **Open playit dashboard** for the next step. This is a
  warning only; it never blocks server start.
- **The tunnel survives Stop.** Crafthost keeps the same playit.gg tunnel and
  its local agent state, reuses the tunnel on the next start, and only stops
  the agent process. The last public address stays visible, greyed out, while
  the server is stopped.
- **A real player list.** The Players tab asks the server with a Minecraft
  Server List Ping for the online count and reads names from the server's own
  `list` output. A reattached server no longer looks empty. When the count is
  unknown, the app says so instead of "nobody connected".
- **Import shows the worlds.** **Import Minecraft world** lists worlds found
  in the real save folders for the Minecraft launcher, OneClient, NoRisk,
  Lunar Client, Dawn and other `.minecraft` folders. Each row shows the
  `level.dat` name, source, world version, size and last changed date, newest
  first. Click a row to import; manual folder and ZIP picks remain.
- **World version check.** Import and version migration read the world version
  from `level.dat` and compare it with the server version. When the server is
  older, a clear warning says newer chunks are dropped and regenerated, and
  names the safe path: run the server on the world's own version and keep the
  original world untouched.
- **Terms and Privacy stay accepted.** Crafthost stores a hash of each accepted
  document and opens a window only when that document's text changes. **What's
  new** still opens once per version.

Asset: `crafthost-0.2.6-windows-x64.exe`

- Size: 14,508,032 bytes
- SHA-256: `94bf5531be63f02ee9a0baf80632862e55929f3020675f61ea0fda829fc8849b`

## v0.2.5 — 12 December 2026

- Running servers keep running when Crafthost closes, updates or crashes, and the app reattaches to them with their console after a restart; a server that died meanwhile is shown as stopped unexpectedly with its last log lines.
- "Import existing folder" also takes a Minecraft world: a world folder, a whole `saves` folder or a `.zip`, and builds a ready server from it with `level-name` set, the world copied and never moved, and a name collision resolved by renaming.
- Crafthost finds installed Minecraft clients (Lunar, Dawn, OneClient, NoRisk, Badlion) by itself and offers them in Test Join, with direct server join where the client supports it and an honest "opens the client only" where it does not; a client can be switched off with one click.

Asset: `crafthost-0.2.5-windows-x64.exe`

- Size: 14,273,536 bytes
- SHA-256: `1316daf089d5877f58f33ad382b4372729cd46a89038970a2b6314258ab083e6`

## v0.2.4 — 12 December 2026

- Pro mode in the server settings is its own section now and no longer sits between the Java settings and the action buttons.
- The top bar keeps the same height and even spacing on every tab again.
- The Players tab shows each player's real Minecraft head, with cached faces and a fallback to initials.
- Scroll bars match the app style instead of the default bright ones.

Asset: `crafthost-0.2.4-windows-x64.exe`

- Size: 13,999,616 bytes
- SHA-256: `00092467a3f451c14c0b74f310ab196e9d1251a0355b8595a56d19cf672e36b6`

## v0.2.3 — 11 December 2026

- **Mods & Plugins: search and filter.** See which mods the server has not
  loaded yet, and get a warning when a restart is needed.
- **Scheduled console commands.** Up to eight per server, from every 15 minutes
  to daily, each sent to the real server console only while the server runs.
- **Console.** Shows stopped, starting, online and stopping honestly. Input is
  enabled only while the server runs, and scrollback stays with each server and
  survives a restart.

Asset: `crafthost-0.2.3-windows-x64.exe`

- Size: 13,682,688 bytes
- SHA-256: `71e08372814bf2d32830385dc843d1feffa64a5475dc6a6923178b1c7e548710`

## v0.2.2 — 9 December 2026

- **Updates install under their version name.** An update is saved and installed
  as `crafthost-<version>-windows-x64.exe`, and the old executable is removed.
  One release file stays in the folder.
- **No more Java native-access warning.** The Test Join client and server
  launches add `--enable-native-access=ALL-UNNAMED` only on Java 21 and newer.
  Java 8 and 17 start unchanged.
- **A short "What's new" window** opens once after an update. Dismiss it and it
  stays closed for that version.
- **Test Join opens the correct client.** The client jar path and the launch
  check are fixed. A missing asset index and the natives readiness are checked
  before the client starts.
- **New Mods & Plugins tab.** Search Modrinth for a server's exact Minecraft
  version and loader, then install a mod or plugin. Required dependencies
  install with it, all or nothing. Each result shows the file version. A stale
  search result is discarded, and a selection never hangs.
- **CurseForge is not implemented yet.** Search and install are not part of this
  release. The tab shows only a card that explains this.

**Known limits**

- Test Join works only with `online-mode=false`.
- Test Join uses the vanilla Minecraft client only.
- Test Join does not support Forge, NeoForge or Fabric clients.
- CurseForge search and install are not available.
- Minecraft versions below 1.6 are not supported.

Asset: `crafthost-0.2.2-windows-x64.exe`

- Size: 13,491,200 bytes
- SHA-256: `c429be1e4bc394ac2e350d96c6d81ed41901c657b1fcfd0b380f7e60fe6cf79e`

The attached binary is the published 0.2.2 artifact.

## v0.2.1 — 8 December 2026

- **Test Join now provisions and launches Crafthost's own Minecraft client.**
  Pick a version from the server catalog or Mojang's official list; downloads
  resume after interruption, are checked for integrity, and can be deleted.
  Join an offline server with a chosen player name.
- **The Files tab is a real file browser.** Name, size and last-modified
  columns with folders first; click a folder to open it, click a file to select
  it and double-click to edit. Breadcrumb navigation with Up and Root, one
  toolbar for open, delete, refresh, install and new folder, and a right-click
  menu keep actions together. Empty and unreadable folders are shown honestly,
  and a gesture guard prevents a folder double-click from activating the row
  underneath.

**Known limits**

- Test Join works only with `online-mode=false`.
- Test Join uses the vanilla Minecraft client only.
- Minecraft versions below 1.6 are not supported.

Asset: `crafthost-0.2.1-windows-x64.exe`

- Size: 12,656,128 bytes
- SHA-256: `d383e53e63843ca4c69bb6b5d5739a69b990aa91ccebbe2a1e2464a8b4229488`

The attached binary is the published 0.2.1 artifact; the repository source may
include later fixes that are not in this binary.

## v0.2.0 — 6 December 2026

- All 14 server types in one picker: Vanilla, Paper, Spigot, Bukkit, Purpur,
  Pufferfish, Leaf, Folia, Fabric, Quilt, Forge, NeoForge, Velocity and
  BungeeCord.
- Spigot and Bukkit are built with the official BuildTools, which needs Git and
  a compatible JDK. Velocity and BungeeCord use Crafthost's maintained proxy
  release lists.
- Each version picker is fed by its source's live catalog, so only versions with
  an installable build are offered. Snapshots and pre-releases appear for
  Vanilla and Paper only.
- playit.gg is the default tunnel: Minecraft Java gets a free
  `minecraft-java` tunnel and a portless `*.joinmc.link` address. Raw TCP and
  raw UDP are explicit opt-ins that may need playit Premium, and playit's own
  refusal is shown instead of calling them free. A Java server with Geyser can
  add the separate UDP Bedrock companion. First use still needs a real playit.gg
  account claim.
- Pinggy remains the no-account quick tunnel: about an hour per free session, a
  warning before expiry and a reconnect on the new address.
- The busy-port check reads Windows' TCP listener table in-process, so it no
  longer launches a throwaway helper or causes a spurious firewall prompt.
  Allowing Java through Windows Firewall remains a deliberate one-time action.
- Delete server and files is a real deletion: it stops the server, closes its
  tunnels, removes its Java firewall rules, folder, backups, schedules and
  config entry.
- Each managed Java runtime lives in that server's `.crafthost-java/`, reused
  only after a hash-verified copy. Nothing is installed system-wide, and
  JAVA_HOME, PATH, Program Files and the registry are not searched.
- Pro mode accepts a custom `.jar` or an existing server folder (including
  Forge/NeoForge args-file launches), records the chosen path, and does not copy,
  rename or delete the user's files. A custom launch is passed to Java as an
  argument list, never a shell string. Start preflights the saved setup, and
  Download and Migrate refuse while Pro mode is on.
- The in-app updater checks the release manifest, verifies the download's size
  and SHA-256, stages it and swaps the executable after the old process exits,
  naming running servers and asking before restarting them.
- **Not proven yet:** the manifest endpoint is live, but the real Windows
  self-replace still needs a release-build run before it can be called verified.

Asset: `crafthost-0.2.0-windows-x64.exe`

- Size: 12,125,184 bytes
- SHA-256: `996033ebca06849047cb8782abe8b31892a418015bc7b4cbc58683d25a06ff56`

The attached binary is the published 0.2.0 artifact; the repository source may
include later fixes that are not in this binary.

## v0.1.0 — 5 December 2026

- First public build: one-click creation for Vanilla, Paper, Purpur, Pufferfish,
  Leaf, Folia, Fabric, Quilt, Forge and NeoForge.
- Managed Java, the invite tunnel, backups and restores, migration between
  Vanilla and Paper, multiworld and gameplay presets are included.
- Kept online as an archive, unchanged.

Asset: `crafthost-0.1.0-windows-x64.exe`

- Size: 11,222,528 bytes
- SHA-256: `dda6ef72da712735b071d448d93953200a60dbdebe2ca385441679b8386c3683`

The attached binary is the published 0.1.0 artifact. It contains build paths
from the machine that produced it; the repository source is not a historical
0.1.0 source snapshot.
