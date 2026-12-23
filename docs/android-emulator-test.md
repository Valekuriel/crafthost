# Android emulator test

The Android emulator test runs headless and proves two things on the AVD
`Medium_Phone_API_37.0`:

1. The in-app update installs Crafthost 0.4.6 over an installed 0.4.3 APK
   (the old APK stays available at `dist\crafthost-0.4.3-android.apk`).
2. Crafthost 0.4.6 creates a Paper server in the private app folder without a
   `Read-only file system (os error 30)` error.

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
3. Uninstalls any old Crafthost installation and installs the 0.4.3 APK from
   `dist\crafthost-0.4.3-android.apk`. `adb install -r` is retried up to six
   times with growing pauses when it fails with `Broken pipe (32)`, a package
   service error, or an offline device. Before every retry the script waits
   again for the package service.
4. Starts Crafthost 0.4.3, accepts the Terms of Use and Privacy Policy dialog,
   opens Hub, Crafthost settings, Check for updates and Download update.
5. Finishes the Android package installer dialogs (install unknown apps when
   needed, Update this app?, Google Play Protect "Install without scanning")
   and checks `dumpsys package com.crafthost.android` for
   `versionName=0.4.6` and `versionCode=406`.
6. Starts the updated app, closes the What's new panel when it appears and
   checks that the main screen is visible.
7. Taps Create a server, chooses Paper, unchecks Start the server automatically,
   confirms Create server, and waits for the server page with the Start server
   button. The server folder shown in the dialog is inside the app storage:
   `/data/user/0/com.crafthost.android/files/crafthost/servers/my-minecraft-server`.

The test ends with `TEST PASSED` or `TEST FAILED: <reason>` in the log. The
headless emulator is stopped at the end unless `-KeepEmulator` is passed.

## Options

```powershell
# Keep the headless emulator running after the test
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\android-emulator-test.ps1 -KeepEmulator

# Only run the in-app update test, without the Paper server test
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\android-emulator-test.ps1 -SkipServerTest

# Other AVD, SDK folder, APK paths or expected update version
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\android-emulator-test.ps1 `
  -Avd Another_AVD -Sdk D:\Android\Sdk `
  -OldApkPath path\to\crafthost-0.4.3-android.apk `
  -ExpectedVersion 0.4.6 -ExpectedVersionCode 406
```

The old `-Headless` and `-ForceInstall` switches are still accepted but no
longer change anything: the test is always headless and always installs the old
APK fresh.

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
- **Server creation vs. server start:** the test only creates the Paper 26.3
  server (it downloads the Paper jar from the internet). It does not install
  a Java runtime and does not start the server. Starting a Paper server on
  the emulator additionally needs Install Java 25 automatically. Server
  creation uses the app private folder and does not depend on Java; the
  emulator has the same Android sandbox rules as a phone.
- **No root access:** the Play Store system image does not allow `adb root`
  or `run-as` for the release-signed app. The test therefore checks the
  installed version through `dumpsys package` and the UI result through a
  single pixel probe (the amber Start server button). The server folder path
  is visible in the New Minecraft server dialog before Create server.

## Last verified run

On 23 December 2026 the script ran headless from a cold boot and logged
`TEST PASSED`:

- Android ready after the package service checks (`sys.boot_completed=1`,
  `pm path android`, `cmd package list packages`).
- Old APK installed: `versionName=0.4.3 versionCode=403`.
- In-app update installed: `versionName=0.4.6 versionCode=406`.
- App started as 0.4.6; Paper 26.3 server created in
  `/data/user/0/com.crafthost.android/files/crafthost/servers/my-minecraft-server`
  and the server page opened (no `Read-only file system` error).
- Log: `C:\Users\Joris\AppData\Local\Crafthost\android-emulator-test\launcher.log`.

## Network and safety

- `adb` listens on loopback only (`127.0.0.1:5037`).
- The emulator uses its normal Android network (host loopback is `10.0.2.2`).
- The script opens no listener and sets no port forwarding.
- The script never opens or focuses an emulator window.
- The script reads one screen pixel through a temporary PNG in `%TEMP%` and
  deletes it at once. No screenshot is stored.
