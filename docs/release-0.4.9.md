# Release 0.4.9 — preparation and commands for 23:20

Do not run these steps before 23:20. This file is only the plan and the copy-paste
commands for the release window. Until 23:20 the repo stays on `0.4.8`
(versionCode 400890); nothing here is built or published yet.

- Version: `0.4.9` (`Cargo.toml`, workspace version; the app reads it at build time)
- Android: `versionName 0.4.9`, `versionCode 400990` (Gradle derives both from
  `Cargo.toml`: base 4009 × 100 + stable rank 90 + build counter 0)
- GitHub release: tag `v0.4.9`, title `Crafthost 0.4.9`, **normal release**
  (no `--prerelease`), latest stable release
- Release notes: `RELEASE-0.4.9.md` (also copied to
  `dist/release-notes-0.4.9.md` for `gh release create`). Must stay below
  16 KiB, the limit the updater reads.
- Website: `crafthost-site/worker/index.js` currently has a `0.4.8` entry first
  in `RELEASE_SNAPSHOT` and `ROADMAP_NEXT_RELEASE.version` is still `0.4.8`.
  One new first `RELEASE_SNAPSHOT` entry for `0.4.9` updates the release list,
  `/updates.json` (Windows, Linux, Android), the Linux/Android download routes
  and `SITE_VERSION`; the roadmap block must be switched to `0.4.9` separately.
- `docs/changelog.md` has the German `## Unreleased (0.4.9)` section. Keep the
  existing older sections as they are.

## Assets (5 files, exact names)

    crafthost-0.4.9-windows-x64.exe
    Crafthost-0.4.9-x86_64.AppImage
    crafthost_0.4.9_amd64.deb
    crafthost-0.4.9-1.x86_64.rpm
    crafthost-0.4.9-android.apk

## Before the build (any time before 23:20)

- Working tree clean on `main`; the preparation commits are pushed.
- `docs/changelog.md` has the `0.4.9` section and the top intro names 0.4.9.
- `RELEASE-0.4.9.md` is ready and under 16 KiB.
- `src/changelog.rs` holds the 0.4.9 in-app notes (not the 0.4.8 notes), and
  `cargo test --lib changelog` passes.
- `crafthost-site` tests pass (`bun test`); the site is **not** deployed yet.
- No build, tag or release before 23:20; `target/` is untouched until then.

## 23:20 — build and publish

### 0. Version bump and changelog (repo root, before the build)

```bash
# 1. Changelog: move Unreleased to 0.4.9 and update line 3 of docs/changelog.md
#    from "Release notes for Crafthost 0.4.8..." to
#    "Release notes for Crafthost 0.4.9, the stable release, followed by earlier releases."
#    Change "## Unreleased (0.4.9)" to "## 0.4.9".
#    (Both edits are small; do them with an editor or perl -0pi -e.)
perl -0pi -e 's/^## Unreleased \(0\.4\.9\)$/## 0.4.9/m; s/Release notes for Crafthost 0\.4\.8, the stable release, followed by the beta builds and older release history\./Release notes for Crafthost 0.4.9, the stable release, followed by earlier releases./' docs/changelog.md
grep -n '^## 0\.4\.9\|^Release notes for' docs/changelog.md

# 2. Release notes file from the 0.4.9 section (German, same text as changelog)
awk '/^## 0\.4\.9$/{f=1;next} /^## /{if(f) exit} f' docs/changelog.md > /tmp/notes-0.4.9.md
{
  printf '# Crafthost 0.4.9\n\nCrafthost 0.4.9 ist ein normales Update für Windows, Linux und Android. Die App zeigt Version 0.4.9 und der Android-versionCode ist 400990.\n\n'
  cat /tmp/notes-0.4.9.md
} > RELEASE-0.4.9.md
wc -c RELEASE-0.4.9.md          # must be below 16384
mkdir -p dist
cp RELEASE-0.4.9.md dist/release-notes-0.4.9.md

# 3. Version bump
sed -i 's/^version = "0\.4\.8"/version = "0.4.9"/' Cargo.toml
grep -n '^version' Cargo.toml | head -2          # -> version = "0.4.9"
```

Also do these two edits before committing the release:

1. `src/changelog.rs`: replace the `RELEASES` `items` list (currently the short
   0.4.8 list) with short English 0.4.9 notes matching the German changelog:
   notifications (bell, 100 entries, 24 h duplicate rule, crash/restart/task/
   backup/node events), shared notification settings with prepared Discord and
   e-mail fields, automatic crash restart from the web panel alone, crash
   explanation in the web panel overview, software update notice for Vanilla
   and Paper (also remote nodes, Pro mode skipped), one-click Paper build
   update with safety backup, move a stopped server to another node, typed node
   name kept as label + Android node docs, web panel schedule hint, header toast
   beside the bell + collision-safe panel saves, and the separate Appearance
   button in the web panel. Update the expected strings in
   `the_release_list_names_every_change_in_this_release` in the same file and
   run `cargo test --lib changelog`.
2. `docs/changelog.md`: the top intro must say 0.4.9 (see command above), and
   no stale `Unreleased (0.4.9)` header may remain.

Then update `Cargo.lock` and commit the bump together with the release files and
push before waiting for Linux CI:

```bash
cargo check                               # updates Cargo.lock to 0.4.9
git add Cargo.toml Cargo.lock docs/changelog.md RELEASE-0.4.9.md src/changelog.rs
git commit -m "Release 0.4.9"
git push origin main
```

### 1. Windows executable (Git Bash, repo root)

```bash
cargo build --release
./target/release/crafthost.exe --version          # must print 0.4.9 (no beta suffix)
cp target/release/crafthost.exe dist/crafthost-0.4.9-windows-x64.exe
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
Copy-Item android\app\build\outputs\apk\release\app-release.apk dist\crafthost-0.4.9-android.apk
```

Check the APK package version (aapt from the installed build-tools):

```powershell
$aapt = (Get-ChildItem "$env:ANDROID_HOME\build-tools" -Directory | Sort-Object Name -Descending | Select-Object -First 1).FullName + "\aapt.exe"
& $aapt dump badging dist\crafthost-0.4.9-android.apk | Select-String "package:"
# expect: versionCode='400990' versionName='0.4.9'
```

### 3. Linux packages from the green CI run (Git Bash, repo root)

Wait for the `Linux` workflow run on the **release commit** (`Release 0.4.9`),
then download its artifact and copy the three packages into `dist/`:

```bash
gh run list --workflow linux.yml --limit 3
gh run watch <run-id> --exit-status
gh run download <run-id> -n crafthost-linux-packages -D dist-linux
find dist-linux -maxdepth 1 -type f \( -name '*.deb' -o -name '*.rpm' -o -name '*.AppImage' \) -exec cp {} dist/ \;
ls -l dist/*0.4.9*
```

If the workflow run has not finished yet, wait for it; do not use packages from
an older run or from a beta commit. The workflow includes the real LAN node
test on Linux.

### 4. Check all five assets

```bash
ls -l dist/crafthost-0.4.9-windows-x64.exe \
      dist/Crafthost-0.4.9-x86_64.AppImage \
      dist/crafthost_0.4.9_amd64.deb \
      dist/crafthost-0.4.9-1.x86_64.rpm \
      dist/crafthost-0.4.9-android.apk
sha256sum dist/crafthost-0.4.9-windows-x64.exe dist/Crafthost-0.4.9-x86_64.AppImage \
          dist/crafthost_0.4.9_amd64.deb dist/crafthost-0.4.9-1.x86_64.rpm \
          dist/crafthost-0.4.9-android.apk
```

Quick package metadata checks (stable metadata, no beta suffix):

```bash
dpkg-deb --info dist/crafthost_0.4.9_amd64.deb | grep Version
rpm -qip dist/crafthost-0.4.9-1.x86_64.rpm | grep -E "Version|Release"
# .deb: Version: 0.4.9
# .rpm: Version: 0.4.9, Release: 1
```

Note the three Linux sizes and SHA-256 hashes for step 6.

### 5. Create the GitHub release (stable, not a pre-release)

```bash
gh release create v0.4.9 \
  --latest \
  --title "Crafthost 0.4.9" \
  --notes-file dist/release-notes-0.4.9.md \
  dist/crafthost-0.4.9-windows-x64.exe \
  dist/Crafthost-0.4.9-x86_64.AppImage \
  dist/crafthost_0.4.9_amd64.deb \
  dist/crafthost-0.4.9-1.x86_64.rpm \
  dist/crafthost-0.4.9-android.apk
gh release view v0.4.9 --json isPrerelease,isLatest,assets,url,publishedAt
```

### 6. Website: add 0.4.9 as first `RELEASE_SNAPSHOT` and move the roadmap

In `crafthost-site/worker/index.js`:

1. Add one new `snapshotRelease({...})` entry at the top of `RELEASE_SNAPSHOT`,
   above the existing `0.4.8` entry, using the values from step 4:

```js
  snapshotRelease({
    version: '0.4.9',
    build: 0,
    label: '0.4.9',
    tag: 'v0.4.9',
    published_at: '<publishedAt from gh release view, e.g. 2026-12-28T22:20:00Z>',
    size: <size of crafthost-0.4.9-windows-x64.exe>,
    sha256: '<sha256 of crafthost-0.4.9-windows-x64.exe>',
    notes: '<same text as RELEASE-0.4.9.md with \n escapes>',
    linux: {
      appimage: {
        download_url: 'https://github.com/Valekuriel/crafthost/releases/download/v0.4.9/Crafthost-0.4.9-x86_64.AppImage',
        sha256: '<sha256>',
        size: <bytes>,
      },
      deb: {
        download_url: 'https://github.com/Valekuriel/crafthost/releases/download/v0.4.9/crafthost_0.4.9_amd64.deb',
        sha256: '<sha256>',
        size: <bytes>,
      },
      rpm: {
        download_url: 'https://github.com/Valekuriel/crafthost/releases/download/v0.4.9/crafthost-0.4.9-1.x86_64.rpm',
        sha256: '<sha256>',
        size: <bytes>,
      },
    },
    android: {
      apk: {
        download_url: 'https://github.com/Valekuriel/crafthost/releases/download/v0.4.9/crafthost-0.4.9-android.apk',
        sha256: '<sha256>',
        size: <bytes>,
      },
    },
  }),
```

2. Replace `ROADMAP_NEXT_RELEASE` with the 0.4.9 plan, so the roadmap page does
   not show the already shipped 0.4.8 plan again:

```js
const ROADMAP_NEXT_RELEASE = {
  version: '0.4.9',
  planned_date: '2026-12-28',
  title: 'Notifications, server update notices and moving servers between nodes',
  beta_version: '0.4.9-beta.1',
  items: [
    {
      title: 'In-app notifications',
      text: 'A Notifications button in the desktop app and the web panel opens one shared list of recent events: server crashes, automatic restarts, failed tasks, automatic backups and nodes going online or offline. The newest 100 entries are kept and the same event is not repeated within 24 hours. Discord webhook and e-mail fields are prepared and send nothing yet.',
    },
    {
      title: 'Server software updates',
      text: 'Vanilla and Paper servers get a notice when a newer Minecraft release or Paper build exists, in the desktop Dashboard, the web panel Overview and as a notification. Remote servers are checked through their node. Choosing the same Paper version again installs the latest build with a safety backup and keeps plugins and worlds.',
    },
    {
      title: 'Move a server to another node',
      text: 'A stopped server can be moved from the desktop Settings > Node card or the web panel Settings > Node section. Crafthost copies every file except session.lock into a new or empty folder, picks Java on the target node, keeps backups and the old folder on the old node and records the move in the audit log.',
    },
    {
      title: 'Web panel crash restart and schedules',
      text: 'A crashed server with automatic restart enabled restarts once even when only the web panel runs, with crash and restart notifications. The web panel Overview explains a crash in plain language, and the schedule hint says that the web panel runs due backups, tasks and crash restarts while it is open.',
    },
    {
      title: 'Web panel appearance and fixes',
      text: 'An Appearance button in the top bar opens the theme choice directly. Header toasts stay visible beside the notification bell, panel saves are collision-safe, manual node enrollment keeps the typed name and a real LAN node test runs in Linux CI.',
    },
  ],
};
```

Then test, commit and push the site; deploy the site only after the GitHub
release is published:

```bash
cd crafthost-site
bun test
git add worker/index.js
git commit -m "Add 0.4.9 stable release"
git push origin master
# deploy the site with the usual site deploy tool (manifest.json)
```

If 0.4.9 cannot be published at 23:20, do not touch the snapshot or roadmap:
the deployed site stays on 0.4.8.

### 7. Final checks

- Release page shows tag `v0.4.9`, **not** Pre-release, Latest release, and
  exactly the five assets with the names above.
- Stable `/updates.json` serves `version 0.4.9`, `build 0`, channel `stable`,
  with Windows, Linux and Android entries and the hashes from step 4.
- `/updates.json?channel=beta` serves 0.4.9 with channel `beta` (no newer beta
  exists); `/api/releases` lists 0.4.9 first; `/api/roadmap` shows 0.4.9 as
  planned next and 0.4.8 as shipped.
- Android versionCode on the release APK is `400990`.
- Beta channel testers upgrade from an existing build to 0.4.9 and stay on Beta.
- Site download routes `/download/windows-x64`, `/download/linux-deb`,
  `/download/linux-rpm`, `/download/linux-appimage`, `/download/android-apk`
  hand out the 0.4.9 files.
- Optional quick smoke on Windows: start `crafthost.exe --version` (prints
  `Crafthost 0.4.9`) and open the web panel in a fresh data folder; the top bar
  shows `0.4.9` and the Appearance button opens the theme choice.
