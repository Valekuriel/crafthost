# Release 0.4.8-beta.2 — preparation and commands for 23:20

Do not run these steps before 23:20. This file is only the plan and the copy-paste
commands for the release window.

- Version: `0.4.8-beta.2` (`Cargo.toml`, workspace version; the app reads it at
  build time)
- Android: `versionName 0.4.8-beta.2`, `versionCode 400802` (Gradle derives both
  from `Cargo.toml`: base 4008 × 100 + beta number 2)
- GitHub release: tag `v0.4.8-beta.2`, title `Crafthost 0.4.8-beta.2`,
  **pre-release** (`--prerelease`), never stable
- Release notes: `RELEASE-0.4.8-beta.2.md` (also copied to
  `dist/release-notes-0.4.8-beta.2.md` for `gh release create`)

## Assets (5 files, exact names)

    crafthost-0.4.8-beta.2-windows-x64.exe
    Crafthost-0.4.8-beta.2-x86_64.AppImage
    crafthost_0.4.8-beta.2_amd64.deb
    crafthost-0.4.8-beta.2-1.x86_64.rpm
    crafthost-0.4.8-beta.2-android.apk

## Before the build (any time before 23:20)

- Working tree clean on `main`; this preparation commit pushed.
- Linux CI run for the latest `main` commit is green (it also builds and
  uploads the three Linux packages as workflow artifact
  `crafthost-linux-packages`).
- No build, tag or release before 23:20.

## 23:20 — build and publish

### 1. Windows executable (PowerShell or Git Bash, repo root)

```bash
cargo build --release
./target/release/crafthost.exe --version          # must print 0.4.8-beta.2
cp target/release/crafthost.exe dist/crafthost-0.4.8-beta.2-windows-x64.exe
```

### 2. Android APK (PowerShell, repo root; follows `android/README.md`)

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
cd android\native
$env:CARGO_TARGET_DIR = "..\..\target-android"
cargo build --release --lib --target x86_64-linux-android
cargo build --release --lib --target aarch64-linux-android
cd ..\..
New-Item -ItemType Directory -Force android\app\src\main\jniLibs\x86_64 | Out-Null
New-Item -ItemType Directory -Force android\app\src\main\jniLibs\arm64-v8a | Out-Null
Copy-Item target-android\x86_64-linux-android\release\libcrafthost_native.so android\app\src\main\jniLibs\x86_64\
Copy-Item target-android\aarch64-linux-android\release\libcrafthost_native.so android\app\src\main\jniLibs\arm64-v8a\
cd android
$env:JAVA_HOME = "C:\Program Files\Android\Android Studio\jbr"
$env:ANDROID_HOME = "C:\Users\Joris\AppData\Local\Android\Sdk"
.\gradlew.bat assembleRelease
cd ..
Copy-Item android\app\build\outputs\apk\release\app-release.apk dist\crafthost-0.4.8-beta.2-android.apk
```

Check the APK package version (aapt from the installed build-tools):

```powershell
$aapt = (Get-ChildItem "$env:ANDROID_HOME\build-tools" -Directory | Sort-Object Name -Descending | Select-Object -First 1).FullName + "\aapt.exe"
& $aapt dump badging dist\crafthost-0.4.8-beta.2-android.apk | Select-String "package:"
# expect: versionCode='400802' versionName='0.4.8-beta.2'
```

### 3. Linux packages from the green CI run (Git Bash, repo root)

Wait for the `Linux` workflow run on the latest `main` commit, then download
its artifact and copy the three packages into `dist/`:

```bash
gh run list --workflow linux.yml --limit 3
gh run watch <run-id> --exit-status
gh run download <run-id> -n crafthost-linux-packages -D dist-linux
find dist-linux -maxdepth 1 -type f \( -name '*.deb' -o -name '*.rpm' -o -name '*.AppImage' \) -exec cp {} dist/ \;
ls -l dist/*0.4.8-beta.2*
```

If the workflow run has not finished yet, wait for it; do not use packages from
an older run.

### 4. Check all five assets

```bash
ls -l dist/crafthost-0.4.8-beta.2-windows-x64.exe \
      dist/Crafthost-0.4.8-beta.2-x86_64.AppImage \
      dist/crafthost_0.4.8-beta.2_amd64.deb \
      dist/crafthost-0.4.8-beta.2-1.x86_64.rpm \
      dist/crafthost-0.4.8-beta.2-android.apk
sha256sum dist/*0.4.8-beta.2*
```

Quick package metadata checks:

```bash
dpkg-deb --info dist/crafthost_0.4.8-beta.2_amd64.deb | grep Version
rpm -qip dist/crafthost-0.4.8-beta.2-1.x86_64.rpm | grep -E "Version|Release"
# .deb: Version: 0.4.8~beta.2
# .rpm: Version: 0.4.8, Release: 0.beta.2.1
```

### 5. Create the GitHub pre-release

```bash
gh release create v0.4.8-beta.2 \
  --prerelease \
  --title "Crafthost 0.4.8-beta.2" \
  --notes-file dist/release-notes-0.4.8-beta.2.md \
  dist/crafthost-0.4.8-beta.2-windows-x64.exe \
  dist/Crafthost-0.4.8-beta.2-x86_64.AppImage \
  dist/crafthost_0.4.8-beta.2_amd64.deb \
  dist/crafthost-0.4.8-beta.2-1.x86_64.rpm \
  dist/crafthost-0.4.8-beta.2-android.apk
gh release view v0.4.8-beta.2 --json isPrerelease,assets,url,publishedAt
```

### 6. Website beta feed (after the release exists)

In `crafthost-site/worker/index.js`, add a new first `BETA_SNAPSHOT` entry for
`0.4.8-beta.2` with the five download URLs, SHA-256 hashes and sizes from the
GitHub release (`gh release view v0.4.8-beta.2 --json assets`). Keep the
`0.4.8-beta.1` entry below it. Run the site tests (`bun test`) and deploy the
site as usual. The desktop and Android updaters read the beta feed from there.

### 7. Final checks

- Release page shows **Pre-release**, tag `v0.4.8-beta.2`, and exactly the five
  assets with the names above.
- Stable `/updates.json` still serves 0.4.7; `/updates.json?channel=beta` serves
  0.4.8-beta.2.
- Android versionCode on the release APK is `400802`.
