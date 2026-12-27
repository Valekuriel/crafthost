# Crafthost Android app

Native Android port of the Crafthost desktop app. The UI is the same egui/Rust
interface, rendered with OpenGL ES through eframe/glow inside an Android
`NativeActivity`. There is no WebView and no dependency on the local web panel.

## Layout

- `native/` is a `cdylib` crate (`libcrafthost_native.so`). Its `android_main`
  starts the shared `crafthost::app::App` with eframe's Android backend.
- `app/` is the Gradle module. `MainActivity.java` is a small `NativeActivity`
  subclass that provides the private data folder, browser links and the APK
  installer bridge. `ApkProvider.java` serves the verified update APK to the
  Android package installer.
- Release builds are debug-signed for local testing.

## Build requirements

- Rust targets `x86_64-linux-android` and `aarch64-linux-android`
  (`rustup target add ...`).
- Android SDK with platform 37, build-tools 36 and NDK `30.0.16248370`.
- JDK 17 from Android Studio.

Set the NDK compiler variables, build both `.so` files and copy them into the
Gradle module:

```powershell
$ndk = "C:\Users\Joris\AppData\Local\Android\Sdk\ndk\30.0.16248370\toolchains\llvm\prebuilt\windows-x86_64\bin"
$env:CC_x86_64_linux_android = "$ndk\x86_64-linux-android26-clang.cmd"
$env:CXX_x86_64_linux_android = "$ndk\x86_64-linux-android26-clang++.cmd"
$env:AR_x86_64_linux_android = "$ndk\llvm-ar.exe"
$env:CARGO_TARGET_X86_64_LINUX_ANDROID_LINKER = "$ndk\x86_64-linux-android26-clang.cmd"
$env:CC_aarch64_linux_android = "$ndk\aarch64-linux-android26-clang.cmd"
$env:CXX_aarch64_linux_android = "$ndk\aarch64-linux-android26-clang++.cmd"
$env:AR_aarch64_linux_android = "$ndk\llvm-ar.exe"
$env:CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER = "$ndk\aarch64-linux-android26-clang.cmd"

cd native
$env:CARGO_TARGET_DIR = "..\..\target-android"
cargo build --release --lib --target x86_64-linux-android
cargo build --release --lib --target aarch64-linux-android

cd ..\..
New-Item -ItemType Directory -Force android\app\src\main\jniLibs\x86_64 | Out-Null
New-Item -ItemType Directory -Force android\app\src\main\jniLibs\arm64-v8a | Out-Null
Copy-Item target-android\x86_64-linux-android\release\libcrafthost_native.so android\app\src\main\jniLibs\x86_64\
Copy-Item target-android\aarch64-linux-android\release\libcrafthost_native.so android\app\src\main\jniLibs\arm64-v8a\
```

Then build the APK:

```powershell
cd android
$env:JAVA_HOME = "C:\Program Files\Android\Android Studio\jbr"
$env:ANDROID_HOME = "C:\Users\Joris\AppData\Local\Android\Sdk"
.\gradlew.bat assembleRelease
```

The APK is written to `app\build\outputs\apk\release\app-release.apk`.

## Install

```powershell
$adb = "$env:ANDROID_HOME\platform-tools\adb.exe"
& $adb install -r app\build\outputs\apk\release\app-release.apk
& $adb shell am start -n com.crafthost.android/.MainActivity
```

## Phone layout and features

- Narrow screens use a compact layout: `Servers` opens a top server drawer,
  tabs wrap, dialogs clamp to the screen width and the status bar inset keeps
  the title bar clear of system icons.
- File and folder pickers use the Android Storage Access Framework. Picked
  files (zip, icon, jar) are copied into the app's private folder; imported
  folders (world or server folder) are copied there as well. A destination
  folder for a new server is created inside the app sandbox.
- Managed Java installation downloads the OpenJDK Android build for Java 8,
  17, 21 or 25 (`arm64-v8a` and `x86_64`), verifies its SHA-256, unpacks it into
  the shared cache and copies the runtime into each server folder. The server
  starts it with `LD_LIBRARY_PATH` pointing at the runtime's `lib` folder and
  at `files/crafthost/native-libs`. The Android OpenJDK build links `bin/java`
  and its libraries against `libc++_shared.so` but does not ship it; without
  that file the linker stops with `CANNOT LINK EXECUTABLE "java": library
  "libc++_shared.so" not found`. The Gradle task `prepareBundledCxx` copies the
  NDK's `libc++_shared.so` into `jniLibs` for both ABIs before every build, so
  the APK always carries it. At server start the app extracts the library for
  its ABI from the APK into `files/crafthost/native-libs` once; this keeps the
  verified Java runtime tree unchanged.
- The manifest targets SDK 28 on purpose: Android 10 and newer block executing
  files from the app data folder when the target SDK is 29 or higher. The
  managed Java launcher needs that permission. The app is side-loaded, not a
  Play Store release.
- In-app updates: the app reads the same update feed as the desktop app,
  downloads the `android.apk` asset, verifies size and SHA-256, then hands the
  verified file to the Android package installer. The device asks once for
  permission to install unknown apps.
