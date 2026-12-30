# Release 0.5.0 — preparation and commands for 23:20

Do not run these steps before 23:20. This file is only the plan and the copy-paste
commands for the release window. Until 23:20 the repo stays on `0.4.8`
(versionCode 400890); nothing here is built or published yet.

- Version: `0.5.0` (`Cargo.toml`, workspace version; the app reads it at build time)
- Android: `versionName 0.5.0`, `versionCode 500090` (Gradle derives both from
  `Cargo.toml`: base 5000 × 100 + stable rank 90 + build counter 0)
- GitHub release: tag `v0.5.0`, title `Crafthost 0.5.0`, **normal release**
  (no `--prerelease`), latest stable release
- Release notes: `RELEASE-0.5.0.md` is already written and under 16 KiB (the
  limit the updater reads). Copy it to `dist/release-notes-0.5.0.md` at release
  time. It includes the changes planned for 0.4.9, which was never published.
- Website: `crafthost-site/worker/index.js` still has `0.4.8` first in
  `RELEASE_SNAPSHOT` (the released site stays on 0.4.8), while
  `ROADMAP_NEXT_RELEASE` is already prepared for `0.5.0` in the repo. One new
  first `RELEASE_SNAPSHOT` entry for `0.5.0` updates the release list,
  `/updates.json` (Windows, Linux, Android), the Linux/Android download routes
  and `SITE_VERSION`. Do not deploy the site before the GitHub release exists.
- `docs/changelog.md` has the German `## Unreleased (0.5.0)` section with the
  0.5.0 changes and a `### Aus dem geplanten 0.4.9` subsection (all changes
  since 0.4.8). Do not keep an `Unreleased (0.4.9)` header.

## Assets (5 files, exact names)

    crafthost-0.5.0-windows-x64.exe
    Crafthost-0.5.0-x86_64.AppImage
    crafthost_0.5.0_amd64.deb
    crafthost-0.5.0-1.x86_64.rpm
    crafthost-0.5.0-android.apk

## Before the build (any time before 23:20)

- Working tree clean on `main`; the preparation commits are pushed.
- `docs/changelog.md` has the 0.5.0 section and the top intro still names 0.4.8
  until the release bump.
- `RELEASE-0.5.0.md` is ready and under 16 KiB.
- `src/changelog.rs` holds the 0.5.0 in-app notes, and
  `cargo test --lib changelog` passes.
- `crafthost-site` tests pass (`bun test`); the site is **not** deployed yet.
- No build, tag or release before 23:20; `target/` is untouched until then.

## 23:20 — build and publish

### 0. Version bump and changelog (repo root, before the build)

```bash
# Changelog: move Unreleased to 0.5.0 and update line 3 of docs/changelog.md.
perl -0pi -e 's/^## Unreleased \(0\.5\.0\)$/## 0.5.0/m; s/Release notes for Crafthost 0\.4\.8, the stable release, followed by the beta builds and older release history\./Release notes for Crafthost 0.5.0, the stable release, followed by earlier releases./' docs/changelog.md
grep -n '^## 0\.5\.0\|^Release notes for' docs/changelog.md

# Release notes are already written; just copy them for gh release create.
wc -c RELEASE-0.5.0.md          # must be below 16384
mkdir -p dist
cp RELEASE-0.5.0.md dist/release-notes-0.5.0.md

# Version bump.
sed -i 's/^version = "0\.4\.8"/version = "0.5.0"/' Cargo.toml
grep -n '^version' Cargo.toml | head -2          # -> version = "0.5.0"
```

Then run `cargo check` to update `Cargo.lock`, commit the bump with the release
files and push before waiting for Linux CI:

```bash
cargo check
git add Cargo.toml Cargo.lock docs/changelog.md RELEASE-0.5.0.md src/changelog.rs
git commit -m "Release 0.5.0"
git push origin main
```

### 1. Windows executable (Git Bash, repo root)

```bash
cargo build --release
./target/release/crafthost.exe --version          # must print 0.5.0
cp target/release/crafthost.exe dist/crafthost-0.5.0-windows-x64.exe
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
Copy-Item android\app\build\outputs\apk\release\app-release.apk dist\crafthost-0.5.0-android.apk
```

Check the APK package version (aapt from the installed build-tools):

```powershell
$aapt = (Get-ChildItem "$env:ANDROID_HOME\build-tools" -Directory | Sort-Object Name -Descending | Select-Object -First 1).FullName + "\aapt.exe"
& $aapt dump badging dist\crafthost-0.5.0-android.apk | Select-String "package:"
# expect: versionCode='500090' versionName='0.5.0'
```

### 3. Linux packages from the green CI run (Git Bash, repo root)

Wait for the `Linux` workflow run on the **release commit** (`Release 0.5.0`),
then download its artifact and copy the three packages into `dist/`:

```bash
gh run list --workflow linux.yml --limit 3
gh run watch <run-id> --exit-status
gh run download <run-id> -n crafthost-linux-packages -D dist-linux
find dist-linux -maxdepth 1 -type f \( -name '*.deb' -o -name '*.rpm' -o -name '*.AppImage' \) -exec cp {} dist/ \;
ls -l dist/*0.5.0*
```

If the workflow run has not finished yet, wait for it; do not use packages from
an older run or from an earlier commit. The workflow includes the real LAN node
test on Linux.

### 4. Check all five assets

```bash
ls -l dist/crafthost-0.5.0-windows-x64.exe \
      dist/Crafthost-0.5.0-x86_64.AppImage \
      dist/crafthost_0.5.0_amd64.deb \
      dist/crafthost-0.5.0-1.x86_64.rpm \
      dist/crafthost-0.5.0-android.apk
sha256sum dist/crafthost-0.5.0-windows-x64.exe dist/Crafthost-0.5.0-x86_64.AppImage \
          dist/crafthost_0.5.0_amd64.deb dist/crafthost-0.5.0-1.x86_64.rpm \
          dist/crafthost-0.5.0-android.apk
```

Quick package metadata checks (stable metadata, no beta suffix):

```bash
dpkg-deb --info dist/crafthost_0.5.0_amd64.deb | grep Version
rpm -qip dist/crafthost-0.5.0-1.x86_64.rpm | grep -E "Version|Release"
# .deb: Version: 0.5.0
# .rpm: Version: 0.5.0, Release: 1
```

Note the three Linux sizes and SHA-256 hashes for step 6.

### 5. Create the GitHub release (stable, not a pre-release)

```bash
gh release create v0.5.0 \
  --latest \
  --title "Crafthost 0.5.0" \
  --notes-file dist/release-notes-0.5.0.md \
  dist/crafthost-0.5.0-windows-x64.exe \
  dist/Crafthost-0.5.0-x86_64.AppImage \
  dist/crafthost_0.5.0_amd64.deb \
  dist/crafthost-0.5.0-1.x86_64.rpm \
  dist/crafthost-0.5.0-android.apk
gh release view v0.5.0 --json isPrerelease,isLatest,assets,url,publishedAt
```

### 6. Website: add 0.5.0 as first `RELEASE_SNAPSHOT` and deploy

`ROADMAP_NEXT_RELEASE` is already prepared for 0.5.0 in the repo. Add one new
`snapshotRelease({...})` entry at the top of `RELEASE_SNAPSHOT`, above the
existing `0.4.8` entry, using the values from step 4:

```js
  snapshotRelease({
    version: '0.5.0',
    build: 0,
    label: '0.5.0',
    tag: 'v0.5.0',
    published_at: '<publishedAt from gh release view, e.g. 2026-12-30T22:20:00Z>',
    size: <size of crafthost-0.5.0-windows-x64.exe>,
    sha256: '<sha256 of crafthost-0.5.0-windows-x64.exe>',
    notes: '<same text as RELEASE-0.5.0.md with \n escapes>',
    linux: {
      appimage: {
        download_url: 'https://github.com/Valekuriel/crafthost/releases/download/v0.5.0/Crafthost-0.5.0-x86_64.AppImage',
        sha256: '<sha256>',
        size: <bytes>,
      },
      deb: {
        download_url: 'https://github.com/Valekuriel/crafthost/releases/download/v0.5.0/crafthost_0.5.0_amd64.deb',
        sha256: '<sha256>',
        size: <bytes>,
      },
      rpm: {
        download_url: 'https://github.com/Valekuriel/crafthost/releases/download/v0.5.0/crafthost-0.5.0-1.x86_64.rpm',
        sha256: '<sha256>',
        size: <bytes>,
      },
    },
    android: {
      apk: {
        download_url: 'https://github.com/Valekuriel/crafthost/releases/download/v0.5.0/crafthost-0.5.0-android.apk',
        sha256: '<sha256>',
        size: <bytes>,
      },
    },
  }),
```

Then test, commit and push the site; deploy the site only after the GitHub
release is published:

```bash
cd crafthost-site
bun test
git add worker/index.js tests/beta.test.mjs
git commit -m "Add 0.5.0 stable release"
git push origin master
# deploy the site with the usual site deploy tool (manifest.json)
```

If 0.5.0 cannot be published at 23:20, do not touch the snapshot: the deployed
site stays on 0.4.8 (the prepared roadmap is only in the repo).

### 7. Final checks

- Release page shows tag `v0.5.0`, **not** Pre-release, Latest release, and
  exactly the five assets with the names above.
- Stable `/updates.json` serves `version 0.5.0`, `build 0`, channel `stable`,
  with Windows, Linux and Android entries and the hashes from step 4.
- `/updates.json?channel=beta` serves 0.5.0 with channel `beta`; `/api/releases`
  lists 0.5.0 first; `0.4.8` is shipped; roadmap shows 0.5.0 as shipped.
- Android versionCode on the release APK is `500090`.
