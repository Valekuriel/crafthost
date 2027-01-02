# Release 0.5.1 (Stable) — preparation and commands for 23:20

Do not run these steps before 23:20. This file is only the plan and the copy-paste
commands for the release window. Version `0.5.1` is prepared in `Cargo.toml`,
`Cargo.lock`, `docs/changelog.md`, `RELEASE-0.5.1.md`, `dist/release-notes-0.5.1.md`
and `src/changelog.rs`; nothing has been built for release, tagged or published
yet.

- Version: `0.5.1` (`Cargo.toml`, workspace version; the app reads it at build time)
- Android: `versionName 0.5.1`, `versionCode 500190` (Gradle derives both from
  `Cargo.toml`: base 5001 × 100 + stable rank 90 + build counter 0)
- GitHub release: tag `v0.5.1`, title `Crafthost 0.5.1`, normal stable release
  (no `--prerelease`); it becomes Latest.
- Release notes: `RELEASE-0.5.1.md` and `dist/release-notes-0.5.1.md` are already
  written and identical; keep them below 16 KiB (the updater limit).
- Website: `crafthost-site/worker/index.js` still has `0.5.0` first in
  `RELEASE_SNAPSHOT` until the 0.5.1 asset sizes, hashes and date exist. Add the
  0.5.1 snapshot from the real values at release time and move it to the top;
  `ROADMAP_NEXT_RELEASE` is unversioned with the planned self-hosting items, so
  0.5.1 moves to "Here now" automatically and the planned work stays marked as
  not released. Do not deploy the site before the GitHub release exists.

## Assets (5 files, exact names)

    crafthost-0.5.1-windows-x64.exe
    Crafthost-0.5.1-x86_64.AppImage
    crafthost_0.5.1_amd64.deb
    crafthost-0.5.1-1.x86_64.rpm
    crafthost-0.5.1-android.apk

## Before the build (any time before 23:20)

- Working tree clean on `main`; the version bump and polish commits are pushed.
- `Cargo.toml` and `Cargo.lock` are on `0.5.1`, and `docs/changelog.md` names
  `0.5.1` on top.
- `RELEASE-0.5.1.md` and `dist/release-notes-0.5.1.md` are identical and under
  16 KiB.
- `src/changelog.rs` holds the 0.5.1 in-app notes, and
  `cargo test --lib changelog` passes.
- `crafthost-site` tests pass (`bun test`); the site is **not** deployed with the
  new snapshot yet.
- No release build, tag or release before 23:20; only debug/test builds were used
  for testing.

## 23:20 — build and publish

### 0. Release notes and version check (repo root, before the build)

```bash
wc -c RELEASE-0.5.1.md dist/release-notes-0.5.1.md   # both below 16384
cmp RELEASE-0.5.1.md dist/release-notes-0.5.1.md      # must be identical
grep -n '^version' Cargo.toml | head -2               # -> version = "0.5.1"
grep -n '^## 0\.5\.1' docs/changelog.md
```

### 1. Windows executable (Git Bash, repo root)

```bash
cargo build --release
./target/release/crafthost.exe --version              # must print 0.5.1
cp target/release/crafthost.exe dist/crafthost-0.5.1-windows-x64.exe
```

### 2. Android APK (PowerShell, repo root; follows `android/README.md`)

Use the same NDK, JDK and Gradle commands as in `docs/release-0.5.0.md`, with
`crafthost-0.5.1-android.apk` as the output name. Check the APK metadata:

```powershell
$aapt = (Get-ChildItem "$env:ANDROID_HOME\build-tools" -Directory | Sort-Object Name -Descending | Select-Object -First 1).FullName + "\aapt.exe"
& $aapt dump badging dist\crafthost-0.5.1-android.apk | Select-String "package:"
# expect: versionCode='500190' versionName='0.5.1'
```

### 3. Linux packages from the green CI run (Git Bash, repo root)

Wait for the `Linux` workflow run on the **release commit**, then download its
artifact and copy the three packages into `dist/`:

```bash
gh run list --workflow linux.yml --limit 3
gh run watch <run-id> --exit-status
gh run download <run-id> -n crafthost-linux-packages -D dist-linux
find dist-linux -maxdepth 1 -type f \( -name '*.deb' -o -name '*.rpm' -o -name '*.AppImage' \) -exec cp {} dist/ \;
ls -l dist/*0.5.1*
```

Do not use packages from an older run or commit.

### 4. Check all five assets

```bash
ls -l dist/crafthost-0.5.1-windows-x64.exe \
      dist/Crafthost-0.5.1-x86_64.AppImage \
      dist/crafthost_0.5.1_amd64.deb \
      dist/crafthost-0.5.1-1.x86_64.rpm \
      dist/crafthost-0.5.1-android.apk
sha256sum dist/crafthost-0.5.1-windows-x64.exe dist/Crafthost-0.5.1-x86_64.AppImage \
          dist/crafthost_0.5.1_amd64.deb dist/crafthost-0.5.1-1.x86_64.rpm \
          dist/crafthost-0.5.1-android.apk
dpkg-deb --info dist/crafthost_0.5.1_amd64.deb | grep Version
rpm -qip dist/crafthost-0.5.1-1.x86_64.rpm | grep -E "Version|Release"
# .deb: Version: 0.5.1
# .rpm: Version: 0.5.1, Release: 1
```

Note the three Linux sizes and SHA-256 hashes for step 6.

### 5. Create the GitHub release (stable, Latest)

```bash
gh release create v0.5.1 \
  --title "Crafthost 0.5.1" \
  --notes-file dist/release-notes-0.5.1.md \
  dist/crafthost-0.5.1-windows-x64.exe \
  dist/Crafthost-0.5.1-x86_64.AppImage \
  dist/crafthost_0.5.1_amd64.deb \
  dist/crafthost-0.5.1-1.x86_64.rpm \
  dist/crafthost-0.5.1-android.apk
gh release view v0.5.1 --json isPrerelease,isLatest,assets,url,publishedAt
```

### 6. Website: add the 0.5.1 snapshot and deploy

Add a `snapshotRelease({ version: '0.5.1', ... })` entry with the real values
from step 4 and the `publishedAt` from `gh release view` at the top of
`RELEASE_SNAPSHOT`. Do not invent numbers. Then:

```bash
cd crafthost-site
bun test
git add worker/index.js
git commit -m "Add 0.5.1 stable release"
# deploy the site with the usual site deploy tool (manifest.json)
```

If 0.5.1 cannot be published at 23:20, do not touch the snapshot: the deployed
site stays on 0.5.0.

### 7. Final checks

- Release page shows tag `v0.5.1`, stable, Latest, and exactly the five assets
  with the names above.
- `/updates.json` serves `version 0.5.1`, `prerelease false`;
  `/updates.json?channel=beta` still serves `0.5.1-beta.2` or the next beta.
-   `/api/releases` lists 0.5.1 first; `/api/roadmap` shows 0.5.1 as current and
  the unversioned planned self-hosting items under next.
- Android versionCode on the release APK is `500190`.
- Feature flag `/api/features?channel=stable` still includes
  `player_peaks_history`.
