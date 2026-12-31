# Android sideloading and Play Protect

Status: 2026-12-31, Crafthost 0.5.1 Beta. This note records official source
facts and tests on real Android emulators, including the signed 0.5.1 release
APK (versionCode 500190) on Android 14 and Android 17.

## Official sources

- Google Play Protect help: Play Protect checks apps when they are installed
  and scans the device periodically. For apps from outside Google Play it can
  warn about potentially harmful apps, disable them or remove them. A user can
  choose to scan an unknown app or install it without scanning.
  <https://support.google.com/googleplay/answer/2812853>
- Android developer verification: enforcement for unregistered apps starts on
  30 September 2026 in Brazil, Indonesia, Singapore and Thailand for
  participating stores, with global enforcement planned for 2027. ADB installs
  and developer Advanced Flow are the documented paths for apps that are not
  registered.
  <https://developer.android.com/developer-verification>,
  <https://developer.android.com/developer-verification/guides>,
  <https://developer.android.com/developer-verification/guides/faq>
- ADB: `adb install` installs a local APK through the shell user.
  <https://developer.android.com/studio/command-line/adb>

## Why Crafthost shows a Play Protect warning

Crafthost's Android app uses `targetSdkVersion 28` on purpose. Android 10 and
newer block executing files from the app data folder when an app targets API 29
or higher. Crafthost needs that folder to run the managed Java runtime for
Minecraft servers.

Because of that older target level, Play Protect displays this warning during
an on-device package install on both Android 14 and Android 17:

- Title: **Unsafe app blocked**
- App: **Crafthost**
- Text: **This app was built for an older version of Android and doesn't
  include the latest privacy protections.**
- Actions: **More details** and **Got it**. After **More details**, the
  dialog shows **Install anyway**.

Play Protect's own verification log during the same test reported
`Verification finished for com.crafthost.android. Result: Pass` and
`APK Analysis scan finished for com.crafthost.android. Verdict: 0`. The dialog
is a target-SDK compatibility warning, not a malware detection.

## Install paths for users

### ADB (cleanest on a PC)

1. Enable **USB debugging** in Developer options.
2. Connect the phone and run `adb install crafthost-<version>-android.apk`.

On both test emulators `adb install` returned `Success` with no Play Protect
prompt, no block and no 24-hour wait. Package manager recorded
`com.android.shell` as the initiating package, and the emulator setting
`verifier_verify_adb_installs` was `0`.

### On-device manual install

1. Open the downloaded APK in the phone's file manager.
2. Allow the file manager to install unknown apps when Android asks
   (Android 14: **Settings → Install unknown apps → Allow from this source**;
   Android 17: **Continue** in the system dialog).
3. Confirm the install dialog.
4. If Play Protect shows **Unsafe app blocked**, tap **More details**, then
   **Install anyway**.

Do not turn Play Protect off for the whole phone. On the emulator test with the
debug test APK, the file-manager install still ended in **App not installed**
(`INSTALL_FAILED_VERIFICATION_FAILURE` on a `file://` install session) on
Android 14 after the Play Protect warning. The same debug APK installed with
`adb install` on both Android 14 and Android 17.

The signed 0.5.1 release APK was tested through the file manager on Android 14
(`Crafthost_API_34`): after allowing installs from the Downloads source, tapping
`crafthost-0.5.1-android.apk` showed the update prompt, then Play Protect showed
**Google Play Protect — App scan recommended** / **Crafthost** / **Play Protect
hasn't seen this app before...** with **More details**, **Scan app** and
**Don't install app**. **More details** revealed **Install without scanning**;
tapping it finished with **App installed.** and package manager reported
version 0.5.1, versionCode 500190. On this signed release APK the dialog was
not the **Unsafe app blocked** target-SDK variant seen with the debug APK, but
the flow through **More details** was the same and ended in a successful
install without disabling Play Protect.

## Emulator tests (headless)

Test APK: local debug build of the current source, version 0.5.0, no release
signing or installer. Emulators were started with `-no-window -no-audio
-no-boot-anim -gpu swiftshader_indirect -no-snapshot-load -no-snapshot-save`.

| Emulator | Android | Play Protect dialog | ADB install | Tunnels |
| --- | --- | --- | --- | --- |
| `Crafthost_API_34` | 14 (API 34, security patch 2023-09-05) | Unsafe app blocked, target-SDK warning; More details shows Install anyway | Success | Pinggy works end-to-end; Playit hidden |
| `Medium_Phone_API_37.0` | 17 (API 37, security patch 2026-08-05) | Unsafe app blocked, target-SDK warning; More details shows Install anyway | Success | Pinggy works end-to-end; Playit hidden |

On both emulators the Play Protect scan log showed APK Analysis `Verdict: 0`
and `Result: Pass`; no harmful-app or malware verdict was recorded.

Signed 0.5.1 release APK retest on 2026-12-31: `adb install -r` returned
`Success` on both emulators, the app started, package manager reported version
0.5.1 / versionCode 500190, and the Dashboard showed player peak
`peak 0 / Do 31.12. 16:50` together with dated hardware peaks such as
`peak 292 MB (0.29 GB) at 2026-12-31 16:50:46`.

## Tunnel behavior on Android

Playit has no Android agent. The app therefore offers only Pinggy on Android,
defaults new Android servers to Pinggy, hides the Playit dashboard action, and
states why in the UI. Pinggy uses the embedded pure-Rust SSH client (`russh`)
with no system `ssh` and no account. On both emulators the public Pinggy
address answered a real Minecraft status ping with the server's JSON response,
disabling the tunnel closed the public address, and enabling it again
allocated a new address.

## Remaining work

- Repeat the manual file-manager install with the signed release APK on
  Android 17; the Android 14 file-manager path is now tested and succeeded.
- Continue the official Advanced Flow test on a physical device (developer
  options, restart, 24-hour wait, PIN/biometric). Emulators were tested through
  ADB and the normal package installer; the emulator images do not enforce the
  physical-device 24-hour wait.
