# Android emulator test

The latest Android test APK is kept at `dist\crafthost-latest-android.apk`.
It is a copy of the newest fixed 0.4.3 test APK; the published release APK stays
at `dist\crafthost-0.4.3-android.apk`.

## One-click start from the desktop

Double-click `Crafthost Android Test.cmd` on the Desktop:
`C:\Users\Joris\Desktop\Crafthost Android Test.cmd`.

The file is a copy of `scripts\Crafthost Android Test.cmd` in the repository.
The repository copy is the source; copy it to the Desktop again if the start
file changes. The Desktop copy calls `scripts\android-emulator-test.ps1` in
`C:\Users\Joris\Documents\Freebuff\crafthost\scripts`.

The start file does everything in one window:

1. Checks the Android SDK, the AVD `Medium_Phone_API_37.0`, hardware
   acceleration and `dist\crafthost-latest-android.apk`.
2. Starts the emulator and waits until Android has finished booting.
3. On the first run, installs the APK with `adb install -r` and writes the
   marker file `%LOCALAPPDATA%\Crafthost\android-emulator-test\installed.marker`.
   On later runs it skips the install so in-app updates can be tested.
4. Starts the Crafthost app and shows the emulator window without taking focus.
   The window is normal-sized, not full screen. Click it to test the app.
5. Stays open at the end so errors can be read. Press any key to close it.

The emulator window starts hidden during boot and is shown without activation
after the app is ready. The script does not click or type in the app.

The Desktop copy needs the repository folder and the APK path above. If the
APK is missing, the start file stops with a clear message:
`APK not found at ...\dist\crafthost-latest-android.apk`.

Useful messages during start:

- `Starting emulator...`
- `Waiting for Android to finish booting...`
- `Installing app (first time only)...`
- `App already installed; skipping install (marker found).`
- `App started.`

## Replace the APK

Copy the new APK to `dist\crafthost-latest-android.apk`. The next start still
uses the marker and skips the install, as designed for update tests. To install
the new APK on purpose, run the script with `-ForceInstall`:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\android-emulator-test.ps1 -ForceInstall
```

To get a fresh first start, delete the marker file or pass `-ForceInstall`.
If the APK is missing, the script stops with a clear error before it starts the
emulator.

## Run from a terminal

From the repository root:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\android-emulator-test.ps1
```

The script uses the AVD `Medium_Phone_API_37.0` and the Android SDK at
`C:\Users\Joris\AppData\Local\Android\Sdk`. The emulator and `adb` are called by
absolute path, so they do not need to be in `PATH`.

Options:

```powershell
# Install the APK again even though the marker file exists
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\android-emulator-test.ps1 -ForceInstall

# Run without an emulator window (for headless tests or build machines)
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\android-emulator-test.ps1 -Headless

# Use another APK, AVD or SDK folder
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\android-emulator-test.ps1 -ApkPath path\to\app.apk -Avd Another_AVD -Sdk D:\Android\Sdk
```

The Desktop `.cmd` also accepts these options when it is started from a
terminal, for example:
`"C:\Users\Joris\Desktop\Crafthost Android Test.cmd" -Headless`.

## Network and safety

- `adb` listens on loopback only (`127.0.0.1:5037`).
- The emulator uses its normal Android network (host loopback is `10.0.2.2`).
- The script opens no listener and sets no port forwarding.
- The script does not send mouse or keyboard input to the app.
- The emulator window does not take focus and does not use full screen.

## Requirements and troubleshooting

Checked on this PC:

- AVD `Medium_Phone_API_37.0` exists.
- Android SDK: `C:\Users\Joris\AppData\Local\Android\Sdk`.
- Android Emulator Hypervisor Driver (AEHD 2.2) is installed and usable.
- The AVD boots in about 47 seconds from a cold start.

If the emulator does not start:

- `adb was not found at ...` or `The Android emulator was not found at ...`:
  check the SDK folder or pass `-Sdk`.
- `The AVD '...' does not exist`: open Android Studio Device Manager or pass the
  correct `-Avd` name. The script lists the known AVD names.
- `hardware acceleration is not available`: enable Windows Hypervisor Platform
  in Windows features, or install AEHD in Android Studio Device Manager, then
  restart Windows. The script prints the emulator check output.
- `The emulator exited before Android finished booting`: the script prints the
  last emulator log lines from `%TEMP%\crafthost-android-emulator.err.log` and
  `.out.log`.
- `The emulator did not finish booting within 240 seconds`: try without
  `-Headless` to see the emulator window, or check the AVD in Android Studio.
- `Crafthost did not come to the front screen after launch`: the script tries a
  clean restart once. If it still fails, start the app in the emulator window
  and check the Android log (`adb logcat`).

## Marker file

The first successful install writes
`%LOCALAPPDATA%\Crafthost\android-emulator-test\installed.marker`.
The marker stores the install time, AVD, device serial and APK path. Later runs
find the marker and skip `adb install`, so an in-app update can be tested. If
the app is not installed on the emulator (for example after clearing the AVD),
the script installs the APK again even when the marker exists.
