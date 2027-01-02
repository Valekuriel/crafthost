# Android emulator test

The Android emulator test runs headless and proves two things on the AVD
`Medium_Phone_API_37.0`:

1. The in-app update installs Crafthost 0.4.8-beta.2 (versionCode 400802) over
   an installed 0.4.3 APK (the old APK stays available at
   `dist\crafthost-0.4.3-android.apk`). Pass `-ExpectedVersion` and
   `-ExpectedVersionCode` to test another published build, for example the
   live stable feed build 0.4.7+2 before beta.2 is built.
2. Crafthost 0.4.8-beta.2 creates a Paper server in the private app folder
   without a `Read-only file system (os error 30)` error.

The test starter is `scripts\android-emulator-test.ps1`. It starts the
emulator with `-no-window`, a cold boot (`-no-snapshot`) and a hidden window.
It never takes window focus, sets no ports and keeps no screenshots.

## One-click start

Double-click `Crafthost Android Test.cmd` in
`C:\Users\Joris\Desktop\Projects\Crafthost`. It calls
`C:\Users\Joris\Documents\Freebuff\crafthost\scripts\android-emulator-test.ps1`
and shows progress with timestamps. The window stays open at the end so the
result can be read. Press any key to close it.

Or run it from a terminal in the repository root:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\android-emulator-test.ps1
```

The test log is `%LOCALAPPDATA%\Crafthost\android-emulator-test\launcher.log`.
The emulator output is in `emulator.out.log` and `emulator.err.log` in the
same folder.

## What the test does

1. Checks the SDK, the AVD, hardware acceleration and the old 0.4.3 APK.
   It points `dist\crafthost-latest-android.apk` back to the old 0.4.3 APK
   when that file differs, so the test never installs the new build directly.
2. Starts the emulator cold and headless. It waits for `adb wait-for-device`
   and then for all three checks:
   - `getprop sys.boot_completed` prints `1`,
   - `pm path android` prints a `package:` line,
   - `cmd package list packages` prints a clean package list with
     `package:android`.
   Right after boot the script turns emulator Wi-Fi off (`svc wifi
disable`). The AVD starts on cellular and auto-connects to Wi-Fi minutes
   later; when Wi-Fi becomes the default network, running downloads (the update
   APK and the Paper jar) drop with "Peer disconnected". The script then waits
   for a real TCP connect to the update host before each download step.
3. Uninstalls any old Crafthost installation and installs the 0.4.3 APK from
   `dist\crafthost-0.4.3-android.apk`. `adb install -r` is retried up to six
   times with growing pauses when it fails with `Broken pipe (32)`, a package
   service error, or an offline device. Before every retry the script waits
   again for the package service.
4. Starts Crafthost 0.4.3, accepts the Terms of Use and Privacy Policy dialog,
   opens Hub, Crafthost settings, Check for updates and Download update.
5. Finishes the Android package installer dialogs (install unknown apps when
   needed, Update this app?, Google Play Protect "Install without scanning").
   It finds the Update button in the Android UI tree, falling back to the
   known position, and stops tapping the installer once Play Protect has
   started the install. It then checks `dumpsys package com.crafthost.android`
   for the expected
   version name and code (defaults: `versionName=0.4.8-beta.2` and
   `versionCode=400802`).
6. Starts the updated app, closes the What's new panel when it appears and
   checks that the main screen is visible.
7. Taps Create a server, chooses Paper, unchecks Start the server automatically,
   confirms Create server, and waits for the server page with the Start server
   button. The server folder shown in the dialog is inside the app storage:
   `/data/user/0/com.crafthost.android/files/crafthost/servers/my-minecraft-server`.

The test ends with `TEST PASSED` or `TEST FAILED: <reason>` in the log. The
headless emulator is stopped at the end unless `-KeepEmulator` is passed.

## In-app update flow on Android

Tapping **Download update** (or the mandatory update starting by itself)
downloads the verified APK, then hands it to Android's own package installer
through `PackageInstaller` (`UpdateInstaller.java`):

1. The APK is copied to `cacheDir/updates/update.apk` with progress.
2. Crafthost checks `REQUEST_INSTALL_PACKAGES` (`canRequestPackageInstalls`).
   If Android has not allowed installs from Crafthost yet, the app shows a
   clear message, opens **Install unknown apps** once, and does not loop.
3. The app opens a `MODE_FULL_INSTALL` session, writes the APK, requests no
   user action (`setRequireUserAction(USER_ACTION_NOT_REQUIRED)` on Android
   12+ with the `UPDATE_PACKAGES_WITHOUT_USER_ACTION` permission), and commits
   with an explicit `PendingIntent` to `UpdateStatusReceiver`.
4. The callback shows progress and maps every failure to a plain sentence
   (signature conflict, invalid APK, incompatible package, storage, blocked,
   aborted, timeout). The old `ACTION_VIEW` installer intent stays as fallback.

The installed app keeps `targetSdk = 28` on purpose. Android 10+ blocks
executing managed Java from app-private storage for apps with `targetSdk >=
29`, and Crafthost runs its Minecraft server Java that way. Because the
installed APK targets SDK 28, Android 14+ still returns
`STATUS_PENDING_USER_ACTION` and shows its own confirmation dialog once; the
app immediately opens that confirmation intent. Zero-click silent install
needs an installed APK with a recent targetSdk, which conflicts with the
managed Java execution Crafthost needs. If the user closes the confirmation
dialog (Cancel or a tap outside it), Android can return to the app without a
session status callback on some versions (seen on API 37). The app therefore
checks 3.5 s after its window regains focus while still `confirming` whether
the version changed; if not, it reports: "The Android update dialog was closed
without installing the update. Tap Install update to try again." While the
package installer or Play Protect is in front, Crafthost has no window focus
and the real status callback decides, so no false failure appears.

## Options

The test seeds the **Beta** update channel as the start value before it
starts the old app (`-UpdateChannel beta` is the default). A fresh app starts
on Stable, so without that seed the old app checks the stable feed and
installs 0.4.7+2 instead of the expected 0.4.8-beta.2. Seeding writes
`files/crafthost/update-state.json` through `run-as`, which only works on a
debuggable APK. The script therefore uses the local debug beta APK
(`android\app\build\outputs\apk\debug\app-debug.apk`) as the old APK when it
exists and the channel is beta. For the release 0.4.3 APK pass
`-UpdateChannel stable`; it cannot take a beta start value because a release
build does not allow `run-as`.

```powershell
# Keep the headless emulator running after the test
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\android-emulator-test.ps1 -KeepEmulator

# Only run the in-app update test, without the Paper server test
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\android-emulator-test.ps1 -SkipServerTest

# Mandatory update flow without touching Hub, Settings or Check for updates.
# On an old 0.4.3 APK the script taps the Update now button on the mandatory
# screen (once to download, once to install); newer APKs start by themselves.
# Only the Android confirmation dialogs are handled.
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\android-emulator-test.ps1 -AutoUpdate -OldApkPath C:\Users\Joris\AppData\Local\Temp\crafthost-oldtest-0.4.5.apk

# Other AVD, SDK folder, APK paths or expected update version
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\android-emulator-test.ps1 `
  -Avd Another_AVD -Sdk D:\Android\Sdk `
  -OldApkPath path\to\crafthost-0.4.3-android.apk `
  -ExpectedVersion 0.4.7 -ExpectedVersionCode 408
```

The old `-Headless` and `-ForceInstall` switches are still accepted but no
longer change anything: the test is always headless and always installs the old
APK fresh.

### Robustness fixes found while testing

- **Cold-boot launcher ANR:** a Pixel Launcher "isn't responding" dialog can
dim the Terms dialog and swallow taps. `Clear-SystemAnr` taps Wait and
`Wait-AmberAt` re-probes until the Accept button is really clear.
- **Hub Settings tile:** the compact 0.4.3 Hub places Settings at `(222,1256)`;
  0.4.6+ has a taller Hub at `(222,1277)`. The script picks by installed
  `versionCode`.
- **Long 0.4.6+ settings page:** 0.4.6 scrolls the Updates card below the first
  screen, so for `versionCode >= 406` the script scrolls, taps Check for
  updates, and finds the solid amber action button with `Find-AmberButton`
instead of relying on one fixed coordinate. The compact 0.4.3 page keeps the
  original single-screen flow.
- **Play Protect and false failures:** Android may pause and resume the app
  while Play Protect is in front. The dismissal fallback only fires when the
  Crafthost window actually has focus again after `confirming`, so Play Protect
  never triggers a false "dialog closed" message.
- **Local feed checks:** `adb reverse tcp:8765 tcp:8765` plus
  `python -m http.server 8765 --bind 127.0.0.1 --directory <feed folder>` was
  used with a temporary 0.4.5 test APK (same Java code, local feed URL) to
  verify normal update, mandatory auto-start, missing permission, signature
  mismatch, and dismissed dialog. These temporary feeds and APKs are not part
  of the repository.

## Update feed

The in-app update reads `https://crafthost.freebuff.site/updates.json`. On
23 December 2026 the feed was updated to publish 0.4.6, including the Android
asset in the `android.apk` object. The app expects this shape:

```json
{
  "version": "0.4.6",
  "download_url": "https://github.com/Valekuriel/crafthost/releases/download/v0.4.6/crafthost-0.4.6-windows-x64.exe",
  "sha256": "...",
  "size": 21502976,
  "linux": { "appimage": {}, "deb": {}, "rpm": {} },
  "android": {
    "apk": {
      "download_url": "https://github.com/Valekuriel/crafthost/releases/download/v0.4.6/crafthost-0.4.6-android.apk",
      "sha256": "d59fd4329c10b4ecda041a0937d14adec3ac354bc5d6fad280332a77a3cd8501",
      "size": 38354639
    }
  }
}
```

If the feed has no `android.apk` or still names an older version, the test
fails at the update step. The feed is served by the Crafthost site Worker
(`crafthost-site/worker/index.js`, routes `/updates.json`). The response has
`Cache-Control: public, max-age=300`, so after a new deploy an emulator can
still see the previous feed for up to five minutes. The test logs the step
result, so a stale feed shows up as an update timeout, not as a server error.

## Emulator details and differences (x86_64, API 37)

The test AVD `Medium_Phone_API_37.0` uses the `google_apis_playstore` system
image with `x86_64` and API 37. Its screen is 1080x2400 at density 420. The
test taps fixed coordinates for this screen size.

- **Broken saved snapshot (root cause of the 13:53 `Broken pipe (32)` run):**
  the AVD had a saved `default_boot` snapshot from 20 December 2026. Booting
  from that snapshot made `system_server` crash right after boot with
  `java.lang.IllegalStateException: Invalid @IntRange(from = -1): -42942` in
  `AppOpsManager$NoteOpEvent`. `sys.boot_completed` still reported `1`, but
  the package service was dead (`cmd: Failure calling service package: Broken
  pipe (32)`), so `adb install` failed at once. Starting the emulator with
  `-no-snapshot` (cold boot) avoids the broken snapshot. The old snapshot is
  still on disk; if you start the AVD from Android Studio with Quick Boot and
  see the same crash, use Device Manager > Cold Boot Now or Delete Snapshot.
- **API 37 and Play Protect:** after the in-app update hands the APK to the
  package installer, the emulator shows "Update this app?" and then the Google
  Play Protect "App scan recommended" dialog. The test chooses More details >
  Install without scanning. On a phone, the same dialog appears once; a user
  taps Install without scanning or Scan app.
- **Install unknown apps:** the first in-app update asks Android to allow
  installs from Crafthost. The test grants `REQUEST_INSTALL_PACKAGES` with
  `appops` before starting the app and also handles the Settings screen if it
  appears.
- **Server creation vs. server start:** the script only creates the Paper
  server (it downloads the Paper jar from the internet). It does not install
  a Java runtime and does not start the server. Starting a 26.x server needs
  the managed Java 25 runtime, which needs `libc++_shared.so` from the APK.
  Server creation uses the app private folder and does not depend on Java; the
  emulator has the same Android sandbox rules as a phone.
- **`CANNOT LINK EXECUTABLE` with the managed Java runtime:** the Android
  OpenJDK builds for Java 21 and 25 link `bin/java`, `libjli.so` and
  `libjvm.so` against `libc++_shared.so`, but their archives do not contain
  that library and Android has no `/system/lib64/libc++_shared.so`. Starting a
  server then fails with `CANNOT LINK EXECUTABLE ".../java": library
  "libc++_shared.so" not found: needed by main executable`. The APK now ships
  the NDK's `libc++_shared.so` for `x86_64` and `arm64-v8a` (Gradle task
  `prepareBundledCxx`). At server start the app extracts the library for its
  ABI from the APK into `files/crafthost/native-libs` and adds that folder to
  `LD_LIBRARY_PATH` after the runtime `lib` folder.
  Reproduced on the emulator: with the full JRE 25 archive and only its own
  `lib` folder the linker reports the same error; adding the bundled
  `libc++_shared.so` makes `java` start.
- **No root access:** the Play Store system image does not allow `adb root`
  or `run-as` for the release-signed app. The test therefore checks the
  installed version through `dumpsys package` and the UI result through a
  single pixel probe (the accent Start server button: amber, or frost blue in the winter theme). The server folder path
  is visible in the New Minecraft server dialog before Create server.

## Last verified runs

On 29 December 2026 the new 0.5.0 items were checked on the headless emulator `Medium_Phone_API_37.0` with a fresh release APK built from the current source:

- **`.mrpack` picker:** a small `fps.mrpack` was pushed to `/sdcard/Download`. In the new-server dialog, **Import modpack (.mrpack)** opened the Android file picker, listed `fps.mrpack` as selectable and returned to the dialog with the preview: FPS Modpack 3.5, Fabric 26.4, loader 0.20.1, 5 server files and 8 client-only files skipped. **Create server** created `fps-modpack` in the app-private folder, installed Java 25 automatically (37.3 MB), downloaded the Fabric loader and the five server mods, applied the overrides and started the server to **Online**.
- **Mods & Plugins list:** the tab showed the live Modrinth search (23 results for Fabric 26.4), the categories, filters and the **Installed** list with all five pack mods in `mods/` (c2me, cloth-config, fabric-api, ferritecore, lithium) and their Delete/Disable actions.
- **Open on Modrinth:** opening Fabric API in the browse list and tapping **Open on Modrinth** started Chrome on `https://modrinth.com/mod/fabric-api`.
- **Loader selection:** the software dropdown offered Vanilla, Paper, Spigot, Bukkit, Purpur, Pufferfish, Leaf, Folia, Fabric, Quilt, Forge and NeoForge; version and loader pickers opened and listed builds for the chosen game version. Quilt 26.4.1 was created with the official Quilt installer and the shared cached Java 25 and started to `Done (8.0055s)!`.
- **Mods and plugins in the app folder:** on Quilt 26.4.1, Modrinth installed Lithium (`lithium-fabric-0.27.1+mc26.4.jar`) into `mods/`; on Paper 26.3, LuckPerms (`LuckPerms-Bukkit-5.5.95.jar`) went into `plugins/`. Both showed in the Installed list with folder and up-to-date state. **Disable** renamed LuckPerms to `.disabled` and showed "not loaded"; **Enable** restored it.
- **Rebuilt APK after the Open folder fix:** a release APK built from `aefae89` and `9ab0dd6` kept the three existing servers on reinstall. The server header for FPS Modpack (Fabric 26.4) and the Settings tab no longer show an **Open folder** button; the Settings help text now says the Files tab shows the server files on this device. The FPS server folder shows Java 25 runtime and shared cache entries in Settings.
- **NeoForge installer temp folder fix:** creating a NeoForge 26.4 server (build 26.4.1-beta) first failed inside the official installer with `java.nio.file.AccessDeniedException: /tmp/java.io...` because Android has no writable `/tmp` for `java.io.tmpdir`. The installer now receives `-Djava.io.tmpdir=<staging>/.crafthost-tmp`. With a rebuilt release APK the installation finished, the server started with Java 25 to `Done (8.389s)!` and stopped cleanly. The same rebuilt APK created Forge 26.4.1 (build 68.0.2) with the official installer; it started to `Done (8.321s)!` and stopped cleanly. The startup log shows a harmless Netty `kqueue` native warning and a Java restricted-method warning (both servers still reached `Done` and answered the stop command).
- **Offline Mods & Plugins list with the wrapped hint:** with Wi-Fi and mobile data off, the Mods & Plugins tab showed the curated list (8 projects, `Available`) and the explanation now wraps across three lines on the phone screen; the **Retry Modrinth** button is visible below it instead of being cut off at the right edge. The filter column shows `Filters unavailable` with **Retry filters**.
- **Clean Android start log:** a fresh release APK built from `0.4.8` with the fixed ANSI parser and the OSHI noise filters started Paper 26.3 to `Done (115.475s)!` with 55 clean live console lines. The harmless OSHI `Did not find udev library...` and `Did not JNA classes...` lines, the OSHI hardware-report stack and the Netty/JLine warnings are hidden; the genuine Spark `async-profiler` warnings stay visible in the console as warnings, and stopping the server added the normal shutdown lines (90 lines total). Unit tests keep real `[main/ERROR]` lines visible.
- **In-app update 0.4.8 -> 0.4.9 with data kept:** debug 0.4.8 (`versionCode=400890`) was installed with five servers and the local feed on port 8765. Hub -> Settings -> Check for updates offered 0.4.9; Download update -> Install update -> Android "Update this app?" -> Play Protect "Install without scanning" installed debug 0.4.9 (`versionCode=400990`, `versionName=0.4.9`) and the app restarted. The SHA-256 list of `config.json`, `server.properties`, `level.dat`, mods and plugin jars before and after was equal for all 18 server files; only `config.json` changed, and only in its version markers (`last_version`, `java_cleanup_version` became `0.4.9`). All five server folders stayed in place.
- **Narrow phone screen (720x1600 px, 320 dpi = 360 x 800 dp):** Library, Servers panel, Hub, Settings/Updates and the server console were checked. The server header now puts the name on its own line and the chips on two short rows instead of squeezing `Java 25` letter by letter off the right edge; the console status and buttons get their own rows, the narrow input shows the short hint `Start the server first`, and the Quick commands stay above the navigation bar. The Updates card and wrapped texts fit inside the dialog.

On 30 December 2026 the FPS Modpack flow was repeated on the headless emulator `Medium_Phone_API_37.0` with the release APK from 29 December 2026:

- **New server dialog and Mods tab on a normal phone width:** the 1080x2400 screen showed that the horizontal modpack hint widened the **New Minecraft server** dialog past both screen edges, and that the three fixed Mods/Plugins columns squeezed the search field and result rows on a regular phone (the layout had only been tuned for 360 dp narrow screens before). The source now keeps the hint below the button on phones and gives the Mods/Plugins tab a full-width phone layout: wrapping category row, collapsed **Filters** section, full-width search and results, and action buttons on their own line in the Installed list. A visual check on the rebuilt release APK follows after the 0.4.9 build.
- **`.mrpack` picker and preview:** **Import modpack (.mrpack)** opened the Android file picker with `fps.mrpack` in Download; selecting it returned the preview: **FPS Modpack 3.5: Fabric 26.4 (loader 0.20.1) - 5 server files, 8 client-only skipped**. Server name (`FPS Modpack`), Minecraft version, Fabric, loader 0.20.1 and the default world name `fps-modpack` were filled in automatically.
- **Auto-Java on Android:** the dialog named **OpenJDK for Android (AngelAuraMC build) 25**, downloaded 37.3 MB once into the app's shared cache, verified it, and copied the runtime into `/data/user/0/com.crafthost.android/files/crafthost/servers/fps-modpack/.crafthost-java`. Logcat showed `java` executing from that server-folder runtime. **Create server** then installed Fabric, the five server mods and the overrides in the same managed folder; the server started with Java 25 to **Online**, and the Installed list showed c2me, cloth-config, fabric-api, ferritecore and lithium in `mods/`. The server was stopped afterwards and the emulator shut down.
- **Automatic Winter theme:** on 30 December 2026 the app started in the forced Winter theme (frost-blue accent instead of amber) without any user action. Hub -> Settings -> Appearance showed the card in the phone dialog without clipping: "Winter is active from 24 December to 5 January." and the fixed-theme note. The 29 December APK still hid the theme controls during winter; the source now keeps Amber/Classic, the master switch and the optional themes configurable during winter. A headless UI test at 420 px width confirms those controls and the visible period labels stay inside the phone screen; the visual check on the rebuilt 0.4.9 APK follows after the release build.

On 26 December 2026 the Android side was checked again on the headless
emulator `Medium_Phone_API_37.0` (x86_64, API 37, Java 25):

- The `CANNOT LINK EXECUTABLE` start error was reproduced: the Android OpenJDK
  JRE archive for Java 25 links `java` against `libc++_shared.so`, which the
  archive does not contain and Android only provides as `/system/lib64/libc++.so`.
  Copying the NDK `libc++_shared.so` next to the runtime made `java` start.
- The fixed debug APK (Rust extracts `libc++_shared.so` from the APK into
  `files/crafthost/native-libs` and adds it to `LD_LIBRARY_PATH`) created a
  Vanilla 26.4.1 server, downloaded Java 25 and started it to
  `Done (29.127s)! For help, type "help"` in the server log. Console command
  `say emulator-console-ok` appeared in the log, the Files tab opened
  `server.properties`, and Backups -> Create backup wrote a 296 KB
  `backup-20261226-232737.zip` with world data. The known harmless OSHI/FFM
  `Symbol not found: setutxent` warnings in the server log stay open.
- The emulator test script now starts on the Beta channel by default and seeds
  `update-state.json` via `run-as`; with an old debuggable 0.4.8-beta.1 debug APK
  the live beta feed updated it to 0.4.8-beta.2. Button probes now tap blank
  button pixels and below the top border so install and create-server taps land.

On 25 December 2026 the Android beta update was checked again on the headless
emulator during the 0.4.8-beta.2 work:

- Beta to beta with debug APKs and a local feed (`adb reverse tcp:8765`):
  installed 0.4.8-beta.1 (`versionCode=400801`) with the seeded `beta`
  channel and local manifest URL. The settings page showed 0.4.8-beta.1 with
  the Beta badge, the Beta channel selected and Android 0.4.8-beta.2 offered.
  Download update -> Install update -> Android "Update this app?" -> Play
  Protect "Install without scanning" installed 0.4.8-beta.2
  (`versionCode=400802`). `config.json` then held `"update_channel":
  "beta"`, and the settings page showed 0.4.8-beta.2 with the Beta badge and
  "You're up to date." on the beta feed.
- Beta build on Stable with the live stable feed: `update_channel` set to
  `stable` in `config.json`, debug manifest URL removed. Check for updates
  showed the stable feed version 0.4.7 and the new wording "You are on a beta
  build. No newer stable release is out yet; the next stable release replaces
  this beta automatically." for Windows, Linux and Android.
- The live emulator test of the script (0.4.3 -> 0.4.7+2, then Paper server
  created) logged `TEST PASSED` again at 15:03 and on 25 December 2026 at
  21:21, after the installer Update button was read from the Android UI tree
  and the installer was no longer tapped after Play Protect started the
  install.
- The debug APKs start slowly on a cold boot (the Android system ANR dialog
  and the Terms dialog appeared minutes later), so the debug beta flow was
  driven with fixed screen taps and pixel-verified button positions. The
  release build test stays fully automatic.

On 24 December 2026 the beta update channel was checked on the headless
emulator with the debug APKs and a local feed (`adb reverse tcp:8765`):

- Beta to beta: installed 0.4.8-beta.1 (`versionCode=400801`) with update
  channel `beta` and the local manifest URL, mandatory 0.4.8-beta.2 feed.
  The app requested `/updates.json?channel=beta`, verified the APK, handed it
  to the Android package installer and installed 0.4.8-beta.2
  (`versionCode=400802`). The update state kept `channel: beta`, and the
  Android settings page showed the Beta badge beside `0.4.8-beta.2`.
- Beta to stable: with the channel still `beta`, the beta feed returned
  stable 0.4.8. The app installed 0.4.8 (`versionCode=400890`), kept
  `channel: beta` in `update-state.json`, and the settings page showed
  `Version 0.4.8` without the Beta badge.

`-UpdateManifestUrl` seeds the debug-only manifest seam and `-UpdateChannel`
(default `beta`) seeds the update channel in the app data folder; when the URL
points at `127.0.0.1:<port>` the script forwards that port with `adb reverse`.

On 24 December 2026 the script ran fully automatically without manual taps
against the live feed and logged `TEST PASSED`:

- Release 0.4.7+2 normal update, 14:02-14:06: old 0.4.3 (`versionCode=403`)
  -> Hub, Settings and Check for updates tapped by the script -> update to
  0.4.7+2 downloaded and verified -> Android package installer confirmed ->
  Play Protect handled by the script -> installed 0.4.7 (`versionCode=408`)
  at 14:05:14, app started with the frost-blue winter theme, Paper server
  created in the app folder, `TEST PASSED` at 14:06:10.

On 23 December 2026 the script ran repeatedly on the warm emulator and logged
`TEST PASSED` each time:

- Release 0.4.7 mandatory update, 23:35-23:37: old 0.4.3 (`versionCode=403`)
  against the live mandatory feed, `-AutoUpdate` mode with the new Update now
  button scan: tap 1 downloaded and verified the 0.4.7 APK, tap 2 opened the
  Android package installer, Play Protect was handled by the script, installed
  0.4.7 (`versionCode=407`) at 23:36:36, app started as 0.4.7, Paper server
  created in the app folder, `TEST PASSED` at 23:37:13.

- Default live feed run 1 (21:24-21:28): old 0.4.3 (`versionCode=403`) -> in-app
  update to 0.4.6 (`versionCode=406`), app start, Paper 26.3 server created in
  `/data/user/0/com.crafthost.android/files/crafthost/servers/my-minecraft-server`
  and the server page opened (no `Read-only file system` error).
- Default live feed run 2 (21:28:16-21:30:17): same full flow, in-app update
  installed 0.4.6 at 21:29:20, app start, Paper server created, `TEST PASSED`
  at 21:30:17.
- New Java code normal flow with local 0.4.5 test APK and local normal feed:
  `CrafthostUpdate: update install requested`, `package installer status=-1`
  (`STATUS_PENDING_USER_ACTION`), then `status=0
  detail=INSTALL_SUCCEEDED: Session installed`; installed 0.4.6 and created
  the Paper server.
- Mandatory flow with `-AutoUpdate` and mandatory feed: after accepting terms
  no Hub/Settings/Check/Update taps; install started by itself at
  21:21:06, confirmation at 21:21:10, installed 0.4.6, server created;
  `TEST PASSED` at 21:22:12. No false "dialog closed" log during Play Protect.
- Missing permission (`appops set com.crafthost.android
  REQUEST_INSTALL_PACKAGES deny`): logcat `REQUEST_INSTALL_PACKAGES permission
  is missing` and `Android has not allowed installs from Crafthost yet...`;
  Android Settings opened once, back showed the error banner, no loop.
- Re-signed APK (different key): logcat `status=5
  INSTALL_FAILED_UPDATE_INCOMPATIBLE ... signatures do not match`; the app
  showed "Android could not update Crafthost because this APK is signed with a
  different key than the installed app..."; no retry loop.
- Dismissed dialog (tap outside): logcat `update dialog was closed without
  installing the update` after focus returned; app showed "The Android update
  dialog was closed without installing the update. Tap Install update to try
  again.", no crash and no retry loop.
- Logs: `C:\Users\Joris\AppData\Local\Crafthost\android-emulator-test\launcher.log`,
  plus `%TEMP%\emu-default-final1.log`, `emu-default-final2.log`,
  `emu-new-normal.log`, `emu-new-mandatory.log`.

On 30 December 2026 the complete 0.5.0 user journey was checked on the headless emulator `Medium_Phone_API_37.0` with a debug test APK built from the current source (no release APK or installer was built):

- Fresh install and Terms accepted. **Create a server** showed the **New Minecraft server** dialog fully inside the phone width (no more clipped right edge). Loader selection picked **Fabric 0.20.1** for Minecraft **26.4.1**. **Create server** downloaded Java 25 automatically (37.3 MB) into the app-private Java cache, unpacked it, copied it into the server folder and started the Fabric server to `Done (9.718s)!` with 90 clean live log lines visible in the Console tab.
- **Mods & Plugins:** the phone layout showed the categories/Installed row, Search Modrinth and the 11 Fabric 26.4 results without overlap. Fabric API was opened, **Install** downloaded it into `mods/`, the Installed tab listed `mods/fabric-api-...jar` as up to date, and **Delete** with confirmation removed it; the Installed list then said no mods were installed.
- **Dashboard:** the server card showed live CPU (peak 40.3%), RAM (about 966 MB, 24% of limit), disk (about 297 MB) and the two-minute history graphs in the two-column phone layout.
- **Node overview:** Settings > Network & nodes now shows the **Nodes** card on Android again (**Open Nodes**), and the Nodes dialog renders the Local node as a phone card with `1 server`, RAM `1.6 GiB / 3.8 GiB (41%)`, disk `3.8 GiB free (61% used)` and `Last answer: Just now`. Local CPU is `n/a`; `run-as com.crafthost.android head /proc/stat` returns `Permission denied` on API 37, while `/proc/meminfo` and `statvfs` work. The card layout and `n/a` fallback are the intended honest Android result.
- **Windows headless live route:** the three existing live UI tests passed on Windows: `live_desktop_auto_java_creation_through_ui` (Quilt 1.21.4, Java 21 downloaded, real Quilt installer), `live_desktop_mrpack_import_creates_fabric_server_through_ui` (Fabric 26.4, Java 25, five pack mods and overrides, started to Done) and `live_server_flow_through_ui` (create server, Start, live console, `list` command and log). Linux runs the same platform-neutral UI tests in CI; no local Linux shell is available on this Windows host.

## Network and safety

- `adb` listens on loopback only (`127.0.0.1:5037`).
- The emulator uses its normal Android network (host loopback is `10.0.2.2`).
- The script opens no listener and sets no port forwarding.
- The script never opens or focuses an emulator window.
- The script reads one screen pixel through a temporary PNG in `%TEMP%` and
  deletes it at once. No screenshot is stored.

## Pinggy tunnel check on 1 January 2027

Test APK: release-signed test build from `cf28a82` + UI wording changes (not a
release build), `Medium_Phone_API_37.0`, headless emulator.

- Fresh install, Terms accepted. In **New Minecraft server** the invite section
  showed only **Pinggy quick tunnel (60 minutes)** with the Android note that
  playit.gg needs its desktop agent. No playit radio or claim button appeared.
- Created a Vanilla 26.4.1 server with invite friends enabled. The server
  reached **Online** and the Pinggy tunnel started automatically in the embedded
  SSH client. Test join showed **Online**, **ready for players**, the Pinggy
  address and **Copy Pinggy address**.
- Status check from the app answered the real server: `Minecraft responded in
  518 ms`, MOTD `My Minecraft server - hosted by Crafthost`.
- The public Pinggy address answered a real Minecraft status ping from the
  Windows host: `yuaft-77-75-207-51.run.pinggy-free.link:45931` returned the
  MOTD, version `26.4.1` and protocol `779`.
- **Copy Pinggy address** put the address in the clipboard; pasting it into the
  console input later showed the full address again. This is the Android
  equivalent of needing the address later; Android has no playit claim link by
  design.
- Second check after force-stopping the app and starting the stopped server
  again: new Pinggy address `ihzzf-77-75-207-51.run.pinggy-free.link:37775`,
  and the external Minecraft status ping returned the same MOTD and version.
- The server was stopped cleanly (`Server stopped.`), the app was force-stopped
  and the emulator shut down.

## Discord bot check on 1 January 2027 (round 4)

Test APK: debug test build `app-debug.apk` from current source (0.5.1, UI
snapshots from `6f4723b`), x86_64 native library rebuilt with the round 4
code, `Medium_Phone_API_37.0`, headless cold boot (`-no-window -no-snapshot`).
This was a test APK only, not a release build. Airplane mode was on and Wi-Fi
and mobile data were off for the whole check, so no request reached Discord.

Test content: two signed stable packages (`2027.01.01.1`, min app 0.5.1) built
with the local content key from the current `content/` files, seeded under
`files/crafthost/content/stable/active.crafthostpack` with `run-as`. One has
`application_id` `123456789012345678` (a test id), the other has no
`application_id`. The card showed the commands from the package
(`/status, /address, /start, /stop`) in both runs.

### Run 1: with application id, full token flow and invite button

- Fresh install, Terms accepted, Hub -> Settings, scrolled to the Discord bot
  card. It showed **This computer**, **No bot token saved.**, the password
  field, disabled **Save token**, **Add bot to Discord** and **Status Offline**.
- Tapped **Add bot to Discord**. Chrome opened, and the Android transition log
  recorded the exact link:
  `https://discord.com/oauth2/authorize?client_id=123456789012345678&scope=bot%20applications.commands&permissions=2048`.
- Saved fake token `fake-test-token.for-crafthost-tests.0123456789`. The card
  changed to `Saved token: Bot ••••6789`, cleared the input, showed **Replace
  token** and **Remove token**, and **Status** changed to `Reconnecting
  (attempt 3)` with the offline DNS error line.
- Checked the Android vault with `run-as`: `shared_prefs/crafthost_secret_vault.xml`
  holds only `iv:ciphertext`, and a recursive search for the fake token text in
  the app files and preferences found nothing.
- Replaced the token with `fake-token-9876543210-zzzzzzzzzzzz`. The card showed
  `Saved token: Bot ••••zzzz`, cleared the field and restarted the status
  (`Reconnecting`).
- Tapped **Remove token**. The card showed **No bot token saved.**, disabled
  **Save token**, **Status Offline**, and the vault file became `<map />`.

### Run 2: without application id, full token flow again

- Seeded the signed package without `application_id`, force-stopped and
  reopened the app, opened Hub -> Settings and scrolled to the card. The card
  showed the package commands, **No bot token saved.** and **Status Offline**.
  There was **no Add bot to Discord** button, and the card showed: `No invite
  button: the content package does not set an application id. Add the bot with
  its invite link from the Discord Developer Portal.`
- Saved a fake token, then replaced it with
  `fake-third-token-aaaa1111bbbb2222cc`. The card showed `Saved token: Bot
  ••••22cc`, cleared the field and restarted **Reconnecting** with the offline
  DNS error line.
- Removed the token: **No bot token saved.**, **Status Offline**, vault file
  `<map />`.
- The headless emulator was stopped with `adb emu kill`; temporary screenshots,
  test packages and build folders were removed afterwards.

## Release 0.5.1-beta.2 Beta check on 2 January 2027

Environment: existing headless `Medium_Phone_API_37.0` emulator, release APKs
from `dist/` only, live feeds at `https://crafthost.freebuff.site/updates.json`
(stable) and `?channel=beta` (beta). The emulator was in airplane mode at the
start; after airplane mode was turned off and mobile data was enabled, the
network answered. Wi-Fi stayed off for a stable cellular connection.

- **0.4.3 to 0.5.0 (stable feed):** the release 0.4.3 APK (`versionCode=403`)
accepts no beta channel and has no debug manifest seam, so it checks the
stable feed. Hub -> Settings -> Check for updates offered 0.5.0; Download
update -> Android package installer -> Play Protect "Install without
scanning" installed 0.5.0 (`versionCode=500090`). The app started as 0.5.0.
- **0.5.0 to 0.5.1-beta.2 (beta feed):** switched to the Beta channel in Hub ->
Settings and the automatic check failed with: `Update check failed: The
Android APK is 64.7 MB; the limit is 64.0 MB.` The shared 64 MiB download
limit rejected the 67,862,328-byte 0.5.1-beta.2 APK before any download started.
Fixed in `src/update.rs` for the next build: the Android APK limit is now
160 MiB (`MAX_ANDROID_DOWNLOAD_BYTES`) while the desktop packages keep the
64 MiB cap; `update::tests::android_apk_can_be_larger_than_the_desktop_limit`
covers it. The already released 0.5.0 and 0.5.1-beta.2 APKs still carry the old
64 MiB limit, so a complete 0.4.3 -> 0.5.1-beta.2 in-app update over the live feeds
stays blocked until a build with the fix is installed.
- **0.5.1-beta.2 release APK, Paper server:** because the in-app hop was blocked, the
release APK `dist/crafthost-0.5.1-beta.2-android.apk` (`versionCode=500290`) was
installed fresh with `adb install`. Terms accepted, Create a server, software
Paper, Minecraft 26.3, default folder, `Start the server automatically when
it is ready` left checked. Create server downloaded the Paper 26.3 server
jar (52.8 MB), the app fetched Java 25, and the server reached `Starting`
then `Online` with `Done (98.132s)! For help, type "help"`. The emulator
shell saw the Java process and port 25565 listening (`/proc/net/tcp6`).
- **Script updates:** the 0.5.1-beta.2 create dialog has an extra snapshots checkbox,
so the script scrolls the dialog to the bottom before choosing Paper
(software at y=912, Paper at y=994, Create server at y=1706). From 0.5.0 on
it leaves the default automatic start checked and waits until the Paper
server answers on port 25565 instead of probing for a Start button that is
replaced by Kill while the server runs.

## Oversized APK check on 2 January 2027

Environment: headless `Medium_Phone_API_37.0` emulator (`-no-window -no-snapshot`), a
debug test APK built from the 0.5.1-beta.2 source (`versionCode=500390`, no release APK or tag),
and a local beta feed served on loopback through `adb reverse`. The feed advertised
version 0.6.0 with a 170.0 MiB Android APK (`178,257,920` bytes) and valid Windows, Linux
and Android entries. The app was seeded with `{"channel":"beta"}` and the debug
`update-manifest-url.txt`; the server log showed `GET /updates.json?channel=beta`.

- Fresh install, Terms accepted, Hub -> Settings -> scroll to Updates. The automatic and
  manual **Check for updates** flows showed the card error: `Update check failed: The
  Android APK is 170.0 MB; Crafthost accepts Android APKs up to 160.0 MB for in-app
  updates. Download the APK from the Crafthost site and install it by hand.`
- The Updates card also showed the Android limit note (`Crafthost downloads Android APKs
  up to 160.0 MB ... larger APKs must be installed by hand from the Crafthost site`) and
  the footer `The APK comes from the Crafthost site. Crafthost verifies its SHA-256 and
  uses Android's own package installer, with the standard Android installer as fallback.`
- No `files/crafthost/updates` folder was created, the installed package stayed at
  `versionName=0.5.1-beta.2` / `versionCode=500390`, and **Close** returned to the main screen.
  The emulator was stopped with `adb emu kill`; screenshots and temporary build files
  were deleted.
- Desktop check: `update::tests::android_apk_can_be_larger_than_the_desktop_limit` passed
  and confirms the same feed with the oversized APK still validates for Windows and
  Linux (`UpdateKind::Windows` and `UpdateKind::Deb`).
