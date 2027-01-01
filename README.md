Crafthost — a native desktop Minecraft server manager

Crafthost is a single-window desktop app (Rust + egui, no Electron, no browser)
for running Minecraft servers on your own machine. It is inspired by panels
such as SquidServers: pick a server on the left, and the right side gives you a
live console, launch settings, players, server files and world backups.

License
-------

Crafthost is source-available, not open source. You may read and review the
code; you may not reuse, modify, redistribute, re-license or sell it. See
[LICENSE](LICENSE) for the full terms. Copyright Valekuriel.

Build & run
-----------

Windows:

    cargo build --release
    ./target/release/crafthost.exe
    ./target/release/crafthost.exe --version

Linux x64:

    cargo build --release
    ./target/release/crafthost
    ./target/release/crafthost --version

On Ubuntu, install the native libraries listed in
`.github/workflows/linux.yml`. Debug builds also work (`cargo build && cargo
run`); on Windows they keep a console window attached for logs.

Android emulator test
---------------------

`scripts/android-emulator-test.ps1` runs the headless Android emulator test.
It installs an old APK from `dist/crafthost-0.4.3-android.apk`, checks the
in-app update to the expected build (defaults: 0.4.8-beta.2, `versionCode
400802`) and creates a Paper server in the app folder.
`dist/crafthost-latest-android.apk` is kept on the old 0.4.3 APK for this test.
See [docs/android-emulator-test.md](docs/android-emulator-test.md).

Command line and SSH
--------------------

The same executable has a headless command line. A double click without
arguments opens the desktop app; in a terminal, no arguments print the help.
Any argument runs a command. `crafthost cli` (or `crafthost tui`) opens the
interactive terminal UI, and `crafthost gui` (or `crafthost open`) opens the
desktop app. On Windows the release executable is a console program, so cmd and
PowerShell wait for CLI commands, guided `create` reads its answers from the
terminal and the terminal UI receives keys. A double click creates a private
console; Crafthost releases it and opens the desktop window instead.

    crafthost list
    crafthost status <server>
    crafthost start <server>
    crafthost stop <server>
    crafthost restart <server>
    crafthost logs <server> [--follow]
    crafthost create <name> --software <paper|vanilla|fabric|quilt|forge|neoforge> --version <v> --port <p> --ram <size>
    crafthost backup <server>
    crafthost login [user]
    crafthost logout
    crafthost node [--panel <url>] [--token <token>] [--token-file <path>] [--name <name>]
    crafthost node serve [--port <port>] [--bind <ip>]
    crafthost node pair [--address <url>] [--port <port>]
    crafthost mode install
    crafthost mode portable [--path <dir>]
    crafthost gui
    crafthost open
    crafthost completions <bash|zsh|fish|powershell>
    crafthost cli
    crafthost tui
    crafthost --help
    crafthost --version

Server names are case-insensitive. Every command calls the same `App` and
`Runtime` methods as the desktop UI; the CLI only formats output and pumps the
same background jobs. `create` uses `<data folder>/servers/<name>` unless
`--dir` is given. `--name <name>` or the first plain argument sets the name;
the other options are `--software`, `--version`, `--port`, `--ram`, `--dir`,
`--world <new|path>`, `--pro-mode` and `--accept-eula`. Run `crafthost --help`
or `crafthost create --help` for the full help and options. Every command
accepts `--help` to print that help. Exit codes are 0 for success, 1 for an
operation error and 2 for invalid arguments. Errors are one line and include a
one-line hint.

`login` and `logout` manage only the command-line session in the central panel
store and never sign the desktop app in or out. `node` runs the outbound token
heartbeat agent: it opens no local port, registers with the panel, sends load
and the server list every 30 seconds and reports offline on Ctrl+C. Give the
panel URL with `--panel` (default `https://127.0.0.1:8443`) and the token with
`--token`, `CRAFTHOST_NODE_TOKEN` or a token file. See
[docs/node-agent.md](docs/node-agent.md). `node serve` is the legacy HTTPS
listener on `127.0.0.1:38412`; `node pair` prints a short-lived pairing code,
stores the derived node token in `node_token` and opens no socket. In the app,
**Settings > Nodes > Open Nodes > Pair a node** creates a 10-minute single-use
code that the Android app or a second computer enters under **Connect as node**
(**Settings > Node** or the Hub), or in the web panel under **Nodes > Pair a
node** and **Nodes > Connect as node**. The desktop gateway listens on HTTPS port
38413 on loopback and the LAN address while a code is active; the node opens no
port and connects outbound. The older manual forms are under **Advanced**.
On a shared machine, sign out with `crafthost logout`.

`crafthost tui` opens the arrow-key menu with the server list, start/stop, live
logs, backups and the entry `Open desktop`. The desktop title bar has the
matching `Open CLI` button, which opens a separate terminal running that same
menu. Long commands print background progress and can be interrupted with
Ctrl+C.

`mode install` adds the executable's folder to the Windows user PATH and
removes the portable marker; `mode portable` removes the folder from PATH and
writes `portable.txt` beside the executable so later starts leave PATH alone.
Neither asks you to edit PATH by hand. On first start, Crafthost adds only the
normal installer folder (`%LOCALAPPDATA%\Crafthost`) or a folder that is
already on PATH; a copy in any other folder stays portable. On Linux, change
PATH in your shell profile instead. `completions` writes the shell-specific
script and, for bash, zsh and PowerShell, adds one marked block that sources
it. Open a new terminal after installing completion.

Linux support
--------------

Crafthost uses one code base for Windows and Linux. The Linux x64 port covers
creating a server, starting and stopping it, the console, the file editor and
backup restore. Java is downloaded from Adoptium as the Linux Temurin JDK into
the same per-server `.crafthost-java` layout. The app data folder follows XDG:
`$XDG_DATA_HOME/crafthost`, normally `~/.local/share/crafthost`.

Linux differences:

- Firewall rules are never changed. Test join shows the server's TCP port and
  asks the owner to allow it in the system firewall.
- playit.gg uses the vendor's Linux agent (`playit-linux-amd64`). Its account
  secret is stored in a private 0600 file instead of Windows DPAPI.
- In-app updates use the running install type. AppImages replace themselves;
  .deb and .rpm packages open in the system installer and never run apt, dnf
  or zypper as root.
- Automatic detection of Lunar, Dawn, OneClient, NoRisk and Badlion is
  Windows-only. Prism Launcher and MultiMC detection works on Linux.
- Crafthost keeps its own title bar on both systems. Test the window controls
  under the owner's X11 or Wayland desktop.

Panel and node as Linux services
--------------------------------

The repository contains systemd templates in `packaging/systemd/`:
`crafthost-panel.service` and `crafthost-node.service`. Install them as
`/etc/systemd/system/` units and enable them with `systemctl`. The panel binary
is `crafthost-panel`; the node service runs the `crafthost` binary with the
`node` subcommand. Use binaries from the same Crafthost version.

By default the panel listens on `127.0.0.1:8443` and the node on
`127.0.0.1:38412`. Change ports or the node bind address only through the
unit environment/arguments or a systemd drop-in. The template data folder is
`/var/lib/crafthost/config.json`, owned by the `crafthost` system user; server
folders such as `/srv/crafthost` stay writable for the node.

After editing a unit, run `sudo systemctl daemon-reload` and
`sudo systemctl restart crafthost-panel.service` (or
`crafthost-node.service`). Read logs with:

    journalctl -u crafthost-panel.service -f
    journalctl -u crafthost-node.service -f

The panel has no publicly trusted TLS certificate; it serves HTTPS with a
self-signed certificate and by default listens on loopback only.

Remote access from a phone on the same network or through a reverse proxy or
tunnel needs a panel access token. Start the panel on `127.0.0.1`, sign in as
an owner, create a token under **Your account > Remote access tokens**, stop
the panel, then start it with `--bind <this computer's LAN address>` (for
example `crafthost-panel --bind 192.168.1.10`). The panel refuses a
non-loopback bind until an access token exists and refuses wildcard binds.
External requests without a valid token get a token page or 403; the browser
exchanges the token once for an HttpOnly, Secure, SameSite cookie.

A reverse proxy or tunnel must keep `Host` and `Origin` as valid host names;
the panel accepts valid external hosts only when the token gate also passes.
Larger deployments can keep the panel on loopback and point Caddy or nginx at
it; the proxy must send the visitor address in `X-Forwarded-For`,
`X-Real-IP` or `CF-Connecting-IP` so the signed-in sessions list shows each
device. **Your account > Signed-in sessions** shows who is signed in, from
which address and how, and lets you end a session.

See [docs/linux-operations.md](docs/linux-operations.md) for the full service
setup, Caddy and nginx examples, and the upgrade and rollback steps.

The GitHub Linux workflow builds and tests on `ubuntu-latest`. It runs the same
format, clippy, library-test and headless UI-test commands, smoke-starts the
release binary under Xvfb, then builds and uploads exactly three packages as a
workflow artifact:

    crafthost_<version>_amd64.deb
    crafthost-<version>-1.x86_64.rpm
    Crafthost-<version>-x86_64.AppImage

It does not publish a release. Each package installs the same single binary at
`/usr/bin/crafthost`, a desktop entry and a 256 px icon. The AppImage also adds
its menu entry and icon to `$XDG_DATA_HOME` on first run.

What's new in 0.4.8
-------------------

Crafthost 0.4.8 is the stable release for Windows, Linux and Android. It includes every change from 0.4.8-beta.1 and 0.4.8-beta.2. The app shows version 0.4.8 and Android versionCode is 400890. See [RELEASE-0.4.8.md](RELEASE-0.4.8.md) for the complete notes.

- Web panel: saving server Settings works on a real Minecraft server again. Minecraft writes escaped values such as `level-type=minecraft\:normal` and `motd=§6Hello\: world`; the form refused the escaped level type with "Choose a level type". It now shows and accepts the plain values, and the desktop and terminal MOTD editors show the plain text too.
- Web panel: the server status stays current on every tab. Before, a server started or stopped from Files, Backups, Settings or a phone card stayed on "Starting" or "Stopping" until the page was reloaded.
- Web panel: saving Settings while the server is running now says that a restart is needed to apply the changes (the whitelist toggle applies live). After creating a server, the short step list replaces the long progress output, and the MOTD field and "Start the server after creation" are cleared for the next server.
- Downloads: the Devices & downloads card in Crafthost settings and the About & updates card in the web panel list every system with a direct link to its newest file, this device first. With Beta selected, both open the beta files they name instead of the stable routes.
- Updates: desktop, Android and the web panel share one Stable or Beta choice, and switching the channel in the web panel runs the update check at once. A running beta on Stable now says that no newer stable release is out yet and that the next stable release replaces the beta automatically.
- **Move to installed** now works in place when `crafthost.exe` already sits in the standard Crafthost folder with a portable marker, and the installation hint explains that in-place switch.
- Web panel: server cards update the player count, memory and Java values every few seconds even when the status stays the same. Running phone cards show one Play button for the console instead of a second Open console button, the always-empty Uptime row is gone, and the Settings explain the less obvious switches (Online mode, whitelist, Force game mode, Hardcore, Level type and Level seed), and a failed settings load or a fast server switch no longer leaves the previous server's values in the form.
- A server that stops at once because its port is already in use now points to the port field in server Settings, where it can be changed on desktop, Android and the web panel.
- Linux .deb beta packages write their metadata version as `0.4.8~beta.N` and .rpm beta packages use version `0.4.8` with release `0.beta.N.1`, so the stable `0.4.8` package is always newer than its beta builds; the published file names keep the hyphen. Installers of the 0.4.8-beta.1 .deb need `sudo apt install --allow-downgrades ./crafthost_0.4.8-beta.2_amd64.deb` once.
- The website beta feed stays on the newest beta when GitHub cannot be reached, keeps long release notes under the updater's 16 KiB limit and names the newest beta on the roadmap without a manual edit.
- Desktop Server Assistant, `crafthost create` and the web panel preflight show the same network drive warning as a non-blocking Folder note, so creating a server there still works.
- Getting started: the desktop empty screen and the web panel empty lists now give the first steps. The web panel create form prefills Paper, the latest stable Minecraft version, 4096 MB memory, port 25565, 20 players and Start after creation. It explains what a node is, and it shows a plain hint when a server or Java download takes longer than nine seconds. A missing Java runtime now points to Install Java in the server's Startup tab. The desktop assistant says that the Java download is about 200 MB.
- Web panel create and Modrinth installs: the create form warns when the folder is on a network drive (`\server\share` or `//server/share`), explaining that servers there can be slower, file locks can fail and backups take longer, so a local folder is more reliable. Installing a Modrinth modpack or file shows a busy button label and a status line while every file hash is checked, with a slow-install hint after nine seconds that says to keep the page open; searching Modrinth and loading a project's versions also show status lines and a slow hint after nine seconds.
- Test join: when the server uses online mode and Crafthost has detected an installed Minecraft client, Test join now selects that client and its account by itself, with no settings change. A manual choice is kept, and offline-mode servers still use the Crafthost test client.
- Phones and long names: the web panel's Send command button fills the row under the input and file names start at the left with their label above. Long server titles and world names wrap in the web panel, while the desktop sidebar and world picker shorten them with an ellipsis and show the full name on hover.
- Storage and network: file, upload, ZIP, install and web panel backup errors now explain a full disk and say to free some space and try again. A brief panel network drop keeps the current screen and console input usable, shows one reconnect notice that servers keep running, and clears it on the next answer.
- Web panel: the top bar shows the running Crafthost version and an Update ready pill when a newer build is available. Saving server names, settings, startup, schedules, sharing, members, tasks, API keys, access tokens and account forms keeps keyboard focus on the control you used, rebuilt lists keep focus on the same or next control, and the account creation and own-password forms no longer share a password field. Offline, the create form says to type a version such as 1.21.4, and choosing a node updates the capacity hint and preflight check once.

The 0.4.8-beta.1 and earlier notes below are included in this release.

The 0.4.5 notes below are included in this release.

Web panel player lists now reach a running server as live console commands: whitelist adds and removals use `whitelist add`/`whitelist remove` in online mode, offline-mode whitelist edits write the offline UUID and send `whitelist reload`, and operator and ban changes use `op`/`deop`, `ban`/`pardon` and `ban-ip`/`pardon-ip`.

- Saving server settings in the web panel now applies the `white-list` toggle to a running server with `whitelist on`/`whitelist off`, and writes `server.properties` after the server's own rewrite so the saved MOTD, player limit and other values stay after stop.
- Backups created from the web panel while a server is running now pause autosaving with `save-off`, flush the world with `save-all flush`, wait for the flush, and resume saves with `save-on`; the archive contains the world folders like the desktop app.
- Backups skip Minecraft's locked `session.lock` file, so Windows can archive a running world without a file-lock error.
- The web panel sidebar keeps server rows and node cards inside the rail: long server and node names truncate with a tooltip, nodes render as compact two-column cards, and buttons stay on one line with their labels attached.
- Modrinth results keep the author, download count and latest version on one line instead of breaking them mid-word.
- The settings server name input and label match the other fields, including a visible focus ring.
- Your account forms pack into two balanced columns on desktop and one column on phones, with the password form in the same grid as the other forms.
- The players and settings pages now explain that edits reach a running server live instead of asking for a manual reload.
- Rotating a node token in the web panel now keeps the one-time token box and its Copy and Hide buttons visible; status notices no longer overwrite it.
- Account management in the web panel follows the server's role rules: admins only see actions for normal user accounts and can only create users, while accounts a signed-in user cannot manage, including their own, stay read-only.
- The audit log keeps time, user, action and target on one line and wraps long details inside the detail column; the Accounts and Audit pages now offer a Back to servers button on desktop.
- The player list form keeps each label attached to its field in one compact row instead of wrapping the reason field away from its label.
- The Installed tab now explains why a resource pack cannot be served: the ZIP needs a valid `pack.mcmeta` at its top level with `pack_format` or `supported_formats`, or `min_format` and `max_format` on Minecraft 1.21.9 and newer. A pack without these stays installed, but Minecraft would reject it for players, so Crafthost does not offer it for serving.
- Creating a server in the web panel now shows errors inside the create form, so a failed attempt is visible without an open server and on phones. The node picker shows the chosen node's free memory and disk space, the Create button stays disabled with a clear reason while no node is online, and the folder field explains that it needs a full path on the node that is new or empty.
- When the web panel cannot load the audit log, the server list or the node list, the error now appears inside the Audit page, under the server table or in the Nodes section instead of updating a notice on another page.
- The Windows release executable is now a console program. PowerShell and cmd wait for `crafthost create` and `crafthost cli`, guided server creation reads its answers from the terminal, and the terminal UI receives keys again. A double-click still opens the desktop window without leaving a console behind, and update relaunches open no console window either.
- Tab completion for bash, zsh, fish and PowerShell now lists the current commands (`login`, `logout`, `gui`, `help`) and the `node` and `create` options (`node serve`, `node pair`, `--panel`, `--token-file`, `--world`, `--pro-mode`, `--accept-eula`).
- The terminal interface now enforces view-only shares: Start, Stop, Backup and the Backups screen show a clear refusal and change nothing. The TUI start path no longer bypasses the control-access check.
- Starting a server from the CLI or the terminal interface now writes a `Server start` entry to the audit log, like a start from the desktop app or web panel. Stop, restart and backup entries are unchanged.
- When the web panel cannot load the signed-in account, the error now shows at the top of the Your account page. Before, the message landed in the success boxes of the account forms.
- When the browser loses the connection to the web panel, actions and sign-in now explain that the panel cannot be reached and should be started or checked, instead of showing the browser's raw `Failed to fetch` message.
- The terminal interface now offers Restart server on the server screen. It follows the same control-access rule and reports when the server is not running.
- The terminal interface now marks servers on an offline node as Node offline in the server list and on the server screen, with the last contact time, instead of showing the old local state.
- `crafthost list` and `crafthost status` now show Node offline for a server on a disabled or missing node, and status adds the last contact time instead of showing the old local state.
- A server card in the desktop library now shows the node name for servers on another node, and the library summary says in this library instead of on this computer when remote servers are present.
- The web panel shows a server load error in the main area when no server is open, so the mobile Servers view never shows the old empty message after a failed load.
- CLI start, stop, restart and backup now stop at once with the node reason when a server's node is missing, disabled or offline, instead of waiting for a timeout.
- Desktop Backups, Settings, scheduled commands and Server files now say Node offline when the server's node is unreachable, instead of showing View only or asking for owner access.
- Desktop Mods & Plugins now tells you to use the web panel for a server on another node, instead of browsing the local folder path on this computer.
- `crafthost logs` now reads the console of a server on another node from that node and follows new lines with --follow, instead of looking for a local logs/latest.log. A missing, disabled or offline node fails with the node reason.
- The terminal interface now refreshes remote servers once a second and shows their last node console lines on the Live log screen instead of looking for a local logs/latest.log.
- TUI Backups and MOTD for a server on another node no longer read or write the local folder path; they point to the web panel or desktop app, and an offline node shows its reason.
- The desktop library summary now names servers whose node is offline instead of counting them as stopped.
- `crafthost status` now reads the port of a server on another node from that node's server.properties instead of a local file, and shows - while the node is offline.
- The TUI server screen now shows the port read from the node for a remote server instead of the local folder port, and reads server.properties when you open the server.
- `crafthost list` now reads the port of a server on another node from that node and shows - while the node is offline, instead of a local fallback port.
- The terminal interface now marks view-only shares in the server list and on the server screen, so the access level is visible before an action is refused.
- The TUI Backups screen now also shows that a view-only share cannot create a backup.
- Desktop Settings no longer shows the local MOTD and icon editor for a server on another node; it points to the web panel or Files tab instead of writing to the local folder path.

Java runtime
------------

Java is **not** bundled, and Crafthost never loads, launches or recommends a
system-wide Java. `JAVA_HOME`, `PATH`, Program Files and the registry are not
searched. When Crafthost installs Java for a server, it places a verified
runtime **inside that server's folder**, at `<server>/.crafthost-java/`, and
Start launches the absolute java executable inside that folder (usually
`<server>/.crafthost-java/bin/java.exe` on Windows or
`<server>/.crafthost-java/bin/java` on Linux, or the nested JDK root's `bin/`
executable) with `std::process::Command`; there is no shell command string.

The one download per Java major goes through the official [Adoptium API](https://api.adoptium.net/v3)
as a Temurin **JDK** (`image_type=jdk`) for the host OS/architecture. Crafthost
asks for the release's published SHA-256, downloads into a hidden staging
folder, verifies the archive, unpacks it, records the executable and full-tree
SHA-256 in `.crafthost-java.json`, and only then exposes it. Cancel is safe at
every point; a failed download, checksum, cancellation or replacement leaves
the previous runtime and no half-written folder. The dialog shows download and
unpack progress. If Adoptium is unreachable, it links to the manual Temurin
download page.

Runtime resolution on Start (and when Settings installs for a server) is, in
order:

1. a verified `.crafthost-java` runtime in **this** server's folder;
2. a verified runtime for the same major in **another server folder created by
   Crafthost** — it is copied into this server's folder, then the copied tree
   is hashed again and compared before use; reuse saves the download, and each
   server keeps its own independently removable copy;
3. the one shared download cache at `%APPDATA%\Crafthost\java\temurin-<major>\`
   on Windows or `$XDG_DATA_HOME/crafthost/java/temurin-<major>/` on Linux,
   copied into the target server and verified the same way;
4. only if none of those exists, an Adoptium download of that major into the
   shared cache, followed immediately by a verified copy into the server.

This is why a second server needing Java 21 does not download another 200 MB
JDK: it reuses the first server's verified copy or the one cache copy. The
shared cache is only a download source, never a launch location. A directory in
that cache without Crafthost's manifest is never adopted or launched; Settings
lists it as an unverified legacy cache so its disk usage can still be reclaimed.
Settings shows
the runtime path, its origin (`server folder`, `reused from <server>`, or
`downloaded from Adoptium`), its disk usage, how many server-folder runtimes
exist and the shared download cache. **Remove Java runtime…** warns that the
server still references its copy and deletes only that server's
`.crafthost-java` folder; **Remove cache…** deletes only the shared archive, so
servers keep their own copies.

Version mapping used by the built-in manager (the jar's own class-file/Paper
metadata can raise it; the selected game supplies the minimum for every
software type):

| Target | Java major | Where the requirement comes from |
| --- | --- | --- |
| Legacy Forge and Spigot/Bukkit BuildTools for Minecraft 1.16.5 and older | **8** | Forge's own [1.12.x documentation](https://docs.minecraftforge.net/en/1.12.x/gettingstarted) requires JDK 8; Spigot's [BuildTools guide](https://www.spigotmc.org/wiki/buildtools) says Java 8 below 1.17 |
| Vanilla/Paper/Fabric/Quilt/Forge/NeoForge for Minecraft 1.17–1.20.4 | **17** | 1.17's minimum is Java 16 and 1.18–1.20.4 require Java 17 in [Mojang's version data and changelogs](https://minecraft.wiki/w/Tutorial:Update_Java); Paper [recommends Java 17](https://docs.papermc.io/paper/getting-started) for 1.17–1.19. Crafthost deliberately uses the maintained Java 17 LTS instead of the obsolete 16 for 1.17 |
| Minecraft 1.20.5–1.21.11 (Vanilla and Paper) | **21** | Mojang's [1.20.5 release notes](https://www.minecraft.net/en-us/article/minecraft-java-edition-1-20-5): “The game now requires Java 21”; Paper's [requirements table](https://docs.papermc.io/paper/getting-started) lists Java 21 for 1.20–1.21.11 |
| Minecraft 26.1 and newer, including the current 26.x releases | **25** | Paper's [requirements table](https://docs.papermc.io/paper/getting-started) lists Java 25 for 26.1+; each Mojang version JSON in the [official manifest](https://piston-meta.mojang.com/mc/game/version_manifest_v2.json) carries `javaVersion.majorVersion`, and 26.x class files are major 69 (Java 25) |

The server jar remains the final authority for Vanilla/Paper: Crafthost reads the
class version from the vanilla bundler/main class, Paper's `version.json`, or the
highest base class for another repackaged jar, and combines it with the selected
game version's minimum for every software type. Settings names the requirement.
If this server's own runtime is older than the jar requires, production starts
the managed Java job for that exact major and launches only after the verified
copy is in the server folder; it never switches to a shared-cache or
other-server executable for launch. *Automatic* therefore means this server's
own verified runtime, with the same copy-or-download resolver filling it in.
Every software type combines the jar metadata with the selected Minecraft
version (8 for pre-1.17 Forge, 17 for 1.17–1.20.4, 21 for 1.20.5–1.21, 25 for
26.x). Loader servers additionally use their launcher metadata, while a
Vanilla/Paper server gets the same version minimum before its jar is read.

In-app updates
--------------

The app version comes from `Cargo.toml`; the CLI, web panel, About window and Android build read the same version, and the Android Gradle build derives `versionCode` from it. There is no hard-coded "newest version" in the UI. One check runs after startup, and **Crafthost
settings → Updates → Check for updates** always performs a manual check. The **Crafthost settings** button in the top bar opens it, with or without a
server selected. The same card is used on Windows, AppImage, .deb, .rpm and
Android installs. It shows the installed version, the newest feed version for
Windows, Linux and Android, download progress and a plain error message.

The settings page is grouped into General, Appearance, Updates, Devices &
downloads, Network & nodes, Account & access, Feedback and About & version.
Android shows only the groups that apply there. Devices & downloads lists the
newest build for every system from the update feed, this device first and
marked **This device**, with a direct button for each file. On Stable those
links open the site routes `/download/windows-x64`, `/download/linux-deb`,
`/download/linux-rpm`, `/download/linux-appimage` and `/download/android-apk`;
with Beta selected, each link opens the beta pre-release file it names. The
web panel's What's new dialog lists the same files after Check for updates, and
choosing another channel there runs the check for the new channel at once.

The check uses the Crafthost site's release manifest at
`https://crafthost.freebuff.site/updates.json` with a short timeout and a
16 KiB response cap. The Stable channel (default) reads that URL; the optional
Beta channel appends `?channel=beta` and gets the newest GitHub pre-release,
or the next stable release once it is newer than the running beta. The channel
choice is stored in the shared Crafthost settings (`config.json`), so desktop,
Android and the web panel use the same channel; a channel that 0.4.8-beta.1
saved in `update-state.json` is taken over once on the first start. Old
preferences without a channel use Stable. The stable feed never contains pre-releases. On Linux the .deb package writes the
beta version as `0.4.8~beta.N` in its package metadata (the published file
name keeps the hyphen), so the stable `0.4.8` package is always newer than its
betas; the .rpm uses version `0.4.8` with release `0.beta.N.1` for the same
order. The live endpoint serves the published release, and the
checks below prove the client path against a loopback server. One check runs
at startup and a background check repeats every six hours while the app stays
open. A missing endpoint, offline network or malformed response only shows an
informational message; it never blocks the app or prevents a manual retry.

The updater decides installed versus portable from the running file. A copy
whose folder is on PATH (for example `%LOCALAPPDATA%\Crafthost`,
`/usr/bin` or `/usr/local/bin`) is installed. A copy in a freely chosen folder,
or any copy with `portable.txt` beside it, is portable. Windows ignores case,
quotes and trailing separators in PATH entries and compares canonical paths;
Linux compares the executable's folder with the `PATH` entries.

The manifest is exactly:

```json
{
  "version": "9.9.9",
  "download_url": "https://crafthost.freebuff.site/downloads/crafthost-9.9.9-windows-x64.exe",
  "sha256": "64 hexadecimal characters",
  "size": 12345678,
  "notes": "optional release notes",
  "linux": {
    "appimage": {
      "download_url": "https://crafthost.freebuff.site/downloads/Crafthost-9.9.9-x86_64.AppImage",
      "sha256": "64 hexadecimal characters",
      "size": 12345678
    },
    "deb": {
      "download_url": "https://crafthost.freebuff.site/downloads/crafthost_9.9.9_amd64.deb",
      "sha256": "64 hexadecimal characters",
      "size": 12345678
    },
    "rpm": {
      "download_url": "https://crafthost.freebuff.site/downloads/crafthost-9.9.9-1.x86_64.rpm",
      "sha256": "64 hexadecimal characters",
      "size": 12345678
    }
  }
}
```

`version` is real SemVer after an optional leading `v`; a pre-release is lower
than its release. Build metadata (`+build`) does not make a version newer; the
optional numeric `build` field does, so the same version with a higher build
counter is offered as an update. `size` is
required, must be at most 64 MiB and must match the downloaded file. `sha256`
is required and must match the file byte-for-byte. `download_url` must be HTTPS
(loopback HTTP is accepted only by tests). The top-level fields are the Windows
EXE. The optional `linux` object holds the three Linux packages; a Linux client
selects its own entry and rejects the feed if that entry is missing. The
download is written to a `.part` file, checked, and only then renamed to the
staged name. A failed or cancelled download removes the part file.

Installed copies install updates themselves. On Windows, the helper waits for
the old process, verifies the staged EXE again, swaps it into place with the
old file kept as `crafthost.exe.old`, and relaunches it. An AppImage downloads
the new file next to the old one, verifies the SHA-256, keeps the old file as a
`.old` backup, and a helper replaces the target with one atomic rename, then
relaunches it. The launch path never contains a partly written file. An
installed .deb or .rpm package uses the existing system installer route:
**Open installer** hands the verified package to the desktop's system
installer and the card also shows the exact copyable command (`sudo apt
install`, `sudo dnf install --nogpgcheck`, or `sudo zypper install
--allow-unsigned-rpm`). Crafthost never calls a package manager as root. A
portable copy downloads and verifies the file, names its exact path in the app,
and stores the version as done in `update-state.json`; it does not replace
itself. Permission failures and write errors name the path and what to check.
A helper failure is recorded for the next launch instead of being silent. The
Windows self-replace and the AppImage helper are mock-tested here; a real
release install still needs a real run. On Android the verified APK goes to
Android's own package installer through `PackageInstaller` with progress and
plain error messages (missing "Install unknown apps" permission opens that
setting once; a different signing key or dismissed dialog stops with a clear
message and no retry loop). The installed app keeps `targetSdk = 28` so its
managed Java runtime can still start; because of that Android shows one
system confirmation before installing, while the old installer intent stays as
fallback.

If any server is running, **Install and restart** first names every affected
server and asks. **Update on exit** is the safe choice: the verified update is
scheduled for shutdown, then installed and relaunched. At install time each
named server is asked to stop normally and Crafthost stays open for up to 30
seconds until it exits before replacing the executable; if one does not finish
stopping, the update is cancelled instead of killing it. The app refuses to
install while a Java/runtime or software install, restore, migration, backup,
file/catalog install, playit.gg claim, or tunnel connection is still in flight.
A mandatory update starts its download and install without blocking the normal
window first. The blocking **Mandatory update** screen appears only when the
download or install fails; the user can retry or continue for this session. A
portable mandatory copy downloads the verified file, names the path and marks
it done without blocking. A skipped version is stored in `update-state.json`
and is not offered automatically again; manual checks still show it. After a
successful relaunch,
Crafthost settings shows **Updated to** the new version, and a short **What's
new** window lists the changes for that version once. Its content is compiled
into the app (no network call and no HTML); the last version the user ran is
one field in `config.json`, so **Got it**, Escape or the close button hides the
window and the next start of the same version does not open it again. An
in-app update also shows the window when the older build had no stored field; a
manual EXE replacement from such a build cannot be detected.
Relaunches are never silent with servers running, and a failed check or download
is retryable from the same card.

Feedback and instance heartbeat
--------------------------------

The desktop app's Feedback card in Crafthost settings and the web panel's
Feedback entry (top bar and phone navigation) open the same small form: a
category (Bug, Idea or Praise), a 1-5 rating and a 10-2000 character message.
The desktop app posts directly to the Crafthost site's public `/api/feedback`;
the web panel sends JSON to its own `/api/feedback` endpoint, which validates
the fields, limits each account to 5 messages per hour, and relays one
URL-encoded form request to the site. The browser never calls the public site,
and no feedback is written to the panel store, audit log or browser storage.

While the desktop app is open, it sends one anonymous heartbeat at startup and
then once a minute (the random install ID, app version, `windows` or `linux`,
and how many Minecraft servers are in the Running state, clamped to 0-50). The
website adds up the running counts from heartbeats seen in the last two
minutes, so an open app with no running server adds zero. No server names,
folders, ports or player data are sent. On a clean exit it also sends one
best-effort heartbeat with `"stopped": true` to the same
`/api/instances/heartbeat` endpoint. The goodbye runs on a detached thread with
a short timeout: a failed or slow site never blocks or delays exit and shows no
error. When sharing anonymous usage is off, neither request is sent. A worker
that handles `stopped: true` deletes that install's row at once so the live
counter drops within seconds.

Desktop start chooser and hub
------------------------------

On launch, the desktop app asks which view to use on a flat dark grey/amber
screen: **Desktop servers** (the normal server manager), **Web panel** (opens
the local panel in the browser) or **CLI** (opens a terminal with the console
interface). The last used mode is marked, and *Don't ask again* remembers the
choice. Crafthost settings → **Startup** can turn the question on or off at any
time and change the remembered choice.

The top-bar **Hub** button is always available, even with no server running.
It switches between Desktop servers, Web panel, CLI, Settings and Accounts, and
shows the panel status with **Open again** and **Stop panel**.

Choosing **Web panel** starts the panel service when it is not running, on a
free loopback address (`127.0.0.1`) chosen by the operating system, waits until
it answers and opens the browser. The signed-in local account is signed in
automatically with a short-lived single-use token (60 seconds, stored only as a
SHA-256 hash, recorded in the audit log); a signed-out desktop app opens the
normal panel sign-in. Normal sessions, CSRF checks, rate limits and audit
entries stay in place. The desktop UI shows the loopback address without
listing open ports.

In the web panel, owners and admins have an **Accounts** view with each local
account's role, creation time, last seen time, enabled state and whether a
password is set, plus a short explanation of what each role can do. Every
signed-in user has **Your account** to see their own account, change their
display name and change their password (with current password, strength hint,
clear errors and a success message). The desktop **Accounts** hub entry opens
the panel's `/accounts` page and starts the panel if needed; if the panel
cannot start, the built-in Users & access window opens instead.

Pro mode
--------

Every server has a per-server **Pro mode** toggle in Settings. It is off by
default; one-click servers keep the behaviour described below unchanged.

With Pro mode on, Crafthost stops choosing or replacing that server's jar,
folder or launch command, and stops making config edits on its own, but keeps
running it: Start/Stop, the console, Files, player actions, backups, the public
tunnel and deletion all still work.

- **Your jar, your folder.** *Choose custom jar…* accepts a local `.jar` that
  is a readable JAR with an existing Java main class or a known server entry
  point. *Choose existing folder…* accepts either:

  - a folder with a launchable root server jar, or
  - a modern Forge/NeoForge (loader) folder with no root jar, which launches
    through the platform's generated args file, normally
    `libraries/.../win_args.txt` on Windows or `libraries/.../unix_args.txt`
    on other platforms.

  Crafthost records the chosen path and the software it detected; it does not
  copy, rename or delete the user's jar or files. A bad jar or folder is
  rejected and leaves the saved config unchanged.
- **Your launch.** A non-empty full custom launch field replaces Crafthost's
  normal computed memory/JVM/jar-or-loader/server arguments. Crafthost splits
  it into an argument list with quote support and passes the arguments
  separately and directly to Java; it never builds or runs a shell string.
  Settings shows a **display-only command preview**. When a managed or
  configured Java path is known, it includes that path; when no runtime exists
  yet, it says the Java path is unresolved. The preview's quoting is
  approximate; the real launch uses the exact parsed argument list. Warnings
  cover an unclosed quote, a missing entry point, a `-jar` with no file, and
  implausible memory. *Reset launch to Crafthost defaults* clears the full
  custom launch and restores fixed defaults: **1024 MB initial / 4096 MB
  maximum memory**, Crafthost's standard JVM flags and `--nogui`. It does not
  compute a recommendation from player count, version or software. It keeps
  the chosen jar or folder and any detected loader args file.
- **Your config.** The Pro card opens `server.properties`, `eula.txt`, common
  root loader configs, and existing files under `config/` and plugin folders in
  the normal Files text editor. Save and Reload write/read the file exactly as
  UTF-8 text. Crafthost does not validate config syntax and never executes a
  config file as a command; the server may read the file on its next start.
  The editor has the existing 1 MiB UTF-8 limit.
- **No silent replacement.** On Start, Crafthost preflights the saved Pro
  setup (and any unsaved Settings draft before writing it). If the folder, jar
  or launch target is missing or invalid, it reports the problem and opens
  Settings instead of downloading or repairing over the setup. Download and
  Migrate refuse while Pro mode is on, including a Pro selection that has not
  been saved yet; the background completion path also refuses to adopt a
  different jar or launch into a Pro config. Turn Pro mode off and save if
  Crafthost should install or migrate a jar.
- **The Java exception.** Java stays Crafthost-managed and hash-verified in
  Pro mode. Pro does not provide an arbitrary external Java picker in
  production, and Start may still resolve or install the required per-server
  runtime. That is the deliberate exception to "no app choices".
- **Same guarantees.** Pro mode does not bypass the DPAPI-protected playit
  secret, playit.gg's account and plan rules, the explicit Bedrock opt-in,
  firewall handling, real deletion or the no-shell rule. A custom jar is the
  user's file: Crafthost does not verify its contents against a vendor hash the
  way it verifies its own downloads.

What it does
------------

First-run and one-click defaults
- The New Server dialog pre-selects the newest stable Mojang release and the
  recommended live loader build for the selected software. Changing the game
  version resets the loader choice so a build from another game cannot linger.
- *Create server* stays disabled until a real Mojang release is selected, so the
  primary flow cannot register a jarless server before the catalog arrives.
- It picks a free TCP port automatically, skipping ports already claimed by a
  configured server. Port checks never write a helper executable or start a
  subprocess: Windows reads its IPv4 listener table with `GetExtendedTcpTable`
  and the fallback binds only loopback, so opening the dialog cannot trigger a
  Windows Firewall prompt. If a manually chosen port is busy, the dialog names
  the port and, on Windows, the owning process from that same table; creation
  is refused until the port is free.
- Player count controls the starting heap: 2 GB for up to 10 players, 4 GB for
  11–20, 6 GB for 21–40 and 8 GB above that. The dialog shows the recommendation
  and its reasoning; moving the memory slider pins the user's override. Presets
  also set a sensible player count (SMP/Creative 20, PvP 32, Hardcore 10).
- The world folder name and MOTD are derived from the server name when left
  blank (`My server` → `my-server` and `My server · hosted by Crafthost`). Both
  can be edited before creation and are written to `server.properties` together
  with the chosen port and max players after the gameplay preset.
- The dialog shows the detected LAN IPv4 address and the exact join address, so
  a friend on the same network can connect without research. The address comes
  from resolving this computer's own name; the dialog does not open a wildcard
  socket or any other LAN-interface listener.
- *Start the server automatically when it is ready* is enabled by default. The
  server starts after its jar/loader install completes, provided Java is
  available; otherwise the normal Java guidance is still shown and no process
  is left behind.

Reachability and invite tunnel
- The join dialog has an optional *Invite friends without port forwarding*
  checkbox. On Windows and Linux, [playit.gg](https://playit.gg) is the only
  invite relay and the default; older Pinggy settings are migrated to playit.gg
  when the config loads. Android has no playit agent, so Android offers Pinggy
  only and new Android servers default to it; the app states that instead of
  showing a playit flow that cannot work. The setting is opt-in and persists.
- **playit.gg** is the durable default. Crafthost downloads the official
  `playitd` release from GitHub, requires the SHA-256 digest published with the
  release asset, installs it through a staged file, and runs it only while at
  least one invite-enabled server is running. The agent secret is stored with
  Windows DPAPI for the current user. The account link is a one-time browser
  claim: the app shows a code and `https://playit.gg/claim/<code>`, opens it in
  the browser, polls playit's setup endpoint, exchanges an approval for the
  agent secret, and reports waiting, approved, expired and retry states.
- playit's upstream `playitd` currently reads its secret from a file or its IPC,
  not from `SECRET_KEY`; Crafthost also passes `SECRET_KEY` in the child
  environment, but the agent uses a user-profile-scoped handoff file whose path
  (never the secret) is on the command line. That file is deleted after a short
  grace period, when the agent is stopped, and on the next start if a crash left
  one behind. The long-lived copy is DPAPI-protected.
- Tunnels are created through the Agent-Key API (`/v1/agents/rundata`,
  `/v1/tunnels/create`, then `/v1/tunnels/list` for the public address).
  **Minecraft Java game servers use playit's free `minecraft-java` tunnel type
  by default.** The request is
  `protocol: {"type":"tunnel-type","details":"minecraft-java"}`, an agent origin
  with `local_ip`/`local_port` fields, and
  `endpoint: {"type":"region","details":{"region":"global","port":null}}`.
  Its public address is a hostname such as `quiet-forest.joinmc.link` without a
  required port. Proxies and unknown services are **not** silently given that
  tunnel; they must explicitly choose raw TCP or raw UDP. Raw tunnels
  are playit's `raw-ports` protocol with `port_type` `tcp`, `udp` or `both` (the
  agent-key schema spells the combined value `both`, not `tcp+udp`), one port,
  and a `software_description`. Raw TCP/UDP may be Premium; Crafthost never
  blocks them from the plan locally. It sends the actual create request first,
  keeps playit's exact HTTP status/body on refusal, and offers the free Java
  tunnel where it applies.
  A server with a UDP listener (Bedrock, or Geyser's Bedrock side) can choose
  **Raw UDP**; it sends `port_type: "udp"` and exposes a host:port address.
  Geyser's Bedrock port defaults to 19132 and is editable. Selecting raw UDP as
  the primary tunnel for a Java server replaces the Java TCP address while it is
  active; Crafthost labels that trade-off before the request. A Geyser Java
  server can instead tick the separate raw UDP Bedrock companion, which keeps
  the Java address primary and adds the UDP address alongside it. The optional fallback is a second
  tunnel to the same local port; both addresses share the same agent and network,
  and the UI says playit may refuse the fallback when no allocation is left while
  the primary stays live.
  `/tunnels/list` supplies playit's actual account-wide TCP and UDP allocations
  (`allowed`/`claimed`), which are checked before a premium raw tunnel is created
  instead of a guessed tunnel count. The free plan allows four port allocations
  and global-only routing; Premium raises that to 16 ports and adds regional
  tunnels and more agents. The UI says that without inventing a free agent count.

  Sources: playit.gg's [pricing grid](https://playit.gg/pricing) marks Minecraft
  Java as free and TCP/TCP+UDP as Premium, with the example
  `survival-smp.joinmc.link`; its
  [Premium support page](https://playit.gg/support/playit-premium) documents
  global-only free tunnels and 4→16 ports; playit-agent issue
  [#127](https://github.com/playit-cloud/playit-agent/issues/127) records the
  maintainer's confirmation that raw TCP cannot be created on the free tier. The
  official [Minecraft plugin's tunnel manager](https://github.com/playit-cloud/playit-minecraft-plugin/blob/master/src/main/java/gg/playit/minecraft/PlayitManager.java)
  uses exactly `TunnelProtocol.TunnelTypeDetail(MinecraftJava)`, an agent origin
  and the global region, and reads the first `ConnectAddress.Auto` address;
  [its request types](https://github.com/playit-cloud/playit-minecraft-plugin/blob/master/agentkey_schema.ts)
  define `tunnel-type` / `minecraft-java`, `raw-ports` with `PortType`
  `"tcp" | "udp" | "both"`, the agent config, the address variants and the
  create-error codes. The Agent-Key enums in
  [playit-agent's API client](https://github.com/playit-cloud/playit-agent/blob/master/packages/api_client/src/api.rs)
  define the exact `RequiresPlayitPremium`, `AccountPortLimitReached`,
  `RanOutOfPorts`, `NoPortsAvailableOnIp`, `AgentOverLimit`,
  `RequiresVerifiedAccount`, `InvalidTunnelConfig` and name/agent reasons
  Crafthost preserves in its error text. It also explains
  `RegionNotSupported`, `TunnelTypeBlockedOnRegion`,
  `EndpointDoesNotSupportProtocol`, `PortAllocDoesNotMatchPortDetails`,
  `PortAllocCurrentlyAssigned`, `InvalidSoftwareDescription`, and the
  dedicated-IP/gateway refusals; an unrecognised code is kept verbatim instead
  of being guessed. Known create refusals use HTTP 400 with
  `{"status":"fail","data":"<code>"}` (the generated
  [API client schema](https://github.com/playit-cloud/playit-api-java/blob/master/docs/TunnelsCreatePost400ResponseOneOf1.md));
  auth failures are HTTP 401 with
  `{"status":"error","data":{"type":"auth","message":"InvalidAgentKey"}}`.
  Crafthost keeps that status/body in the error it shows, and reads the account
  port allocation directly instead of treating four *ports* as four tunnels.
- Stopping or deleting a server deletes its playit tunnels. The shared agent is
  stopped when no server uses it. Tunnel creation and address polling run off
  the UI thread and can be cancelled. Tunnel ids are remembered locally (never
  the secret) so a crash can retry their deletion at the next start instead of
  silently consuming free-plan slots.
- **Pinggy** is the Android-only relay. It needs no
  account and no system `ssh`: Crafthost ships an embedded pure-Rust SSH client
  (`russh`) that connects to `free.pinggy.io:443` on every platform, requests a
  remote TCP port with `tcpip_forward`, opens an interactive shell for the
  allocated address, and bridges forwarded connections to the local server
  port. The server host key's SHA-256 fingerprint is remembered on first use in
  the app's private temp folder; a changed key is refused. Its free session
  lasts about 60 minutes; the UI labels the expiry,
  warns with a toast during the last ten minutes (and in Test join), and
  automatically reconnects shortly before
  the hour with the new address shown.
- If either relay cannot start, the join dialog shows the error and a *Retry
  tunnel* action while the server is running; no phantom public address is shown.
  A playit.gg refusal on a primary raw opt-in offers *Use Minecraft Java tunnel
  (free)* for a Java game server. A refusal on the optional Bedrock/Geyser
  companion is a warning while the Java/raw TCP primary stays live, with *Turn
  off Bedrock companion*; a Bedrock-only refusal points at playit's plan options
  instead of pretending the TCP-only Pinggy relay can carry UDP.
- The public address is also shown in the selected server's header with a copy
  action while the relay runs, so it does not hide inside Test join.
- The tunnel is opt-in and exposes the Minecraft port publicly while it runs.
  The UI says that anyone with the address can reach the server, neither relay
  is a private VPN, and Minecraft's own online-mode/whitelist still apply. The
  host needs outbound HTTPS to playit.gg on desktop; Android needs outbound TCP
  443 to `free.pinggy.io`. No inbound port, account or system SSH client is
  needed for Pinggy. On Android, Pinggy is the only tunnel option because
  playit.gg publishes no Android agent. See `docs/playit-verification.md` for the
  external reachability check and the exact test limits. On IPv4-only networks Crafthost asks
  playit.gg to route the agent over IPv4 only before it starts.
- The manual path stays visible whether the tunnel is on or off: the LAN
  address, a note to forward the chosen
  TCP port on the router for friends outside the network, and a Windows
  one-click *Allow Java through Windows Firewall* action. That action uses the
  existing elevated helper and an enabled inbound rule for the exact Java
  runtime; macOS/Linux users get a clear manual-firewall note because Crafthost
  does not automate their system firewall here.

Servers
- Create a Vanilla server in a new folder; Crafthost fetches the version list
  from Mojang and downloads the official `server.jar` (with progress). The New
  Server dialog's *Server software* choice adds one-click Paper, Spigot,
  Bukkit, Purpur, Pufferfish, Leaf, Folia, Fabric, Quilt, Forge, NeoForge,
  Velocity and BungeeCord creation (see below). The *Gameplay preset* selector offers SMP,
  PvP, Creative and Hardcore, so the chosen gameplay profile is written to
  `server.properties` during creation. Vanilla defaults remains the default
  choice and writes no properties file.
- Every software choice shows only Minecraft versions that its own source
  currently publishes. Paper, Folia and Leaf are checked build-by-build, so a
  version with only an experimental/alpha build is absent from the stable
  picker; Spigot/Bukkit use the official BuildTools revision index, Purpur its
  API, Pufferfish its published patch list, and the four loaders their live
  Maven/meta game catalogs. Mojang's release manifest is the final intersection
  for all stable choices. Create stays disabled while the selected source's
  catalog is loading or unavailable, and the first compatible version is
  selected automatically as the one-click default.
- Paper downloads the current stable Paper build for the chosen Minecraft
  version from PaperMC into `server.jar` (with progress), then starts like a
  normal server. It uses the same Java 17/21/25 requirement as Vanilla and
  gains plugin support; the first start downloads Paper's own server payload.
- The software picker also creates **Purpur**, **Pufferfish**, **Leaf** and
  **Folia** from their official APIs (Purpur's API, Pufferfish's Jenkins build
  service, Leaf's v3 Fill-compatible API and PaperMC's Fill API respectively). Each download goes
  into a sibling staging folder, is checked against the published SHA-256 or
  MD5 when the source provides one, and is only moved into the server folder
  after the JAR archive validates. A failed or cancelled download leaves no
  server entry and no half-written folder.
  Pufferfish publishes the 1.21.10, 1.21.8, 1.21.7 and 1.21.3 patch builds;
  its dialog default is the newest Mojang release in that list (currently
  1.21.10), and an unpublished patch is reported before any server folder is
  committed.
- **Spigot** and **Bukkit** are compiled locally with the official BuildTools.
  Crafthost downloads BuildTools once, runs it with the managed Java matching
  the selected Minecraft version (exactly Java 8 for pre-1.17 builds), shows BuildTools progress and the latest log
  line, and supports cancellation. The resulting server JAR is cached by
  software and version under the app data folder, so later servers reuse it
  instead of rebuilding. BuildTools needs Git on `PATH` and a compatible JDK;
  the dialog refuses creation with a clear message when either is missing or no
  BuildTools version can compile the chosen game version. The picker offers
  only revisions listed by Spigot's official versions index.
- **Velocity** and **BungeeCord** are created as proxies, not worlds. They use
  their own version picker, download the official proxy JAR, and generate
  `velocity.toml` or `config.yml` with the chosen port, MOTD and player limit.
  They deliberately do not create `server.properties`, a world folder or an EULA
  prompt; the dialog labels them as proxies. Add backend servers to the proxy
  config after creation.
- **Snapshots and pre-releases** for Vanilla and Paper are hidden by default.
  The *Show snapshots and pre-releases (experimental)* toggle reveals Mojang's
  snapshot versions with their channel labels; stable releases remain the
  default whenever the dialog opens. The toggle is shown only for Vanilla and
  Paper, because those are the only sources that publish experimental server
  builds; it is cleared when switching to any other software so a snapshot ID
  cannot leak into a form that cannot install it. Paper's Fill catalog does
  publish snapshot/pre-release versions (verified live), and those versions
  are offered only while the toggle is on. A release ID whose only Paper
  builds are alpha stays out of both lists instead of masquerading as a
  release while downloading an alpha build.
- **Geyser** can be added to a plugin- or mod-capable Java server during
  creation. It is downloaded from Modrinth (with its published SHA-1 checked),
  written to `plugins/` (or `mods/` on Fabric, Forge and NeoForge), and given a
  `bedrock.port` config for the chosen Bedrock UDP port. It is offered for
  Paper-family servers, Spigot/Bukkit, Fabric/Forge/NeoForge, Velocity and
  BungeeCord. Vanilla cannot load a plugin or mod, so the dialog explains that
  limitation rather than installing something that will never load. Floodgate
  is not required for Geyser's normal online-mode setup; add it separately if
  you switch Geyser to Floodgate authentication. To expose Bedrock through
  playit, either select the explicit **Raw UDP** invite type (plan-checked by
  playit) and set the matching Bedrock port, or keep Java and tick the raw UDP
  Bedrock companion; both expose Geyser's UDP listener as a host:port address.
  The default **Minecraft Java (free)** invite is TCP-only, so
  with it Java players are public while Bedrock players need that UDP opt-in or a
  separate tunnel. The two choices are shown before the server starts; Crafthost
  never silently swaps a TCP listener for a UDP one.
- Forge below 1.17 uses the legacy installer path: Crafthost runs the official
  installer with `--installServer` but without a target-folder argument, keeps the generated
  `libraries/` folder, requires Java 8, and points the server at
  the resulting universal `forge-*.jar`.
- The first Vanilla/Paper jar download shows a progress banner with *Cancel download*.
  Cancelling stops the transfer and removes the just-created config and folder,
  so a cancelled first download leaves no half server. A download error does
  the same and reopens the New Server form with the same name, folder, version
  and settings for a one-click retry.
- Loading a server jar that the running code cannot identify is still shown as
  Unknown rather than guessed as Vanilla.
- Import an existing folder by picking it — the jar inside is detected. Forge,
  Fabric, Quilt and NeoForge jars are labelled as such; an unrecognized jar is
  labelled Unknown rather than Vanilla.
- Each server keeps its own name, folder, jar, version, memory, JVM/server
  arguments and auto-restart flag.
- *Delete or remove server…* has one confirmation naming the server and the
  folder. *Delete server and files* stops the server (graceful `stop`, then a
  forced kill and wait), closes the invite tunnel, removes each
  `Crafthost Java (<hash>)` firewall rule recorded for its runtimes, deletes the
  folder (worlds, logs, backups, plugins, mods and jars), deletes a legacy
  `%APPDATA%\Crafthost\backups\<server-id>` folder when present, and removes
  the config entry, schedules, finished job records and UI state so a restart
  cannot bring it back. Deletion cancels a cancellable download, joins every
  other worker that owns the folder (a backup/restore/migration finishes its
  current atomic step), and only then removes files; an in-flight firewall
  approval must finish first. No worker can recreate the folder afterwards.
  The checked config save runs before any firewall rule is removed; if that
  save fails, the entry is restored, no rule is touched and every file stays
  put. A firewall removal failure after a successful save is reported as a
  warning but cannot strand a deleted server.
  *Remove from app, keep files* forgets the server and stops its process/tunnel
  but leaves the folder, external backups and firewall rule untouched.

Loader servers (Fabric, Quilt, Forge, NeoForge)
- Choose the loader under *Server software*; the loader build picker is filled
  live from the official metadata (Fabric meta, Quilt meta, and the Forge and
  NeoForge Maven metadata) for the selected Minecraft version. Only published
  builds are shown; Forge/NeoForge stable builds sort before prereleases.
  Forge 1.17 and newer uses the installer's args-file layout. Older Forge
  releases use the legacy installer path: a legacy `--installServer` flag
  without the modern target path, a generated
  `libraries/` folder, Java 8 required, and the universal `forge-*.jar` as the
  launch target.
- Fabric downloads the official server launcher from Fabric meta
  (`/v2/versions/loader/<game>/<loader>/<installer>/server/jar`) into
  `fabric-server-launch.jar`; the launcher downloads Minecraft and its libraries
  on first start.
- Quilt downloads the official installer from Quilt Maven and runs
  `install server <game> <loader> --download-server` in a staging folder. The
  nested `server/` output is promoted into the server folder, leaving
  `quilt-server-launch.jar` and `libraries/`.
- Forge and NeoForge download their official installer JARs from Maven and run
  `--installServer <staging>`. Crafthost finds the installer-generated
  `win_args.txt` (or `unix_args.txt`) and launches the server with Java's
  `@args-file` form instead of `-jar`, using the chosen memory, JVM arguments
  and server arguments.
- Quilt, Forge and NeoForge run a Java installer. The required release follows
  the selected game: Java 8 for pre-1.17 Forge, Java 17 for 1.17–1.20.4, Java
  21 for 1.20.5–1.21, and Java 25 for 26.x. Crafthost checks the verified
  server-folder runtimes (and the one download cache) before downloading
  anything; if none meets the requirement it installs that exact major. The
  installer's temporary Java is never saved as the server's runtime choice:
  the first Start resolves or copies the server-folder runtime, so a global
  installer JDK cannot leak into later launches. A failed install leaves no
  server folder, staging folder, installer download or config entry.
- All loader metadata and artifacts use the same bounded download path as the
  Paper/Mojang catalog: connect/read timeout, 12-second metadata timeout, stall
  cap, 15-minute installer deadline and a 256 MiB artifact limit, with progress
  in the dialog.
- Every loader is prepared in a sibling `.crafthost-create-<id>` folder and only
  renamed into the chosen folder after the install completes. A failed install
  removes the staging folder and never registers a server; the form stays open
  so the choice can be corrected and retried. The pending dialog has a
  *Cancel install* action that stops the download/installer, removes staging and
  creates no server. The installer JAR and its log are kept outside the install
  target (Forge expects an empty target) and are removed afterwards.
- Fabric servers start with `java -jar fabric-server-launch.jar`; Quilt servers
  with `java -jar quilt-server-launch.jar`; Forge and NeoForge with
  `java @libraries/.../win_args.txt` (or `unix_args.txt`).

Version & software migration
- Settings → Setup → *Migrate version*. Migration is in-place and only runs while
  the server is stopped. A server can move between Mojang releases and switch
  between Vanilla and Paper.
- Before the jar changes, Crafthost writes a safety archive of the server folder to
  `<server>/backups/pre-migration-*.zip` (worlds, player data, plugins, mods,
  resource packs, configuration and the old jar; disposable caches and logs are
  omitted).
- It downloads the target jar to staging, validates it, keeps the old jar as
  `server.jar.previous-<source-version>`, and verifies that the world, player,
  plugin, mod and resource-pack counts did not change. If that check fails, the
  previous jar is put back automatically.
- Everything else stays in place: worlds (including nether/end and Multiverse
  worlds), playerdata/stats/advancements, `plugins/`, `mods/`,
  `resourcepacks/`, ops/whitelist/bans and `server.properties`. Choose Paper for
  plugin support; choose Vanilla to stop loading plugins while keeping the
  files.
- Downgrades are allowed but not guaranteed by Minecraft: newer worlds can
  contain blocks/entities an older server does not know. The pre-migration
  backup and the kept previous jar are the rollback path; update plugins that
  do not support the target version.
- The target software is Vanilla or Paper. Forge, Fabric, Quilt and NeoForge
  folders keep their `mods/` and configuration, but this flow does not install
  a loader jar for them. Migrating such a server requires an explicit
  confirmation in the dialog that its current loader jar will be replaced;
  Cancel leaves the server untouched.

Multiworld
- Settings → Setup → *Multiworld* (Paper servers). Crafthost downloads
  Multiverse-Core from Modrinth for the server's exact Minecraft version if it
  is not already in `plugins/`.
- Add up to eight worlds and pick Overworld, Nether or The End for each. After
  Start, Crafthost waits for the server's `Done` line, then sends
  `/mv create <name> <normal|nether|end>` one at a time. World names are
  normalized to safe lowercase letters, digits, `_` and `-`.
- Each command is tracked separately. A send starts a command-scoped capture
  that retains every later console line until its result is read, so console
  churn (including result-shaped noise) cannot evict a reply and there is no
  fixed journal capacity. The Setup card names created and already-present
  worlds, shows each failure reason on its own row, and offers *Retry failed*
  and *Clear results*. An existing world counts as already present instead of a
  retryable failure. A world with no reply is reported after five minutes; a
  success already in the log wins over a stop, and a world still waiting when
  the server stops is reported as unconfirmed instead of blocking the queue.
  Once the exact `/mv create` echo is captured, an unknown-command reply
  resolves the world as command-missing immediately, even if Multiverse-Core
  appeared earlier or another console command was echoed in between.
- Existing world folders are skipped, so setting up twice does not recreate or
  overwrite them.

Server presets
- The New Server dialog's *Gameplay preset* selector and Settings → Setup →
  *Server presets* both offer SMP, PvP, Creative and Hardcore gameplay profiles.
  In the creation flow the preset is applied before the server is registered;
  without a preset, creation leaves `server.properties` untouched.
- A preset writes only gameplay keys (game mode, difficulty, PvP, online mode,
  max players, distances, spawn protection, hardcore, flight, command blocks,
  forced game mode). It preserves the port, MOTD, world name/seed, whitelist and
  every key it does not own.
- Apply presets while stopped; they do not delete or replace worlds.

Lifecycle
- Start / stop (graceful `stop` command) / restart (stop, then relaunch six
  seconds after it has stopped) / kill (immediate; the process is waited for, so
  the panel is back to Offline with nothing left running).
- Status (Offline, Starting, Online, Stopping), uptime, player count and jar
  state in the header.
- Optional automatic restart after an unexpected exit (8 second delay).
- - Scheduled commands are separate from restarts: Settings → *Scheduled commands*
  keeps up to eight timed console commands per server. Each runs every 15/30
  minutes, every 1/2/6/12/24 hours, or daily at a local time. Crafthost writes
  the exact command to the server's stdin only while it is Running, shows the
  next run and the last outcome for each task, and does not catch up a run that
  was missed while the server was stopped. Changes save immediately through the
  same schedule owner as backups and restarts.
- Scheduled restarts are separate: Off, every N hours, or daily at a local
  wall-clock time. The schedule is only armed and fired while the server is
  Running. At the selected lead times the app writes real `say Server restarting
  in ...` commands to the server console, then uses the same graceful `stop`
  path as the Restart button and relaunches six seconds after shutdown. A future
  timer survives a short stop or app restart; a run whose due time passed while
  the server was stopped is not caught up, and the next Running transition
  starts from a fresh future time. Warning moments missed while stopped are
  consumed silently instead of being replayed with a false lead time. The
  Settings card shows the policy, lead times, next restart, and the last outcome;
  changes save immediately and live outside the Settings draft. After the
  scheduled stop action is executed, its result is persisted: an accepted stop
  is stored as the successful action outcome, labelled “Stop accepted” with the
  explicit note that the later relaunch was not observed; a restart aborted
  because the server was no longer Running is recorded as aborted; a failed
  stop command is recorded with its error. No executed restart is left
  permanently “requested”.

Test join from Crafthost
- The server header has *Test join*. It launches a client only to verify the
  server accepts players; use your normal launcher for everyday play. The
  dialog shows the local address (the configured `server-ip`, or loopback when
  the server binds every interface), copies it, and offers *Start & test join*
  when the server is offline. *Check status* performs a Minecraft Server List
  Ping handshake and status request (not just a TCP connect), and shows the
  MOTD, version/protocol, online/max players and latency. It never starts a
  client and never writes launcher preferences. A failed check distinguishes a
  refused/timed-out connection, a non-Minecraft or malformed response, and a
  rejected/timed-out handshake. The check is offered while the server is
  Starting or Running; a stopped server shows a prompt to start it first. A
  client opens only after the server reports Running; EULA and firewall
  prompts keep that intent instead of cancelling it.
- Prism Launcher and MultiMC are detected in their real Windows install/data
  folders, macOS application bundles, Linux packages, the Prism Flatpak and
  `PATH`. Their instances are listed (with Minecraft versions), and *Test join now*
  launches the selected instance with `--launch <instance> --server <address>`,
  which uses Minecraft's Quick Play support for a direct join. When both are
  installed, a launcher picker chooses between them. The launcher and instance
  are remembered per server; an empty launcher never hides one with instances.
- The official Minecraft launcher does not expose a server-launch command, so
  Crafthost opens it and copies the address for Multiplayer → Direct
  Connection. An install with no Prism/MultiMC instances gets the same fallback
  and keeps *Copy address* as the primary action. The desktop launcher paths are
  detected; a Microsoft Store-only package that exposes no executable must be
  opened from the Start menu.
- Portable launchers can be pointed at with `CRAFTHOST_PRISM_LAUNCHER`,
  `CRAFTHOST_PRISM_DATA`, `CRAFTHOST_MULTIMC_LAUNCHER` and
  `CRAFTHOST_MULTIMC_DATA`; `CRAFTHOST_MINECRAFT_LAUNCHER` names an official
  launcher outside the standard install paths. The same overrides make the
  launch path testable without opening a real game.
- The automated tests cover the status protocol against a loopback test server,
  but do not launch a real Prism/MultiMC/Flatpak client. That final platform
  launch remains a manual check; the UI uses recording seams for it.
- The unit and UI suites share `tests/support/mod.rs` for the loopback status
  server and packet helpers. That server asserts packet id 0, protocol 769,
  host, port, next state 1, and the status-request packet `[0]` before it
  replies, so both suites exercise the real handshake rather than only parsing
  an unsolicited response.

Windows Firewall
- Existing enabled inbound allow rules for the same `java.exe` that cover TCP on
  any port, including the ones Windows creates when you allow its own firewall
  prompt, are recognized on the active network profile. A Java runtime you
  already allowed is left alone.
- The first Start without any such rule asks once: *Allow Java* adds a TCP
  inbound allow rule for that exact `java.exe` on all network profiles. Windows
  asks for administrator approval once, and later starts no longer trigger
  Windows' own firewall prompt.
- *Start without rule* leaves the system untouched and starts as before; Windows
  may keep asking until a rule exists, and Crafthost does not repeat its own
  question for that Java until the app restarts. *Cancel* leaves the server
  stopped, so the next Start asks again.
- The rule is named `Crafthost Java (<hash>)` and is specific to the Java
  executable, so selecting a different Java build asks once for that build.
  Crafthost records each Java path for which it successfully added a rule, and
  deleting the server removes those exact named rules (with Windows
  administrator approval if needed), not just the current runtime. The rule is
  left in place while another configured server still uses the same `java.exe`.
  A soft remove leaves it in place. No firewall check or approval runs when the
  app starts.
- A server whose `server.properties` sets `server-ip` to a loopback address
  (`127.x.x.x`, `::1` or `localhost`) accepts connections only from this
  computer. Start skips the firewall question and the rule check for it, so a
  loopback-only test server never opens a Windows firewall prompt.

Console
- Live stdout + stderr streaming, colourised warnings and errors, follow-output
  toggle, copy and clear.
- *Load latest.log* appends the recent tail of the server's own log file (the
  last 1,000 lines, reading at most the final 512 KiB while the server may still
  be writing it, and leaving a final line that has no newline yet for the next
  load), so output produced before this app window opened, or earlier
  in the current run before a crash, is available. It reads only
  `logs/latest.log`; Minecraft's rotated and compressed older logs are not
  imported. Loading again compares against both the previous import and the
  lines currently visible in the live console, so an unchanged log adds nothing,
  a running server's already-streamed lines are not appended again, and
  genuinely older lines the console lacks are still appended. While the
  console is live, unseen lines newer than the newest line it already shows are
  left for the live reader instead of being imported, so they appear exactly
  once. Repeated identical lines are matched by occurrence count; an ambiguous
  copy is left for a later load or for stopping rather than risking a
  duplicate or being marked consumed. When repeated copies are only partly
  visible, the newest copy the console can account for sets the frontier; lines
  after it wait for the console to advance or for the server to stop. If a load
  finds a file that no longer overlaps the previous import (it was rotated or
  truncated), live output delivered before the previous load cannot anchor it;
  only output delivered since then is considered, so an old on-screen line
  cannot pull in a line the new run is about to deliver. If the live console
  has no line from the
  current tail (for example,
  immediately after Clear), the load waits rather than importing a tail that
  may still be in flight; once new live output anchors the file, older lines can
  be imported, and stopping imports the whole unseen tail. The import memory is
  cleared only when the console is cleared, so a log that disappears and is
  recreated cannot re-import a block that is already visible. If more than 1,000
  lines arrived between loads, the middle lines are not recovered. The import is read-only: it cannot change the server status,
  replay an old join, or be mistaken for the reply to a command sent from the
  console.
- Send any command to the server's stdin (with or without a leading `/`), plus
  quick buttons for `list`, `save-all` and `time set day`. The input and Send
  stay visibly disabled and show the real state during Starting and Stopping,
  and while the server is stopped or crashed. Only a Running server accepts a
  command. Scrollback stays with each server and keeps the previous run's
  output across a restart.

Settings
- Minecraft version picker (loads Mojang's list when opened) and server jar
  download.
- Memory sliders (-Xms/-Xmx), the server-folder Java runtime with its origin
  and disk usage, a removal action with a clear warning, install buttons for the
  jar's required release, JVM and server arguments.
- `server.properties` editor: MOTD, port, game mode, difficulty, max players,
  view/simulation distance, online mode, PvP, whitelist, spawn protection, flight,
  hardcore, command blocks, forced game mode, monster spawning, structure
  generation and idle-kick timeout. Existing file contents and unknown keys are
  preserved.
- EULA handling: starting a fresh server asks you to accept Mojang's EULA and
  writes `eula.txt` only after you agree.
- A Setup card at the top opens version/software migration, common server
  presets and the Paper multiworld helper.

Players
- Online players come from the server log (joins/leaves) with join times, and
  one-click `op` / `kick`.
- A moderation card runs live server commands for a typed player name:
  whitelist add/remove, op/deop, ban and pardon. The actions are enabled only
  while the server is Running (Starting, Stopping and Stopped wait for a live
  server) and require one single-token name. Crafthost sends the command to the
  real server instead of hand-editing `ops.json` or `whitelist.json`, so Mojang
  UUIDs and the server's own files stay consistent. The target name stays in
  the field for follow-up actions.

Files
- Browse the server folder: folders come first, with size and modified time.
  *Root*, *Up* and the breadcrumbs navigate; *Refresh files* re-reads the
  current folder. The view is kept per server; changing the server folder
  resets it to the root.
- Open and save UTF-8 text files up to 1 MiB in the raw editor. This
  covers `plugins/*.yml`, `config/*.conf`, world settings and other files that
  the structured `server.properties` form does not. Files with a NUL byte,
  invalid UTF-8, more than 1 MiB, or a folder target are refused with a toast
  instead of being opened as text.
- Create one folder at a time and delete files after an inline confirmation.
  Deletion is limited to files; folders are left alone.
- Install plugins and mods from *Install file*: type the source path and choose
  Plugins or Mods. Plugins accept `.jar`; mods accept `.jar` or `.zip`. The source
  may live anywhere, but the destination is a sanitized file name directly under
  `plugins/` or `mods/` inside the server folder. The 250 MiB copy runs on the
  existing background-job thread, through a hidden temp file that is synced and
  only then published under the real name. A failed copy removes the temp and
  puts an existing destination back; if that rollback itself fails, the error
  names the retained backup. An existing destination requires an explicit
  *Replace* click. The running check covers every config pointed at the same
  server folder, and Start waits for an install job. Stop the server and wait for
  any folder job first; on success the Files tab navigates to the destination
  and the job reports the installed path.
- The *Mods & Plugins* tab is a Modrinth browser built into the app. The left
  column follows the server type: Paper, Spigot, Bukkit, Purpur, Pufferfish and
  Leaf get Plugins, Data Packs and Resource Packs; Fabric, Forge, NeoForge and
  Quilt get Mods, Modpacks, Resource Packs and Shaders. The middle is a dense
  result grid with a debounced text search, no Search button, four sort orders
  and endless scrolling. The right filters are filled from Modrinth's live
  game-version, loader and category responses, never a fixed compatibility
  list.
- A project's detail view loads every published version. When the server's
  exact Minecraft version is absent, it names the nearest older or newer build
  and the difference, offers that build for install, and links to Settings for
  a server-version change. Install writes only to `plugins/`, `mods/`,
  `<world>/datapacks/` (shown as `datapacks/<world>/datapacks/`) or
  `resourcepacks/`. Client-only modpacks and shaders show a clear notice that
  they are not installed on this server and every player must install them in
  their own client. A modpack with a server part shows *Install server part*:
  Crafthost reads `modrinth.index.json`, downloads the server files with a
  SHA-1 check, applies `overrides/` and `server-overrides/` (never
  `client-overrides/`), skips client-only files and stages everything before
  moving it into the server folder. The web panel shows the same notices and
  button. Downloads use the same 250 MiB limit, archive check and atomic copy
  as *Install file*.
- Installed state comes from the real server folder plus a per-server source
  record under the app data folder, so a restart still shows the installed
  build and whether Modrinth reports a newer version. A resource pack row has
  *Serve this pack to players*: it writes the public URL and the real file SHA-1
  to `resource-pack` and `resource-pack-sha1`, with a checkbox for
  `require-resource-pack`. Crafthost has no public pack HTTP server and the
  playit tunnel forwards only the Minecraft port, so the owner must paste a
  reachable public URL; localhost URLs are refused rather than written.
- Every path is relative to the server folder and checked component by
  component; `..`, absolute paths, Windows reserved names, and symlinks or
  junctions that resolve outside the folder are refused. Deleting a symlink
  unlinks the link, not the file it points to. The editor warns while the
  server is running, because the server or a plugin can overwrite the file
  when it saves or stops.
- While a restore, migration or other background job owns the folder, browsing
  stays available but New folder, Delete and Save are disabled. The tab shows a
  `folder busy` chip and the editor explains that saving waits for the job to
  finish, so a file cannot be changed mid-swap. The listing refreshes when the
  job finishes and when the Files tab is entered again. Installations are
  disabled by the same folder-busy rule, and a mod/plugin install is itself a
  folder job.
- `server.properties` stays owned by Settings: a Files save or delete is refused
  while Settings holds a differing copy, and a successful Files save or delete
  refreshes the parsed properties and the port shown in the header and used by
  Test join. The root name is matched case-insensitively on Windows, so
  `Server.properties` follows the same rule. Any save also refuses to overwrite
  a file that changed on disk after the editor opened it; *Reload file* adopts
  the new content and resets the editor's saved baseline, so the conflict is
  recoverable without closing the tab.

Backups
- Zips the world folders (including nether/end siblings) into
  `<server folder>/backups/backup-YYYYMMDD-HHMMSS.zip`. Files are streamed into
  the zip, and a failed backup never leaves a half-written archive behind.
- Optional automatic backups in the Backups tab: Off, every 15/30 minutes,
  hourly, every 2/6/12 hours, or daily while the server is Running. Each server
  keeps its own policy. The next run and last outcome are shown (or “waiting for
  the server to be Running”). A still-future timer survives a short stop; once
  its due time is missed it is cleared so a restart never immediately fires a
  catch-up backup. Automatic archives are named `auto-backup-*.zip` and labelled
  `auto` in the list. Both backup and restart schedules are persisted by Unix
  next-run/last-run timestamps in the config, outside any Settings draft. The
  schedule module owns the whole lifecycle: load normalization, policy
  replacement, map persistence, timer advancement, warning emission and
  last-run recording. App only supplies the observed Running state and executes
  the actions the scheduler returns.
- Retention keeps the newest 1, 2, 3, 5, 10, 20 or 50 automatic archives and
  removes older ones after each automatic run. Same-second archives are ordered
  by their collision serial in both the list and retention, so “newest” means
  the same archive in both places. Manual backups and `pre-migration-*`
  archives are never pruned. A prune failure is reported as a typed warning
  outcome while the new archive is kept; it is not mistaken for a failed backup.
  Changing the policy is persisted immediately; it does not need Save runtime.
  If the due automatic run cannot start because a restore or another job owns
  the folder, the last outcome records that it was skipped instead of silently
  leaving an old outcome beside the advanced next-run.
- Lists size and date, restores (server must be stopped), deletes. Restores run
  as a background job with a progress row: the archive is unpacked into a
  staging folder, its world folders are swapped into place with rollback, and a
  corrupt archive leaves the current world untouched. While any background job
  owns the folder, its backups cannot be created or deleted; while a restore
  runs, Start, downloads, backups and further restores for that server are
  refused, and the window will not close while the restore job is unfinished.
- A failed restore opens a dialog with the complete error, including whether
  the rollback restored the previous world and any recovery folder. A failure
  before the swap leaves the world untouched; a configuration-copy failure after
  a successful swap keeps the restored world and retains the previous one in the
  recovery folder.
- A restore replaces the world folders stored in the archive, so chunks written
  after the backup do not survive it.

Where things live
-----------------

- Server folders: wherever you put them (default suggestion:
  `Documents/Crafthost servers/<name>`).
- Panel state: `%APPDATA%\Crafthost\config.json` (`$XDG_DATA_HOME/crafthost`
  or
  `~/Library/Application Support/Crafthost` elsewhere).
- Provisioned Java: `%APPDATA%\Crafthost\java\`.
- playit.gg: Crafthost downloads, SHA-256-checks and runs its own
  `playitd.exe` under `%APPDATA%\Crafthost\playit\` (the same directory holds
  the DPAPI secret). Pinggy uses the embedded `russh` client on every platform;
  no system `ssh` is needed.

Checks
------

    cargo test

runs the file-format tests (properties round-trip, EULA, jar detection, backup
create/list/restore, plugin/mod install name, type, size, overwrite, containment,
atomic copy and temp-cleanup checks, plus Modrinth search/version parsing,
project- and version-level server eligibility, bounded search/version requests,
download stall/cap limits and compatibility/file-selection checks) and the
headless UI suite in `tests/ui.rs`,
which renders
the real widget tree with `egui_kittest` and wgpu.

The *Allow Java* path opens a real UAC prompt. The fast suite never touches it;
the opt-in `live_firewall_failure_and_allow_path` test does. Its failure
phase uses a debug-only forced helper error (no UAC); its approval phase opens
real UAC and must be approved by hand. The elevated helper's script, arguments,
and missing-argument guard are unit tested. The real-firewall rule check is
ignored by default and only runs when `CRAFTHOST_TEST_JAVA` names an executable
Windows already allows.

The heavier opt-in tests touch the network and start a real server:

    cargo test -- --ignored fetches_versions_and_downloads_server_jar
    cargo test -- --ignored installs_java_runtime
    cargo test -- --ignored installs_java_25_runtime
    cargo test --lib live_pinggy_connects_and_stops -- --ignored --nocapture
    cargo test --lib live_pinggy_carries_tcp_to_loopback -- --ignored --nocapture
    cargo test --lib live_loader_metadata_shapes_resolve_to_installable_artifacts -- --ignored --nocapture
    cargo test -- --ignored starts_reports_and_stops_a_real_server
    cargo test --lib starts_a_real_paper_server -- --ignored --nocapture
    cargo test -- --ignored starts_a_java_25_server_with_java_25
    cargo test --lib live_migration_to_paper_keeps_assets -- --ignored --nocapture
    cargo test --lib live_multiverse_download_is_a_plugin_jar -- --ignored --nocapture
    CRAFTHOST_LIVE_PACK_SERVER_DIR=/path/to/server cargo test --lib live_real_modpacks_apply_overrides_and_skip_client_overrides -- --ignored --nocapture
    cargo test --test ui live_java_25_switch_through_start_button -- --ignored --nocapture
    cargo test --test ui live_server_flow_through_ui -- --ignored --nocapture
    cargo test --test ui live_firewall_failure_and_allow_path -- --ignored --nocapture

Core tests for the first-run path
--------------------------------

These run in `cargo test --lib` and use loopback HTTP mocks or local child
processes, never the live Adoptium or Pinggy services:

| Test | Covers |
|---|---|
| `managed_java_install_verifies_and_lands_cleanly` | the real download/checksum/extract/atomic-replace path against a loopback Adoptium-shaped API: progress reaches 100%, the executable lands in the managed folder, and no hidden staging folder remains |
| `a_failed_java_reinstall_keeps_the_existing_runtime` | a second install whose advertised hash does not match fails without removing or replacing the previously installed runtime |
| `managed_java_checksum_mismatch_leaves_no_runtime` | a served archive whose official hash does not match is rejected and the managed folder stays empty |
| `managed_java_cancellation_leaves_no_runtime` | a cancelled install performs no request and leaves no runtime or staging folder |
| `busy_ports_are_skipped_and_named_by_the_owner_probe` | a loopback-bound port is reported busy through the Windows listener table, automatic selection skips it and excluded ports, the owner probe names this process, and running the probes creates no `checkport`/`porttest`/`portprobe` helper in `%TEMP%` |
| `loopback_bound_server_skips_the_firewall_prompt` | a server whose `server-ip` is `127.x.x.x`, `::1` or `localhost` starts without the firewall question; a wildcard bind still asks |
| `removing_a_missing_rule_is_a_noop_and_does_not_open_uac` | on Windows, a Java path with no Crafthost rule is reported false by the read-only check and removal returns without elevation |
| `tunnel_starts_reports_address_and_stops` | a fake launcher child prints a Pinggy `tcp://host:port` line; the public address is parsed, the relay reports running, and Stop kills it and clears the address |
| `a_failed_tunnel_launch_reports_a_message` | a launcher failure is returned as a clear error instead of a phantom running tunnel |
| `cancelling_a_server_download_publishes_nothing` | a cancelled initial jar transfer publishes no `server.jar` and leaves no temp file |

UI tests
--------

`tests/ui.rs` builds the app against a scratch data folder (`CRAFTHOST_DATA_DIR`),
renders it at 1280x820 (and at the real minimum window, 1020x640), and checks
both structure and pixels:

| Test | Covers |
|---|---|
| `empty_state_and_new_server_dialog` | empty state, new-server dialog: typing the name and folder, choosing the version in the combo, creating the server |
| `loader_creation_works_for_all_four_stacks_and_builds_the_right_launch_targets` | through the real New Server widgets against loopback metadata shaped like Fabric meta, Quilt meta, Forge Maven and NeoForge Maven: creates Fabric, Quilt, Forge and NeoForge servers, checks each live metadata request, the empty staging target the installer receives, the exact launcher/JAR or args-file launch target, libraries, no installer/staging leftovers, and the saved installer Java |
| `a_loader_download_failure_leaves_no_server_or_staging_folder` | a failing official loader artifact download leaves no server folder, config entry or staging folder and reports the failure |
| `every_java_loader_refuses_before_creating_anything_when_java_is_missing` | with no managed Java in any server folder or the download cache, Quilt, Forge and NeoForge refuse before a folder, job, installer download or config exists, naming the required Java release (21 for Minecraft 1.21.4) and the loader |
| `java_17_is_refused_for_a_java_21_loader_game_before_downloading` | with only Java 17 installed, a 1.21.4 Forge creation is refused before a folder, job or installer download, naming Java 21 |
| `loader_start_java_requirement_follows_the_game` | Fabric configurations for 1.20.1, 1.21.4 and 26.3 require Java 17, 21 and 25 respectively even though the launcher has no game classes, and each selects a verified server runtime with that major |
| `cancelling_a_loader_install_removes_staging_and_creates_no_server` | *Cancel install* stops a pending loader creation, removes its staging folder, registers no server and reports the cancellation |
| `create_server_is_disabled_until_a_version_is_available` | with no release catalog the dialog keeps Create server disabled and creates no folder, config or job |
| `direct_forks_and_proxies_are_selectable_without_a_loader_list` | Purpur clears an experimental snapshot flag, exposes no loader picker, and Paper exposes the experimental toggle it can actually serve; Velocity switches to its proxy picker |
| `pufferfish_versions_are_limited_to_its_published_patches` | Pufferfish moves a default newer Mojang release to the newest patch its build line publishes |
| `buildtools_sources_only_offer_revisions_their_index_publishes` | Spigot/Bukkit filter the Mojang catalog through the official BuildTools revision index and enable Create only for a matching revision |
| `paper_experimental_snapshots_need_the_toggle_and_fall_back_to_stable` | Paper excludes a source version with no stable build, allows a live pre-release only while the experimental toggle is on, and returns to a stable default when it is switched off |
| `new_server_without_preset_leaves_properties_default` | creating through the New Server dialog with the default “Vanilla defaults” type downloads a loopback jar, then writes the chosen free port, player limit, name-derived world and MOTD while leaving seed, whitelist and gameplay keys alone |
| `new_server_flow_applies_each_preset_to_the_created_properties` | creating through the New Server dialog with SMP, PvP, Creative and Hardcore writes each preset's gameplay keys and recommended player limit, then the name-derived world/MOTD and chosen port, while preserving seed and whitelist |
| `new_server_defaults_and_busy_port_are_handled_in_the_dialog` | the dialog starts with a usable free port, 20 players, 4 GB, auto-start on and the public tunnel off; a manually chosen bound port names it in a refusal, creates no folder and adds no server |
| `paper_and_fabric_are_first_class_creation_options_with_java_guidance` | Paper is selectable as a non-loader software and shows the managed Java 21 install; Fabric also shows that guided Java path even though it has no Java installer |
| `failed_initial_server_download_removes_the_half_created_server` | an initial Vanilla/Paper jar download that ends in an error removes the just-created config and folder, leaves no half server behind, and reopens the filled-in form for a retry |
| `failed_initial_download_keeps_a_preexisting_empty_folder` | a failed first download into a user-chosen existing empty folder removes the generated files but preserves the folder itself |
| `the_initial_download_banner_can_cancel_the_transfer` | the progress banner's *Cancel download* action sets the job cancellation token |
| `invite_tunnel_follows_the_server_lifecycle` | a fake child prints a Pinggy address, the app's async start publishes it, the server header shows it, and Stop removes the relay and its address |
| `new_servers_default_to_playit_and_playit_shows_primary_and_fallback` | a new config is playit by default while an old config without the field stays Pinggy; the join dialog shows the primary, the labeled fallback and both copy actions |
| `playit_claim_dialog_shows_the_code_browser_button_and_retry_state` | the claim dialog displays the code, the `playit.gg/claim` URL, browser action, waiting state, cancel and the timeout retry state |
| `stopping_a_playit_server_deletes_its_tunnel_on_the_account` | stopping a playit server sends the documented `/tunnels/delete` request for its tunnel id |
| `a_fallback_without_an_address_keeps_the_primary_and_removes_the_fallback` | a primary address with a missing fallback address is returned live, the half-created fallback is deleted, and the warning names the fallback |
| `agent_download_is_staged_hash_checked_and_installed` | a release asset is downloaded to a staging file, verified against its published SHA-256, installed and marked with the release version |
| `unlink_removes_the_saved_secret_and_installed_agent` | re-linking forgets the DPAPI secret and removes the installed agent so the next claim downloads the current release |
| `tunnel_ids_are_remembered_for_startup_cleanup_without_the_secret` | the startup cleanup registry contains tunnel ids but never the account secret |
| `tabs_render_and_console_sends_commands` | console, players, settings (two-column), backups, minimum-size layout with wheel scrolling, typing and sending a console command (and the offline “not delivered” notice) |
| `console_loads_the_tail_of_the_servers_latest_log` | the console's *Load latest.log* action appends the newest 1,000 lines of the server's own log with a clear header, does not import older history, loads only newly appended lines on a second click, loads a recreated log after the missing one, then re-imports after Clear, and reports a missing, empty or unreadable log |
| `console_history_deduplicates_live_output_and_keeps_older_lines` | clicking *Load latest.log* while the server is Running and 499 lines are already visible (with a system notice between them, and the newest file line not yet in the console cache) appends only the 500 older unseen lines, leaves the in-flight line for the live reader and proves it appears exactly once; a repeated click before delivery still imports nothing, the next in-flight line behaves the same, every visible and imported line appears exactly once, and a line written while the console was stopped is still imported |
| `console_history_recovers_a_line_left_to_the_live_reader` | two live loads leave the newest file line in flight and import only the older unseen line; after the reader never delivers it and the server stops, a load imports that line exactly once without duplicating the older one |
| `console_history_imports_the_gap_between_live_and_imported_blocks` | a console with live lines 10–12 above an imported 1–5 block and an unseen 6–9 gap imports exactly the four gap lines and leaves every live and imported line appearing once |
| `console_history_clear_while_running_waits_for_a_live_anchor` | Clear while Running empties the console; a load with no live anchor imports nothing and says it is waiting; once a newer live line anchors the file, the four older unseen lines import while the visible live line remains exactly once |
| `console_history_repeated_line_does_not_move_the_live_frontier_past_the_file` | a live console showing the first copy of a repeated line plus the next line does not let the newer file copy move the frontier forward: the in-flight line between them is not imported, and after the reader delivers the rest every line, including both copies of the repeated line, appears exactly once |
| `console_history_rotation_and_truncation_with_repeated_lines_import_the_missing_copy_once` | after a live first load, a rotated log with two copies of the repeated line and no matching live anchor waits while running; stopping imports exactly the one missing copy, the repeated line totals two occurrences, every reused line appears once, a later truncation to already shown content adds nothing, and a repeated load does not duplicate the line |
| `console_history_ignores_a_live_anchor_from_before_the_log_rotated` | a live line recorded before the log is replaced cannot anchor the new tail even when its text repeats there; the unseen line before it is not imported, and after the new run delivers that line and the repeated line the new copy is not duplicated |
| `player_moderation_actions_send_live_server_commands` | the Players-tab moderation field and whitelist-add/ban buttons send the exact commands through the running server's stdin, keep the target name, log the command, and are disabled while Starting, Stopping or Stopped |
| `files_tab_browses_edits_creates_and_deletes_server_files` | the Files tab lists the server folder with folders first and breadcrumbs; opening `plugins/`, editing and saving a YAML file writes the real file, Revert restores the saved text, closing returns to the list, a binary file is refused with an error, New folder creates a real folder and Up returns, Delete removes a file only after the inline confirmation, Root returns to the server folder, entering the tab again refreshes a file added elsewhere, and the header, rows and editor fit 1020x640 |
| `files_tab_writes_wait_for_a_background_job` | a restore job keeps the Files tab readable but hides New folder and Delete, disables Save with an explanation, and refuses to write the edited text; finishing the job re-enables Save and the row actions and refreshes a file added while the job ran |
| `files_server_properties_save_refreshes_settings_and_refuses_a_dirty_draft` | a Files save of `server.properties` is refused while Settings has an unsaved differing copy, and the same conflict blocks deleting the file; after Reload, the real editor save writes the port, updates the stopped header and the Test join address, and the Settings MOTD field renders the saved value |
| `files_editor_reload_recovers_a_file_settings_saved_underneath_it` | with `server.properties` open in the Files editor, Settings saves a different port; the stale save is refused, *Reload file* physically adopts the new disk content and clears the dirty state, and the following save succeeds |
| `files_case_variant_server_properties_refreshes_the_port` (Windows) | a root `Server.properties` is treated as the Settings-owned file; saving through the real editor refreshes the stopped header port and the Test join address |
| `files_installs_a_plugin_jar_and_refuses_unsafe_states` | the real *Install file* panel copies a JAR from outside the server folder into `plugins/` in a background job, writes the exact bytes, navigates to `plugins/` and shows the file, requires an explicit *Replace* and swaps the bytes on a second install; it also installs a `.zip` into `mods/` and creates that missing folder, leaves no temp or backup files, fits 1020x640, refuses while the selected server or a duplicate config for the same folder is Running or a restore job is in flight, and blocks Start while an install job is in flight |
| `settings_edits_save_and_dialogs_render` | MOTD edit + save, Hardcore/Command blocks toggles, no invented property keys, delete/soft-remove dialog, EULA cancel and accept (writes `eula.txt`) |
| `delete_server_removes_files_backups_tunnel_jobs_and_config` | a fake live tunnel child, finished job bookkeeping and a saved schedule are present; hard delete closes the tunnel, removes the folder, in-folder and legacy external backups, the recorded old and current Java firewall rules, the config entry and schedules, and a rebuilt app does not restore the server; the tunnel process is gone |
| `delete_cancels_and_awaits_real_folder_workers` | one worker honours cancellation and writes a final marker; a second ignores cancellation for 120 ms. Hard delete cancels/joins both before removing anything, then the folder, config entry and job records stay gone |
| `a_spawned_cancellable_folder_job_is_cancelled_and_joined` | the production `spawn_job` path registers a cancellable folder worker; deletion sets its token, joins it, removes the job/config/folder, and a later write cannot recreate the folder |
| `deleting_a_running_server_uses_the_graceful_stop_path` | a piped fake Java reads the real `stop` line, exits, and is confirmed gone; deletion returns before its injected grace deadline, and the runtime's force-kill counter stays at zero |
| `deleting_one_server_keeps_a_shared_java_firewall_rule` | two servers use the same Java; deleting the first removes its folder but leaves the shared rule, and deleting the last removes it |
| `a_failed_config_save_leaves_the_server_and_folder_untouched` | the config path is made unwritable; deletion reports the save error, rolls back the in-memory entry and leaves the server folder in place |
| `soft_remove_keeps_the_folder_backups_and_firewall_rule` | the softer confirmation removes the app entry but leaves the server folder, external backups and Java firewall rule untouched |
| `deleting_a_running_server_force_kills_the_process` | a live fake Java process without a console is force-killed and waited for during hard delete, the runtime's force-kill counter increases, so no process or folder survives |
| `deleting_a_running_server_waits_then_force_kills` | a fake Java receives `stop`, remains alive past an injected two-second grace period, and is then force-killed; the marker proves graceful-first ordering, the counter proves the force branch, and the process/folder/config are gone |
| `backup_and_restore_through_ui` | create backup, restore confirmation, background restore with completion toast, restore on disk, delete backup |
| `automatic_backup_policy_saves_runs_and_prunes` | the Backups-tab interval and Keep controls persist through Save runtime; a stopped server waits for Running, Running arms a future timer, a fake-clock due run creates exactly one `auto` archive, persists the last outcome and a fresh future next-run, a short stop preserves the future timer while a missed due time clears it, Keep=2 leaves the two newest automatic archives, and a manual archive survives |
| `scheduled_restart_warns_then_stops_and_persists` | the real Settings combo and warning controls save the restart policy; a fake clock arms a future restart, the configured 10-second lead writes the exact `say Server restarting in 10 seconds` command, the due time writes real `stop` bytes, enters the relaunch path, and the completed outcome, policy and still-future next-run survive an app reconstruction and a stopped tick |
| `off_restart_schedule_still_shows_last_resolved_outcome` | setting the restart mode to Off still renders the last executed outcome (`Stop accepted · Relaunch not observed`) instead of hiding it with the schedule controls |
| `scheduled_restart_records_failed_outcome_when_stop_cannot_be_sent` | a fake-clock due restart against a failing console writes no relaunch, leaves the server Running for a retry, re-arms the future timer, and persists `Failed` with the delivery error |
| `restart_reports_aborted_when_the_runtime_stopped_after_the_frame_cache` | a frame cache that still says Running cannot turn an already-stopped runtime into a successful manual restart; the action returns `AbortedNotRunning`, arms no relaunch and shows no success toast |
| `scheduled_restart_action_persists_aborted_when_running_disappears_after_status_snapshot` | the real scheduled action path re-checks the authoritative runtime for exact Running; a cache that still says Running while the runtime is Stopping aborts, persists `Aborted`, re-arms the future timer and schedules no relaunch |
| `automatic_backup_skipped_by_another_job_records_an_aborted_outcome` | a due automatic backup blocked by an existing folder job creates no archive, advances the next-run and persists an `Aborted`/skipped last outcome |
| `stale_schedules_are_not_caught_up_on_restart` | loading a config whose backup/restart next-run timestamps are already due clears both timers while preserving the historical outcome, and normalizes a legacy `Requested` record instead of displaying it forever |
| `dialogs_fit_the_minimum_window` | new-server, delete/remove, EULA, restore and delete-backup dialogs at 1020x640 |
| `stopped_lifecycle_controls_are_safe` | a stopped server shows Start only; Kill and Restart actions are safe no-ops that leave it stopped, and Stop cancels a pending relaunch |
| `restart_commits_draft_and_header_shows_launched_settings` | Restart commits pending settings edits; a running header renders the launched heap, version, port and jar, not drafts |
| `crashed_server_schedules_and_attempts_auto_restart` | an unexpected exit with auto-restart enabled schedules exactly one relaunch and attempts it when due |
| `kill_after_crash_does_not_relaunch` | Kill cancels an automatic relaunch planned by a crash seen just before it |
| `disabling_auto_restart_cancels_pending_relaunch` | unchecking automatic restart in Settings (an unsaved draft) cancels a plan already on the timer |
| `pending_restart_requests_repaint` | a pending timed restart asks egui to wake the app while idle |
| `stopped_schedules_do_not_wake_the_app_forever` | a future schedule on a stopped server does not keep the idle app polling at 600 ms |
| `download_without_a_version_opens_settings_instead_of_new_server` | a missing jar with no known version takes the user to the Settings version picker, not the new-server form |
| `unsaved_properties_port_is_not_shown_as_launched` | a properties edit that was not saved does not replace the port the stopped header reports |
| `a_jar_that_needs_java_25_refuses_to_launch_on_java_21` | a real server zip whose bundler class is class-file 69 is not launched on the selected Java 21; the server stays stopped with an error naming Java 25 |
| `a_java_25_jar_switches_to_an_installed_java_25` | when Java 21 is selected but an installed Java 25 exists, Start switches to Java 25, saves that choice and displays it |
| `header_offers_java_25_when_only_java_21_is_installed` | the header keeps the Java 21 chip and offers Install Java 25 when that is the only runtime |
| `server_header_java_chip_fits_the_minimum_window` | the selected/resolved Java chip renders in the server header at 1020x640 without overlapping Start |
| `automatic_java_uses_the_lowest_compatible_runtime` | with Java 21 and 25 installed, a Java 21 jar picks 21 while a Java 25 jar picks 25 |
| `a_jar_dropped_after_settings_were_opened_is_still_checked` | Settings caching a missing jar cannot hide a Java 25 jar dropped there later; Start still refuses Java 21 |
| `duplicate_downloads_and_java_installs_are_refused` | a running job blocks a second download for that server, a second Java install is refused, and the header shows the install progress |
| `restore_is_refused_while_the_server_is_running` | a restore confirmed while the panel shows a synthetic Running status (no JVM) is refused and leaves the current world untouched |
| `starting_without_a_firewall_rule_offers_a_one_time_rule` | a forced missing rule opens the one-time firewall choice before Java starts; Start without rule suppresses the question for that Java for the session, Cancel leaves the server stopped, a refused approval does not launch Java, a rule reported present never prompts, and a successful approval records its Java path in the persisted rule history |
| `live_firewall_failure_and_allow_path` (ignored) | copies a verified JDK java.exe to a scratch path; a real helper exiting 3 leaves the server stopped with a visible error and no Java process; then real UAC approval adds exactly one enabled inbound allow TCP rule on all profiles for that exact `java.exe`, the server is reachable, Stop reaps it, and the next Start shows no Crafthost dialog and is reachable |
| `delete_is_hidden_while_a_backup_job_owns_the_folder` | with a real archive row rendered, Delete and Create backup are hidden while a backup job owns the folder, and a confirmation opened before the job cannot delete the archive until it finishes |
| `restore_job_blocks_other_work_and_shows_progress` | an in-flight restore is shown with its archive, keeps the app awake, cancels a real window-close request, refuses Start, a download, a backup and a second restore, and hides backup creation and archive deletion |
| `restore_refuses_a_live_starting_runtime_even_with_a_stale_cache` | confirmation checks the live runtime status, so a runtime reporting Starting after this frame’s cache refresh still blocks the restore (synthetic status; no JVM is launched) |
| `restore_guards_cover_a_duplicate_config_for_the_same_folder` | two configs for one folder share restore exclusion: a second restore, Start, download and backup are refused, a runtime reporting Running under either config blocks confirmation (synthetic status), and selecting the duplicate still shows the named restore row |
| `request_restore_names_the_server_and_archive` | the real job is labelled with the server, carries its archive, blocks closing while it runs, and completes |
| `a_job_keeps_its_folder_guard_after_its_config_is_removed` | a job keeps the folder it started in, so removing its config mid-job still makes a duplicate config refuse restore, Start, download and backup for that folder |
| `restore_failure_dialog_shows_the_full_rollback_detail` | a long rollback/recovery error is shown in full in the failure dialog; a second failure queues behind it, and a later success does not erase either |
| `panicked_restore_failure_says_where_the_old_world_may_be` | a panicked restore failure opens the dialog with a pointer to a possible `.crafthost-restore-old-*` recovery folder |
| `failed_restore_reports_the_job_error_and_keeps_the_world` | a failing background restore opens the error dialog, dismisses it with Close, leaves the world untouched and cleans up staging |
| `settings_version_fetch_keeps_the_app_awake_and_shows_progress` | Settings loads the version catalog on demand, shows progress, and keeps the app awake while the fetch is pending |
| `preset_dialog_applies_gameplay_and_keeps_identity` | applying PvP through the real dialog writes hard survival, no spawn protection and command blocks while preserving port, MOTD, world name/seed and whitelist |
| `preset_refuses_to_discard_unsaved_properties` | with an edited MOTD draft, applying a preset leaves the file and the draft untouched, keeps the dialog open and explains that the user must save or reload first |
| `unknown_loader_migration_requires_an_explicit_acknowledgement` | a Forge-labelled server cannot migrate by default; the loader-replacement checkbox enables it, and a programmatic migration without that confirmation is refused |
| `properties_save_is_blocked_during_a_background_job` | a migration job owning the folder refuses Save properties and leaves both the disk file and the editor draft intact |
| `migration_dialog_offers_a_target_and_poll_updates_the_config` | the migration dialog shows the target/software and a completed job updates version/software and clears the required-Java cache |
| `migration_button_runs_the_real_backup_and_jar_swap` | clicking *Migrate now* against a loopback Mojang-style download writes a pre-migration backup, installs the new jar, keeps the old jar as `.previous-1.21.4`, and updates the panel |
| `migration_is_refused_while_a_migration_job_is_running` | a second migration cannot start while the first still owns the folder |
| `multiworld_setup_queues_world_commands_for_a_paper_server` | Multiverse-Core already in `plugins/` leads to queued `/mv create` commands for the default worlds, with no unnecessary plugin job; a second setup appends a new world instead of replacing the pending queue |
| `multiworld_confirms_world_results_and_retries_failures` | console replies mark a world Created, AlreadyPresent or Failed, already-present is not retryable, *Retry failed* returns a timed-out world to the queue, a no-reply command times out, stopping resolves a waiting command, and a success already in the log wins over the stop |
| `multiworld_send_path_records_the_command_and_result_window` | the real queue write reaches a recording stdin, marks the world Sent, reads a result that arrives after 6,001 result-shaped lines and is then buried by 6,001 more lines, names it in the status, exercises *Clear results*, and confirms queued work cannot be discarded by an unconfirmed cancel |
| `multiworld_command_missing_survives_an_intervening_console_command` | with the real flush path, a user command echo between the `/mv` echo and the unknown-command reply still resolves the world as command-missing before the timeout |
| `multiworld_command_missing_wins_after_plugin_banner` | even when Multiverse-Core was visible before the real send, an unknown reply resolves the world as command-missing promptly with no timeout toast |
| `multiworld_requires_paper_instead_of_queueing_vanilla_commands` | Vanilla shows the Paper requirement, disables setup, and queues no plugin commands |
| `multiworld_failure_rows_fit_the_minimum_window` | two long per-world failure reasons and *Retry failed* fit inside the 1020x640 minimum window |
| `setup_dialogs_keep_the_server_they_were_opened_for` | changing the sidebar while a setup dialog is open does not retarget migration, presets or world commands to the newly selected server |
| `multiworld_uses_the_unsaved_settings_version` | a version edited in Settings but not saved is committed before the Multiverse job, so the plugin matches the version the user sees |
| `join_server_launches_the_selected_prism_instance_and_remembers_it` | the configured `server-ip` reaches the dialog and launch plan, the Prism instance launches with `--launch` and `--server`, launcher/instance choices persist, the launcher picker switches to MultiMC, and *Start & test join* waits through the EULA for Running before opening the test client |
| `join_fallback_states_offer_truthful_actions_and_copy` | no address, no instances and no Prism/MultiMC each show the exact fallback actions, hide dead join controls, and never report a false success |
| `test_join_status_ping_shows_motd_version_and_players_without_launching` | a real loopback server speaking the Minecraft status protocol produces the MOTD, version/protocol and players in the dialog; the result survives Starting, clears on address change and stop, and no launcher is invoked or preference written |
| `test_join_status_closed_port_shows_connection_error` | a closed loopback port shows the connection-refused/timed-out error in the dialog |
| `test_join_status_bare_listener_shows_handshake_error` | a TCP listener that accepts but never answers the status handshake shows the handshake-rejected/timed-out error and never reports online |
| `test_join_status_malformed_response_shows_malformed_error` | a listener that answers with a valid Minecraft frame containing non-JSON shows the malformed/non-Minecraft error, not online |
| `test_join_status_from_an_old_dialog_is_discarded` | a slow status check for server A finishing after the dialog switches to server B is discarded, never shown as B's result |
| `test_join_status_result_renders_in_the_dialog` | a fixed online status renders the Status online chip, MOTD, version/protocol and players in the join-dialog snapshot |
| `status::tests::reads_motd_version_and_players_from_a_status_response` | a real loopback Server List Ping response yields the known MOTD, version, protocol and online/max counts |
| `status::tests::accepts_a_plain_string_motd_and_strips_formatting` | a plain string MOTD with legacy formatting codes is accepted and stripped |
| `status::tests::reports_a_closed_port_as_a_connection_error` | a closed loopback port is a connection-class failure |
| `status::tests::reports_a_listener_that_never_answers_as_a_handshake_error` | a silent TCP listener is a handshake-class failure and never online |
| `status::tests::reports_a_non_minecraft_json_payload_as_malformed` | a valid frame carrying non-JSON is a malformed/non-Minecraft failure |
| `status::tests::a_packet_with_the_wrong_id_is_not_a_status_success` | a status frame with the wrong packet id is rejected as malformed |
| `status::tests::empty_or_unrelated_json_is_not_a_status_success` | empty and unrelated JSON objects are not accepted as Minecraft status responses |
| `backup::tests::automatic_backups_get_the_auto_prefix_and_prune_only_auto_archives` | automatic archives use their own prefix; retention keeps the newest requested count and never removes manual or pre-migration archives |
| `backup::tests::list_orders_same_second_archives_like_retention` | same-second `auto-backup-*` archives are listed newest serial first, matching retention's order |
| `backup::tests::prune_failure_is_reported_as_a_typed_outcome` | a directory that cannot be pruned produces the typed `cleanup_error` outcome while the fresh archive is retained |
| `schedule::tests::countdown_never_shows_a_sixty_minute_component` | boundary values 59s/60s/3,599s/3,600s/7,199s/7,200s/86,399s/86,400s render floor hour/minute components and never `60m` |
| `schedule::tests::backup_schedule_fires_once_at_each_due_time_and_skips_while_stopped` | a fake clock proves one backup per due time, a fresh future re-arm, preservation across a short stop, and no catch-up after a missed due time |
| `schedule::tests::restart_warnings_and_stop_happen_once_then_rearm_in_the_future` | a fake clock proves 5-minute/1-minute/10-second `say` actions, one `stop`, a fresh future next-run, and no duplicate firing |
| `schedule::tests::restart_never_catches_up_while_stopped_and_rearms_when_running` | a short stop preserves a future restart timer; a timer whose due time passed while stopped is cleared, and the later Running transition arms a fresh future time |
| `schedule::tests::restart_warnings_missed_while_stopped_are_not_replayed_with_false_leads` | resuming 30 seconds before a restart consumes the elapsed 5-minute/1-minute warnings without saying them and still emits the 10-second warning |
| `schedule::tests::a_paused_tick_skips_stale_warning_text_but_keeps_later_leads` | a delayed Running tick marks past warning thresholds without replaying their stale text, then sends the remaining lead on time |
| `schedule::tests::scheduler_normalizes_loaded_timers_with_one_rule_and_resolves_legacy_requested` | the schedule owner's load normalization uses the same future-preserve/missed-clear rule, is idempotent, keeps historical outcomes and converts a legacy stuck `Requested` record to `Unknown` |
| `schedule::tests::scheduler_policy_replacement_keeps_only_still_valid_timers` | replacing an unchanged policy preserves both timers; changing an interval, mode or warning set disarms only the affected timer; retention is clamped and last outcomes survive |
| `schedule::tests::scheduler_advances_actions_once_and_records_the_completed_restart_outcome` | one owner returns one backup action, the real warning, then one restart action; it re-arms before returning, never fires twice, records no outcome before execution, and records the completed stop as `Success` with the unobserved-relaunch wording |
| `schedule::tests::scheduler_records_aborted_and_failed_restart_outcomes` | fake-clock restart actions followed by aborted and failed action results persist `Aborted` and `Failed`, never `Requested` |
| `schedule::tests::scheduler_never_catches_up_a_timer_missed_while_stopped` | a stopped tick clears both due timers and returns no actions; the next Running tick arms fresh future times instead of catching up |
| `schedule::tests::schedules_round_trip_with_next_run_and_last_outcome` | interval, retention, next-run and last-run outcome survive serialization |
| `test_join::tests::a_new_request_supersedes_a_slow_old_request` | the newest JoinCheck request wins when an older request finishes later |
| `test_join::tests::a_target_change_clears_the_result_and_cancels_the_request` | changing the target clears the result and cancels the in-flight request |
| `test_join::tests::a_successful_result_survives_starting_but_not_stopping` | a successful result survives Starting and is cleared on stop |
| `test_join::tests::stopping_cancels_an_in_flight_request` | stopping invalidates and cancels an in-flight request even if the server is restarted, so its late response cannot publish |
| `setup_dialogs_fit_the_minimum_window` | migration, presets and multiworld dialogs fit the real 1020x640 minimum window |
| `download_is_refused_while_the_server_is_running` | a running server blocks both download entry points, so its jar cannot be replaced under the JVM |
| `toasts_and_settled_crashes_do_not_wake_forever` | a toast keeps the app awake until it expires, while a crash with no planned relaunch stops waking it |
| `live_server_flow_through_ui` (ignored) | real 1.21.4 server on `127.0.0.1` (so each run's throw-away server-folder JDK does not add a firewall rule): create by typing into the dialog and picking the version, Download not saving drafts, start → `list` from the console input → Restart (new PID, `list` answered again) → Stop → Start → Kill (Offline, Start back, child reaped) → backup → restore |
| `live_java_25_switch_through_start_button` (ignored) | installs Java 21 and 25, downloads real 26.3, configures Java 21, then presses Start: the toast reports the Java 25 switch, the server reaches Running, the saved config now names Java 25, and Stop reaps it |

Each render is saved twice:

- `tests/ui_snapshots/<name>.png` — baseline PNGs, diffed on every run on
  Windows (fails above 0.5% changed pixels or a mean error of 2/255). A missing
  baseline fails the run; keep these files in version control. Linux still runs
  every UI interaction and layout check, but skips the Windows-rendered pixel
  diff unless `CRAFTHOST_COMPARE_SNAPSHOTS=1` is set.
- `target/ui-snapshots/<name>.png` — the latest render, for eyeballing.

After an intentional layout change, delete the affected PNGs and run
`CRAFTHOST_UPDATE_SNAPSHOTS=1 cargo test --test ui` once to write them, then
inspect the new images.

Widget checks assert the command input, quick-command row, tab content, dialog
titles/buttons and both settings Save buttons stay inside the window, that the
two settings columns cannot overlap, that header toasts never cover action
buttons, and that every dialog fits the 1020x640 minimum window.

Settings edits are drafts: *Save runtime* commits them, and *Start server*
commits any pending edits before launching, so the panel and the running server
agree. A download only records the version/jar fields and leaves other edits
(and `server.properties`) alone. Property edits are written only by *Save
properties*; until then the stopped header keeps reporting the port on disk, so
the panel and the next launch still agree.

Lifecycle controls are proven through real widgets in the live test: Start,
Stop (graceful), Restart and Kill. It checks that Restart replaces the OS
process (old PID gone, new PID online, `list` answered again), that Kill ends
the child, reaps it and returns the panel to Offline with Start back, and that
the stopped header renders no Kill/Restart. The fast suite proves the
stopped-state actions are safe no-ops (Restart does not secretly start a
stopped server, Stop cancels a pending relaunch), that Restart commits a
pending settings draft while the running header renders the launched heap,
version, port and jar instead of later drafts, that a crash with auto-restart
schedules one timed relaunch and attempts it, and that Kill or disabling
automatic restarts cancels such a plan before it can start anything.

Not covered by the automated suite: an actual Minecraft client window (the join
test records the launcher plan instead of opening a game), clicking No on a
real UAC prompt (the
firewall test's failure phase makes the real helper exit 3 instead),
the native folder pickers (*Import folder*, *Browse*), the clipboard behind
*Copy*, Op/Kick against a real joined player, a second-machine connection
through the Pinggy relay, a real JVM
crash with auto-restart (the scheduler is covered with a synthetic crash), and
the JVM launch after a scheduled restart (the scheduler records the accepted
stop and explicitly reports that the relaunch was not observed).

The migration engine is tested end-to-end through a loopback Mojang-style
download, and the ignored `live_migration_to_paper_keeps_assets` and
`live_multiverse_download_is_a_plugin_jar` tests were run against the real
PaperMC and Modrinth services. Actual Multiverse world creation still needs a
real Paper server run.

The firewall live test creates a rule for a throw-away verified JDK executable and prints the
scratch Java path and rule name. Remove that rule afterwards with an elevated
`netsh advfirewall firewall delete rule name="Crafthost Java (<hash>)"
program="<printed path>"`; it never deletes or edits the existing Java rules.

The fast suite covers the managed Java API/download/checksum/cancel path and
the tunnel process lifecycle with loopback and fake children. The ignored live
tests were run against the real Adoptium API and the real `free.pinggy.io`
relay, including a byte round trip through a public tunnel address. Reachability
from a second physical machine was not available and remains unverified.

Layout
------

    src/main.rs        window + eframe entry
    src/app.rs         state, background jobs, lifecycle, header/sidebar glue
    src/runtime.rs     process spawn, log streaming, player tracking
    src/minecraft.rs   server.properties, EULA, JDK downloads and jar checks
    src/java_runtime.rs per-server runtime manifest, verification, reuse and removal
    src/update.rs      release manifest, semver check, verified download, exe helper
    src/changelog.rs   compiled release notes and the last-run version decision
    src/loader.rs      Fabric/Quilt/Forge/NeoForge metadata, staged installs, launch args
    src/backup.rs      zip create/list/restore/delete, typed prune outcomes
    src/schedule.rs    schedule owner: normalization, policies, persistence, ticks, outcomes
    src/migration.rs   in-place version/software migration and safety checks
    src/multiworld.rs  Multiverse-Core download and world-create commands
    src/join.rs        Prism/MultiMC client detection and server join plans
    src/tunnel.rs      optional Pinggy TCP tunnel over system SSH and lifecycle
    src/playit.rs      playit agent install, DPAPI secret, claim flow, tunnel API
    src/presets.rs     SMP/PvP/Creative/Hardcore gameplay profiles
    src/theme.rs       palette and widget styling
    src/ui/*.rs        sidebar, console, settings, players, backups, dialogs, setup flows

Notes
-----

- A backup is taken while the server may still be writing; stop the server for
  a guaranteed clean snapshot (restore is only allowed while it is stopped).
- `server.properties` is rewritten by the server itself when it shuts down, so
  reload the tab after stopping if you edited things outside the app.
- A restore stages the archive, swaps the world folders, then copies
  configuration files; while it runs, the server cannot be started, other jobs
  for it are refused, and closing the window is deferred until it finishes.
- A panicked background job is marked failed, so its progress row and the
  restore close guard cannot remain stuck on that job; a panicked restore also
  points at a possible `.crafthost-restore-old-*` folder for recovery.
- Loader creation writes its staged server under the chosen folder's parent as
  `.crafthost-create-<id>` and its installer/log as
  `.crafthost-installer-<id>`. These are removed on failure and after success;
  the chosen server folder itself never appears until the install has fully
  completed.
- Dropping a server's runtime kills and waits for its process, so closing the
  window never leaves Java running. The live test also asserts the restarted and
  killed PIDs are gone. Tests remove their scratch folder when they finish;
  a process aborted by the wgpu harness can leave a `crafthost-ui-*` folder in
  the system temp directory.
