# Android 0.5.0 feature inventory

This table lists every 0.5.0 feature with the paths, file access and Java
runtime it uses on Windows/Linux and on Android. Android app data lives in
`/data/user/0/com.crafthost.android/files/crafthost` (from
`MainActivity.dataDir`); servers created in the app live under `servers/`
there. New servers on desktop default to `Documents/Crafthost servers`.

| Feature | Desktop path (Windows/Linux) | Android path | Gap / fallback |
| --- | --- | --- | --- |
| Loader selection (Vanilla, Paper, Fabric, Quilt, Forge, NeoForge, forks) | Official metadata over HTTPS, server files beside the chosen folder, installer temp in the server staging folder | Same metadata and installers. Server folder is the app-private `servers/<name>` folder. Forge/NeoForge installers get `-Djava.io.tmpdir=<server staging>/.crafthost-tmp` because Android has no writable `/tmp` | None for the listed loaders |
| Auto-Java | Adoptium JDK 8/17/21/25 downloaded into `data_dir()/java/temurin-N`, verified, then copied into the server's `.crafthost-java` | Android OpenJDK (AngelAuraMC) archives for the device ABI into the same app-private `java/temurin-N`, SHA-256 verified, copied into the server's `.crafthost-java`. `bin/java` runs with `LD_LIBRARY_PATH` pointing at the runtime `lib/` and the `libc++_shared.so` extracted from the APK into `native-libs/` | System Java/PATH discovery is intentionally desktop-only; Android always uses the managed runtime. No gap for auto-Java |
| Mods & Plugins | `server/mods/` or `server/plugins/`; downloads stage in `platform::temp_dir()` (`%TEMP/` / `/tmp`), install records in `data_dir()/content-install/`. Scan, install/update, disable (rename to `.disabled`), rename, delete, backup | Same folders inside the app-private server folder. `platform::temp_dir()` is the app-private `tmp/` folder, not `/tmp` and not the system cache. Picker output is copied to `picks/` | None. Every installed mod/plugin row has a direct **Rename** button with a name field, Confirm rename and Cancel rename; the file in `mods/` or `plugins/`, the install record and the audit log are updated, and `.disabled` is kept on disabled entries. Works locally and through a remote node |
| Modpack import (`.mrpack`) | Picker reads from disk; staging in `platform::temp_dir()`; backup and files written into the server folder; existing-file conflicts stop before writing | File picker copies the picked `.mrpack` to app-private `picks/`; staging uses app-private `tmp/`; same backup/conflict rules; client-only files skipped | None |
| Dashboard | Live CPU/RAM/disk/players/uptime and peaks. Windows uses Win32 APIs; Linux reads `/proc` and `statvfs` | Same dashboard code. Android now uses the Linux backend (`/proc/<pid>/stat`, `/proc/meminfo`, `statvfs`) instead of the empty `sys_other` fallback. Server RAM/disk and per-server CPU work; server-process CPU peaks work in the live dashboard | Android per-server CPU is read from the server's `/proc/<pid>/stat`; the whole-device CPU in Node overview is `n/a` because Android 37 denies app UIDs access to `/proc/stat` (SELinux permission denied) |
| Themes (Amber/Classic, automatic seasonal themes) | Shared theme/settings code, saved in the config/theme store | Same shared code and config; Appearance is reachable in Crafthost settings. Winter is fixed for 24 Dec to 5 Jan; saved Amber/Classic applies afterwards | None |
| Node overview | Settings > Network & nodes > Nodes > Node overview: table on desktop. Local node first, remote nodes after; CPU/RAM/disk/servers/last answer | Same Nodes card and dialog are now shown on Android; the overview renders as cards. Local node shows server count, RAM and disk from the Linux backend; remote nodes use Heartbeat/Node stats | Local CPU is `n/a` on Android because `/proc/stat` is denied to apps; offline/disabled remote nodes show `n/a` as on desktop |
| Node details / pairing / remote controls | Full Nodes dialog with pairing code, remote node tokens, test/disable/remove | Same Nodes dialog is reachable on Android after the card fix; Connect as node is available separately in Settings | Pairing/remote controls are shared; remote machines are managed over HTTPS as on desktop. Android cannot accept inbound connections as a server, so Android is a node client only (existing product rule) |

## Desktop-only paths outside the 0.5.0 feature list

These were already handled before 0.5.0 and remain intentional differences:

- **Open folder / reveal in file manager:** hidden on Android (`open_folder_supported() == false`); the Files tab shows the same server folder.
- **Automatic firewall rules:** Windows only; Android shows the plain port/firewall hint.
- **Desktop CLI / start-mode / test-client settings:** hidden in Android settings; not needed for the app journey.
- **Tunnels (Playit/Pinggy):** not part of the 0.5.0 feature list. For 0.5.1, Pinggy now runs through an embedded pure-Rust SSH client (`russh`) on Windows, Linux and Android, so Android supports Pinggy without a system `ssh`. Playit still has no Android agent; the Android UI offers Pinggy only and explains why. See `docs/android-play-protect.md` for installation and Play Protect findings.

## Verified on 30 December 2026

Headless Android emulator `Medium_Phone_API_37.0`, debug test APK built from
the current source (no release APK or installer was built or replaced):

- Fresh install, Terms accepted, Create a server, software **Fabric 0.20.1**
  with Minecraft **26.4.1** chosen from the loader list.
- **Install Java 25 automatically** downloaded Java 25 (37.3 MB) into the
  app-private Java cache and unpacked it before Create server. **Create
  server** copied it into the server folder; after mod install, rename and
  removal, **Start server** started the Fabric server and the Console showed
  `Done (1.458s)!` online.
- **Mods & Plugins:** installed Fabric API from Modrinth into `mods/`,
  saw it in **Installed** (`mods/fabric-api-0.170.1+26.4.1.jar`, up to
  date), used the row's **Rename** button to change it to
  `fabric-renamed.jar` with Confirm rename, saw the Installed list show
  `mods - fabric-renamed.jar` and verified the file on disk with `run-as`,
  then deleted it with confirmation; the Installed list became empty and
  `mods/` was empty on disk.
- **Dashboard:** live card showed server CPU peak 40.3%, RAM (~966 MB / 24%),
  disk (~297 MB) and history graphs on Android.
- **Node overview:** Settings > Network & nodes > Nodes > Open Nodes opened
  the Nodes dialog and the Local node card showed 1 server, RAM
  `1.6 GiB / 3.8 GiB (41%)`, disk `3.8 GiB free (61% used)` and `Just now`.
  CPU was `n/a`; `run-as ... head /proc/stat` confirms `Permission denied` for
  the app UID on API 37.
