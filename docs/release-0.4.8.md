# Release 0.4.8 — preparation and commands for 23:20

Do not run these steps before 23:20. This file is only the plan and the copy-paste
commands for the release window. Until 23:20 the repo stays on `0.4.8-beta.2`
(versionCode 400802); nothing here is built or published yet.

- Version: `0.4.8` (`Cargo.toml`, workspace version; the app reads it at build time)
- Android: `versionName 0.4.8`, `versionCode 400890` (Gradle derives both from
  `Cargo.toml`: base 4008 × 100 + stable rank 90 + build counter 0)
- GitHub release: tag `v0.4.8`, title `Crafthost 0.4.8`, **normal release**
  (no `--prerelease`), latest stable release
- Release notes: `RELEASE-0.4.8.md` (also copied to
  `dist/release-notes-0.4.8.md` for `gh release create`). It is 6.5 KB, well
  inside the 16 KiB the updater reads.
- Website: `crafthost-site/worker/index.js` is prepared so that one new first
  `RELEASE_SNAPSHOT` entry for 0.4.8 updates the release list, the roadmap
  (the planned 0.4.8 items flip to shipped automatically), `/updates.json`
  (Windows, Linux, Android), and the Linux/Android download routes.

## Assets (5 files, exact names)

    crafthost-0.4.8-windows-x64.exe
    Crafthost-0.4.8-x86_64.AppImage
    crafthost_0.4.8_amd64.deb
    crafthost-0.4.8-1.x86_64.rpm
    crafthost-0.4.8-android.apk

## Before the build (any time before 23:20)

- Working tree clean on `main`; the preparation commits are pushed.
- `docs/changelog.md` has the `0.4.8` section and `RELEASE-0.4.8.md` is ready.
- `crafthost-site` tests pass (`bun test`); the site is **not** deployed yet.
- No build, tag or release before 23:20; `target/` is untouched until then.

## 23:20 — build and publish

### 0. Version bump (repo root, before the build)

```bash
sed -i 's/^version = "0.4.8-beta.2"/version = "0.4.8"/' Cargo.toml
grep -n '^version' Cargo.toml | head -2          # -> version = "0.4.8"
cp RELEASE-0.4.8.md dist/release-notes-0.4.8.md
```

Build once (step 1) so `Cargo.lock` picks up `0.4.8`, then commit the bump
together with the lock file and push before waiting for Linux CI:

```bash
git add Cargo.toml Cargo.lock
git commit -m "Release 0.4.8"
git push origin main
```

### 1. Windows executable (Git Bash, repo root)

```bash
cargo build --release
./target/release/crafthost.exe --version          # must print 0.4.8 (no beta suffix, no Beta badge)
cp target/release/crafthost.exe dist/crafthost-0.4.8-windows-x64.exe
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
Copy-Item android\app\build\outputs\apk\release\app-release.apk dist\crafthost-0.4.8-android.apk
```

Check the APK package version (aapt from the installed build-tools):

```powershell
$aapt = (Get-ChildItem "$env:ANDROID_HOME\build-tools" -Directory | Sort-Object Name -Descending | Select-Object -First 1).FullName + "\aapt.exe"
& $aapt dump badging dist\crafthost-0.4.8-android.apk | Select-String "package:"
# expect: versionCode='400890' versionName='0.4.8'
```

### 3. Linux packages from the green CI run (Git Bash, repo root)

Wait for the `Linux` workflow run on the **release commit** (`Release 0.4.8`),
then download its artifact and copy the three packages into `dist/`:

```bash
gh run list --workflow linux.yml --limit 3
gh run watch <run-id> --exit-status
gh run download <run-id> -n crafthost-linux-packages -D dist-linux
find dist-linux -maxdepth 1 -type f \( -name '*.deb' -o -name '*.rpm' -o -name '*.AppImage' \) -exec cp {} dist/ \;
ls -l dist/*0.4.8*
```

If the workflow run has not finished yet, wait for it; do not use packages from
an older run or from a beta commit.

### 4. Check all five assets

```bash
ls -l dist/crafthost-0.4.8-windows-x64.exe \
      dist/Crafthost-0.4.8-x86_64.AppImage \
      dist/crafthost_0.4.8_amd64.deb \
      dist/crafthost-0.4.8-1.x86_64.rpm \
      dist/crafthost-0.4.8-android.apk
sha256sum dist/crafthost-0.4.8-windows-x64.exe dist/Crafthost-0.4.8-x86_64.AppImage \
          dist/crafthost_0.4.8_amd64.deb dist/crafthost-0.4.8-1.x86_64.rpm \
          dist/crafthost-0.4.8-android.apk
```

Quick package metadata checks (stable metadata, no beta suffix):

```bash
dpkg-deb --info dist/crafthost_0.4.8_amd64.deb | grep Version
rpm -qip dist/crafthost-0.4.8-1.x86_64.rpm | grep -E "Version|Release"
# .deb: Version: 0.4.8
# .rpm: Version: 0.4.8, Release: 1
```

Note the three Linux sizes and SHA-256 hashes for step 6.

### 5. Create the GitHub release (stable, not a pre-release)

```bash
gh release create v0.4.8 \
  --latest \
  --title "Crafthost 0.4.8" \
  --notes-file dist/release-notes-0.4.8.md \
  dist/crafthost-0.4.8-windows-x64.exe \
  dist/Crafthost-0.4.8-x86_64.AppImage \
  dist/crafthost_0.4.8_amd64.deb \
  dist/crafthost-0.4.8-1.x86_64.rpm \
  dist/crafthost-0.4.8-android.apk
gh release view v0.4.8 --json isPrerelease,isLatest,assets,url,publishedAt
```

### 6. Website: add 0.4.8 as the first `RELEASE_SNAPSHOT` entry

The site worker is already prepared: `UPDATE_MANIFEST`, the Linux/Android
download routes and the roadmap read from the first snapshot entry. Only one
entry has to be added at the top of `RELEASE_SNAPSHOT` in
`crafthost-site/worker/index.js` (above the 0.4.7 entry), then test and deploy:

```js
  snapshotRelease({
    version: '0.4.8',
    build: 0,
    label: '0.4.8',
    tag: 'v0.4.8',
    published_at: '<publishedAt from gh release view, e.g. 2026-12-27T22:22:00Z>',
    size: <size of crafthost-0.4.8-windows-x64.exe>,
    sha256: '<sha256 of crafthost-0.4.8-windows-x64.exe>',
    notes: '<same text as RELEASE-0.4.8.md with \n escapes, or read from docs/changelog.md>',
    linux: {
      appimage: {
        download_url: 'https://github.com/Valekuriel/crafthost/releases/download/v0.4.8/Crafthost-0.4.8-x86_64.AppImage',
        sha256: '<sha256>',
        size: <bytes>,
      },
      deb: {
        download_url: 'https://github.com/Valekuriel/crafthost/releases/download/v0.4.8/crafthost_0.4.8_amd64.deb',
        sha256: '<sha256>',
        size: <bytes>,
      },
      rpm: {
        download_url: 'https://github.com/Valekuriel/crafthost/releases/download/v0.4.8/crafthost-0.4.8-1.x86_64.rpm',
        sha256: '<sha256>',
        size: <bytes>,
      },
    },
    android: {
      apk: {
        download_url: 'https://github.com/Valekuriel/crafthost/releases/download/v0.4.8/crafthost-0.4.8-android.apk',
        sha256: '<sha256>',
        size: <bytes>,
      },
    },
  }),
```

Copy the shape of the `0.4.7` entry (the first entry in `RELEASE_SNAPSHOT`).
Keep `ROADMAP_NEXT_RELEASE` as prepared (version `0.4.8`): with the
snapshot at 0.4.8 the roadmap moves the 0.4.8 items to shipped automatically
and the release list shows 0.4.8 on top. Then:

```bash
cd crafthost-site
bun test
git add worker/index.js
git commit -m "Add 0.4.8 stable release"
git push origin master
# deploy the site with the usual site deploy tool (manifest.json)
```

If 0.4.8 cannot be published at 23:20, do not touch the snapshot: the deployed
site stays on 0.4.7 with 0.4.8 as planned next release.

### 7. Final checks

- Release page shows tag `v0.4.8`, **not** Pre-release, Latest release, and
  exactly the five assets with the names above.
- Stable `/updates.json` serves `version 0.4.8`, `build 0`, channel `stable`,
  with Windows, Linux and Android entries and the hashes from step 4.
- `/updates.json?channel=beta` serves 0.4.8 with channel `beta` (no newer beta
  exists); `/api/releases` lists 0.4.8 first; `/api/roadmap` shows 0.4.8 shipped.
- Android versionCode on the release APK is `400890`.
- Beta channel testers upgrade from 0.4.8-beta.2 to 0.4.8 and stay on Beta.
- Site download routes `/download/windows-x64`, `/download/linux-deb`,
  `/download/linux-rpm`, `/download/linux-appimage`, `/download/android-apk`
  hand out the 0.4.8 files.
