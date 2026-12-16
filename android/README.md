# Crafthost Android test shell

A small native Android wrapper (Kotlin + WebView) around the Crafthost web panel.
It is a test build for the Android emulator and is not a Play Store app.

## Start the panel on the PC

Run the panel from the repository root:

```powershell
cargo run --bin crafthost-panel -- --port 8443
```

The panel listens on `127.0.0.1:8443` with a self-signed HTTPS certificate.
From the Android emulator the host PC is reachable at `https://10.0.2.2:8443/`.
That is the app's default address.

## Build

The PC already has the Android SDK at
`C:\Users\Joris\AppData\Local\Android\Sdk` and the Android Studio JDK at
`C:\Program Files\Android\Android Studio\jbr`.

Set both paths, then build the debug-signed release APK:

```powershell
cd android
$env:JAVA_HOME = "C:\Program Files\Android\Android Studio\jbr"
$env:ANDROID_HOME = "C:\Users\Joris\AppData\Local\Android\Sdk"
.\gradlew.bat assembleRelease
```

The APK is written to `app\build\outputs\apk\release\app-release.apk`.
The release build type uses the debug signing key for local testing.

## Install on the AVD

Start the emulator and install the APK:

```powershell
$adb = "$env:ANDROID_HOME\platform-tools\adb.exe"
& "$env:ANDROID_HOME\emulator\emulator.exe" -avd Medium_Phone
& $adb install -r app\build\outputs\apk\release\app-release.apk
& $adb shell am start -n com.crafthost.android/.MainActivity
```

Or install the copy in `C:\Users\Joris\Downloads\crafthost-android-0.3.9-test.apk`
with `adb install -r`.

## What the app does

- Opens `https://10.0.2.2:8443/` by default. Tap **Settings** to change the
  address. The default can be restored there.
- Keeps panel login cookies across restarts and flushes cookies when the app
  pauses or stops.
- Accepts a self-signed certificate only for `10.0.2.2`, `127.0.0.1`,
  `localhost`, `*.local` and private LAN addresses (10/8, 172.16/12,
  192.168/16, 169.254/16, IPv6 ULA and link-local). Public addresses must have
  a trusted certificate.
- Blocks navigation and subresource requests to any host, port or scheme other
  than the configured panel address. Cleartext HTTP is off in the manifest.
- Back goes back in the WebView, then exits the app.
- File upload uses the Android file picker. Downloads are streamed from the
  panel into `Downloads` (Android 10+) or the app's Downloads folder
  (Android 8 and 9).
- Hardware keyboard input goes to the focused WebView, including the panel
  console input.
- Shows an offline notice with the panel address and the panel start command
  when the panel cannot be reached.
