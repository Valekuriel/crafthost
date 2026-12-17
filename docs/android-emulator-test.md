# Android emulator test

The latest Android test APK is kept at `dist\crafthost-latest-android.apk`.
It is a copy of the newest fixed 0.4.1 test APK; the published release APK stays
at `dist\crafthost-0.4.1-android.apk`.

## Start the emulator

Run this from the repository root in PowerShell:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\android-emulator-test.ps1
```

The script uses the AVD `Medium_Phone_API_37.0` and the Android SDK at
`C:\Users\Joris\AppData\Local\Android\Sdk`. It starts the emulator, waits for
Android to finish booting and then installs `dist\crafthost-latest-android.apk`
with `adb install -r`.

The first run writes the marker file
`%LOCALAPPDATA%\Crafthost\android-emulator-test\installed.marker`. Later runs
find that marker and only start the emulator. They do not install the APK
again, so an in-app update can be tested.

Options:

```powershell
# Install the APK again even though the marker file exists
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\android-emulator-test.ps1 -ForceInstall

# Use another APK, AVD or SDK folder
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\android-emulator-test.ps1 -ApkPath path\to\app.apk -Avd Another_AVD -Sdk D:\Android\Sdk
```

To get a fresh "first start", delete the marker file or pass `-ForceInstall`.
