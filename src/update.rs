//! In-app updates for the Crafthost desktop executable.
//!
//! The release manifest lives on the Crafthost site. It is only a list of
//! versions, packages and hashes: the updater never guesses a download URL and
//! never accepts an unverified build. A downloaded build is staged, checked
//! again, and only then offered for installation.
//!
//! Installed Windows copies and AppImages replace their own file through a
//! helper mode of the new executable. Installed Debian and RPM packages open
//! the verified package in the system installer instead; Crafthost never runs
//! a package manager as root. Portable copies only download the verified file
//! and report its exact path. The running executable is never overwritten with
//! a partial download.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use semver::Version;
use serde::{Deserialize, Serialize};

use crate::{minecraft, model};

/// Public Crafthost site. It serves the counted download routes used for the
/// other systems' links in the app settings.
pub const SITE_URL: &str = "https://crafthost.freebuff.site";
/// Production endpoint. The site chat owns this file and the build it names.
pub const MANIFEST_URL: &str = "https://crafthost.freebuff.site/updates.json";
pub use crate::version::VERSION as CURRENT_VERSION;
/// An update is a desktop executable, not a Java runtime or a server archive.
/// This cap keeps a malicious or broken manifest from filling the disk.
pub const MAX_DOWNLOAD_BYTES: u64 = 64 * 1024 * 1024;
/// The Android APK embeds the native library for every supported ABI and grows
/// with the managed Java helpers, so it is larger than the desktop packages.
/// The beta.2 APK is about 65 MiB; the old shared 64 MiB limit blocked every
/// in-app update to it with "the limit is 64.0 MB".
pub const MAX_ANDROID_DOWNLOAD_BYTES: u64 = 160 * 1024 * 1024;
const MAX_MANIFEST_BYTES: u64 = 16 * 1024;
pub(crate) const HTTP_TIMEOUT: Duration = Duration::from_secs(6);
pub(crate) const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
use crate::version::UPDATER_USER_AGENT as USER_AGENT;
const HELPER_FLAG: &str = "--crafthost-apply-update";
const UPDATED_FLAG: &str = "--crafthost-updated";

/// Exact JSON shape accepted from `MANIFEST_URL`.
///
/// ```json
/// {
///   "version": "9.9.9",
///   "build": 2,
///   "download_url": "https://crafthost.freebuff.site/downloads/Crafthost-9.9.9-windows-x64.exe",
///   "sha256": "64 lowercase or uppercase hex characters",
///   "size": 12345678,
///   "notes": "optional release notes",
///   "linux": {
///     "appimage": { "download_url": "...", "sha256": "...", "size": 1 },
///     "deb": { "download_url": "...", "sha256": "...", "size": 1 },
///     "rpm": { "download_url": "...", "sha256": "...", "size": 1 }
///   }
/// }
/// ```
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct UpdateManifest {
    pub version: String,
    /// Build counter of the same version. A higher number is a newer update
    /// even when `version` is unchanged (for example 0.4.7 build 2 over
    /// 0.4.7 build 1). Missing means 0 for older feeds.
    #[serde(default)]
    pub build: u32,
    /// Windows executable. Kept at the top level so existing feeds and the
    /// Windows updater need no change.
    pub download_url: String,
    pub sha256: String,
    /// Advertised byte size. The downloaded file must match it exactly.
    pub size: u64,
    #[serde(default)]
    pub notes: String,
    /// A mandatory release blocks the normal UI until it is installed. It is
    /// honoured on Windows and Linux; a failed download can be deferred for
    /// the rest of the session.
    #[serde(default)]
    pub mandatory: bool,
    #[serde(default)]
    pub linux: LinuxAssets,
    /// Android APK asset for the native Android app.
    #[serde(default)]
    pub android: AndroidAssets,
}

impl UpdateManifest {
    pub fn asset_for(&self, kind: UpdateKind) -> Result<UpdateAsset, String> {
        let asset = match kind {
            UpdateKind::Windows => Some(UpdateAsset {
                download_url: self.download_url.clone(),
                sha256: self.sha256.clone(),
                size: self.size,
            }),
            UpdateKind::AppImage => self.linux.appimage.clone(),
            UpdateKind::Deb => self.linux.deb.clone(),
            UpdateKind::Rpm => self.linux.rpm.clone(),
            UpdateKind::Apk => self.android.apk.clone(),
        }
        .ok_or_else(|| {
            if kind == UpdateKind::Apk {
                "The update feed has no Android APK for this install.".to_string()
            } else {
                format!(
                    "The update feed has no {} for this Linux install.",
                    kind.package_label()
                )
            }
        })?;
        validate_asset(&asset, kind)?;
        Ok(asset)
    }
}

#[derive(Clone, Debug)]
pub struct UpdateCheck {
    pub manifest: UpdateManifest,
    pub newer: bool,
}

/// How this copy of Crafthost was installed. It decides which package the
/// shared update feed must provide.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum UpdateKind {
    Windows,
    AppImage,
    Deb,
    Rpm,
    Apk,
}

impl UpdateKind {
    pub fn package_label(self) -> &'static str {
        match self {
            Self::Windows => "Windows executable",
            Self::AppImage => "AppImage",
            Self::Deb => "deb package",
            Self::Rpm => "rpm package",
            Self::Apk => "Android APK",
        }
    }

    /// True when Crafthost can replace its own file. Deb and RPM need the
    /// system package manager, so they never use the restart helper.
    pub fn replaces_itself(self) -> bool {
        matches!(self, Self::Windows | Self::AppImage)
    }
}

/// How this copy of Crafthost is installed. Installed copies live in a PATH
/// folder; portable copies sit in a folder the user chose.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallMethod {
    Installed,
    Portable,
}

/// What the updater does with a verified package for this install.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallStrategy {
    /// Replace the running executable and restart it.
    SelfReplace,
    /// Hand the verified package to the system or Android installer.
    SystemInstaller,
    /// Portable copy: keep the downloaded file and mark the update done.
    DownloadOnly,
}

/// One downloadable package in the update feed.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct UpdateAsset {
    pub download_url: String,
    pub sha256: String,
    pub size: u64,
}

/// Linux packages in the same feed as the Windows executable. Old feeds
/// without this object still parse, so the Windows updater does not change.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct LinuxAssets {
    pub appimage: Option<UpdateAsset>,
    pub deb: Option<UpdateAsset>,
    pub rpm: Option<UpdateAsset>,
}

/// Android package in the same update feed. Old feeds without this object keep
/// working on desktop, and an Android build reports a clear missing-package
/// reason until the feed names its APK.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct AndroidAssets {
    pub apk: Option<UpdateAsset>,
}

/// Optional update channel. Stable gets normal releases only; Beta follows
/// GitHub pre-releases and switches to the next stable release automatically
/// once it exists, while the choice stays on Beta for later betas.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    #[default]
    Stable,
    Beta,
}

impl Channel {
    pub fn label(self) -> &'static str {
        match self {
            Self::Stable => "Stable",
            Self::Beta => "Beta",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Beta => "beta",
        }
    }
}

/// Persisted user intent. Kept in its own file so an update preference cannot
/// overwrite server configuration and a skipped build survives restarts.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct Preferences {
    pub skipped_version: String,
    /// Set only after a helper relaunches the new executable successfully.
    pub last_success_version: String,
    /// Version whose verified file a portable copy already downloaded. A
    /// portable copy never replaces itself, so this marks that download done.
    pub portable_done_version: String,
    /// Selected update channel. Older files without this field use Stable.
    pub channel: Channel,
}

pub fn parse_version(raw: &str) -> Result<Version, String> {
    let trimmed = raw.trim();
    let without_v = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed)
        .trim();
    if without_v.is_empty() {
        return Err("version is empty".to_string());
    }
    Version::parse(without_v).map_err(|error| format!("invalid semver {trimmed:?}: {error}"))
}

pub fn current_version() -> &'static str {
    crate::version::VERSION
}

pub fn compare_versions(current: &str, candidate: &str) -> Result<bool, String> {
    let current = parse_version(current)?;
    let candidate = parse_version(candidate)?;
    // SemVer precedence deliberately ignores build metadata; `>` on the crate's
    // Version also orders build metadata, which is not a newer release.
    Ok(candidate.cmp_precedence(&current) == std::cmp::Ordering::Greater)
}

/// True when the feed offers a newer release than the running build. A higher
/// version wins; at the same version a higher build counter is an update.
/// A feed without a build counter (0) never replaces a running counted build.
pub fn compare_release(
    current_version: &str,
    current_build: u32,
    candidate_version: &str,
    candidate_build: u32,
) -> Result<bool, String> {
    let current = parse_version(current_version)?;
    let candidate = parse_version(candidate_version)?;
    match candidate.cmp_precedence(&current) {
        std::cmp::Ordering::Greater => Ok(true),
        std::cmp::Ordering::Less => Ok(false),
        std::cmp::Ordering::Equal => Ok(candidate_build > current_build),
    }
}

fn valid_http_url(url: &str) -> bool {
    let url = url.trim();
    if url.len() > 2048 || url.chars().any(char::is_whitespace) {
        return false;
    }
    if url.starts_with("https://") {
        return url.len() > "https://".len();
    }
    // The headless tests use a loopback HTTP server. Production manifests and
    // downloads must be HTTPS; plain HTTP is never accepted for a remote host.
    url.starts_with("http://127.0.0.1:")
        || url.starts_with("http://localhost:")
        || url.starts_with("http://[::1]:")
}

fn valid_sha256(sha: &str) -> bool {
    sha.len() == 64 && sha.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn asset_download_limit(kind: UpdateKind) -> u64 {
    if kind == UpdateKind::Apk {
        MAX_ANDROID_DOWNLOAD_BYTES
    } else {
        MAX_DOWNLOAD_BYTES
    }
}

fn validate_asset_shape(asset: &UpdateAsset, kind: UpdateKind) -> Result<(), String> {
    if !valid_http_url(&asset.download_url) {
        return Err(format!(
            "The {} download address must use HTTPS.",
            kind.package_label()
        ));
    }
    if !valid_sha256(&asset.sha256) {
        return Err(format!(
            "The update feed has no valid SHA-256 for the {}.",
            kind.package_label()
        ));
    }
    if asset.size == 0 {
        return Err(format!(
            "The update feed advertises an empty {}.",
            kind.package_label()
        ));
    }
    Ok(())
}

fn validate_asset(asset: &UpdateAsset, kind: UpdateKind) -> Result<(), String> {
    validate_asset_shape(asset, kind)?;
    let limit = asset_download_limit(kind);
    if asset.size > limit {
        if kind == UpdateKind::Apk {
            return Err(format!(
                "The Android APK is {}; Crafthost accepts Android APKs up to {} for in-app updates. Download the APK from the Crafthost site and install it by hand.",
                minecraft::human_bytes(asset.size),
                minecraft::human_bytes(limit)
            ));
        }
        return Err(format!(
            "The {} is {}; the limit is {}.",
            kind.package_label(),
            minecraft::human_bytes(asset.size),
            minecraft::human_bytes(limit)
        ));
    }
    Ok(())
}

/// Dialog text for an Android update, including the APK size and the Android
/// download limit, so a large package is not a surprise before the download.
pub fn android_update_message(version: &str, apk_size: u64, ready: bool) -> String {
    let size = minecraft::human_bytes(apk_size);
    let limit = minecraft::human_bytes(MAX_ANDROID_DOWNLOAD_BYTES);
    if ready {
        format!(
            "Version {version} is downloaded and SHA-256 verified. The {size} Android APK is ready; Android is installing it or will ask for one confirmation."
        )
    } else {
        format!(
            "Version {version} is available from the Crafthost site. The Android APK is {size}. Crafthost downloads it (Android limit {limit}), checks its SHA-256, then hands it to Android's package installer."
        )
    }
}

/// Checks the feed shape and the size limit for the package this install
/// would use. An oversized or malformed package for another platform must not
/// block updates for this platform; that platform gets its own clear error
/// when it selects its package.
pub fn validate_manifest(manifest: &UpdateManifest) -> Result<(), String> {
    validate_manifest_for_kind(manifest, current_kind())
}

fn validate_manifest_for_kind(
    manifest: &UpdateManifest,
    kind: Option<UpdateKind>,
) -> Result<(), String> {
    parse_version(&manifest.version)?;
    if manifest.version.len() > 80 {
        return Err("version in the update manifest is too long".to_string());
    }
    let windows = UpdateAsset {
        download_url: manifest.download_url.clone(),
        sha256: manifest.sha256.clone(),
        size: manifest.size,
    };
    validate_asset_shape(&windows, UpdateKind::Windows)?;
    for (asset_kind, asset) in [
        (UpdateKind::AppImage, manifest.linux.appimage.as_ref()),
        (UpdateKind::Deb, manifest.linux.deb.as_ref()),
        (UpdateKind::Rpm, manifest.linux.rpm.as_ref()),
        (UpdateKind::Apk, manifest.android.apk.as_ref()),
    ] {
        if let Some(asset) = asset {
            validate_asset_shape(asset, asset_kind)?;
        }
    }
    if let Some(kind) = kind {
        let asset = match kind {
            UpdateKind::Windows => Some(&windows),
            UpdateKind::AppImage => manifest.linux.appimage.as_ref(),
            UpdateKind::Deb => manifest.linux.deb.as_ref(),
            UpdateKind::Rpm => manifest.linux.rpm.as_ref(),
            UpdateKind::Apk => manifest.android.apk.as_ref(),
        };
        if let Some(asset) = asset {
            validate_asset(asset, kind)?;
        }
    }
    Ok(())
}

/// Manifest URL for the selected channel. The stable feed keeps its existing
/// address; the beta feed is the same endpoint with `channel=beta`, so old
/// clients and stable users never see beta builds.
pub fn manifest_url_for_channel(manifest_url: &str, channel: Channel) -> String {
    let base = manifest_url.trim();
    if channel == Channel::Stable {
        return base.to_string();
    }
    let separator = if base.contains('?') { '&' } else { '?' };
    format!(
        "{}{separator}channel=beta",
        base.trim_end_matches(['&', '?'])
    )
}

/// Manifest URL used by production unless a debug build or a test overrides it.
/// Debug builds may set `CRAFTHOST_UPDATE_MANIFEST_URL` or write the URL into
/// `update-manifest-url.txt` in the app data folder, which lets the emulator
/// test exercise beta-to-beta and beta-to-stable updates against a local feed.
/// Release builds always use the public site.
pub fn default_manifest_url() -> String {
    #[cfg(debug_assertions)]
    {
        if let Ok(url) = std::env::var("CRAFTHOST_UPDATE_MANIFEST_URL") {
            let url = url.trim();
            if !url.is_empty() {
                return url.to_string();
            }
        }
        if let Ok(url) = fs::read_to_string(model::data_dir().join("update-manifest-url.txt")) {
            let url = url.trim();
            if !url.is_empty() {
                return url.to_string();
            }
        }
    }
    MANIFEST_URL.to_string()
}

/// Fetch and validate the release manifest for one channel. This is deliberately
/// the only network request on the check path; a failure is informational,
/// never fatal.
pub fn check_for_channel(manifest_url: &str, channel: Channel) -> Result<UpdateCheck, String> {
    let manifest_url = manifest_url_for_channel(manifest_url, channel);
    check_manifest_url(&manifest_url)
}

/// Stable-channel check. Kept as the simple entry point for existing callers.
pub fn check(manifest_url: &str) -> Result<UpdateCheck, String> {
    check_for_channel(manifest_url, Channel::Stable)
}

fn check_manifest_url(manifest_url: &str) -> Result<UpdateCheck, String> {
    if !valid_http_url(manifest_url) {
        return Err("update manifest URL must be HTTPS (or loopback in tests)".to_string());
    }
    let mut response = ureq::get(manifest_url.trim())
        .config()
        .timeout_connect(Some(HTTP_CONNECT_TIMEOUT))
        .timeout_recv_response(Some(HTTP_TIMEOUT))
        .timeout_global(Some(HTTP_TIMEOUT))
        .build()
        .header("User-Agent", USER_AGENT)
        .call()
        .map_err(|error| format!("could not reach the Crafthost site: {error}"))?;
    let text = response
        .body_mut()
        .with_config()
        .limit(MAX_MANIFEST_BYTES)
        .read_to_string()
        .map_err(|error| format!("could not read the update manifest: {error}"))?;
    let manifest: UpdateManifest = serde_json::from_str(&text)
        .map_err(|error| format!("the Crafthost update manifest is not valid JSON: {error}"))?;
    validate_manifest(&manifest)?;
    let newer = compare_release(
        CURRENT_VERSION,
        crate::version::current_build(),
        &manifest.version,
        manifest.build,
    )?;
    Ok(UpdateCheck { manifest, newer })
}

fn os_release_ids(text: &str) -> String {
    text.lines()
        .filter_map(|line| line.split_once('='))
        .filter(|(key, _)| matches!(key.trim(), "ID" | "ID_LIKE"))
        .map(|(_, value)| value.trim().trim_matches(['"', '\'']).to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(any(target_os = "linux", test))]
fn rpm_family(text: &str) -> bool {
    let ids = os_release_ids(text);
    [
        "fedora",
        "rhel",
        "centos",
        "rocky",
        "almalinux",
        "opensuse",
        "suse",
    ]
    .iter()
    .any(|id| ids.split_whitespace().any(|found| found == *id))
}

/// Decide the Linux package type from the running environment. The inputs are
/// separate so the decision is testable without changing the host OS.
#[cfg(any(target_os = "linux", test))]
fn linux_kind(
    appimage: Option<&Path>,
    os_release: &str,
    has_debian_version: bool,
) -> Option<UpdateKind> {
    if appimage.is_some_and(|path| !path.as_os_str().is_empty()) {
        return Some(UpdateKind::AppImage);
    }
    if has_debian_version {
        return Some(UpdateKind::Deb);
    }
    if rpm_family(os_release) {
        return Some(UpdateKind::Rpm);
    }
    None
}

/// Split a PATH-style value into folders. Windows uses semicolons and quotes;
/// Linux uses colons. Empty entries are ignored.
fn path_entries(path_value: &str) -> Vec<PathBuf> {
    let separator = if cfg!(windows) { ';' } else { ':' };
    path_value
        .split(separator)
        .filter_map(|raw| {
            let trimmed = raw.trim().trim_matches('"').trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(PathBuf::from(trimmed))
            }
        })
        .collect()
}

fn normalized_path_text(path: &Path) -> String {
    let mut text = path.to_string_lossy().replace('\\', "/");
    if let Some(rest) = text.strip_prefix("//?/") {
        text = rest.to_string();
    }
    while text.len() > 1 && text.ends_with('/') {
        text.pop();
    }
    if cfg!(windows) {
        text = text.to_ascii_lowercase();
    }
    text
}

/// Compare two folders. Windows ignores case, slash direction and a trailing
/// separator. Both sides are canonicalized when they exist, so a symlink in a
/// PATH folder still matches the real program location.
fn same_path(left: &Path, right: &Path) -> bool {
    if normalized_path_text(left) == normalized_path_text(right) {
        return true;
    }
    match (fs::canonicalize(left), fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => normalized_path_text(&left) == normalized_path_text(&right),
        _ => false,
    }
}

/// True when the executable sits directly in one of the supplied PATH folders.
/// An unrelated `crafthost` elsewhere on PATH never makes a portable copy look
/// installed.
pub fn executable_is_in_path(exe: &Path, path_value: &str) -> bool {
    let Some(parent) = exe.parent() else {
        return false;
    };
    path_entries(path_value)
        .iter()
        .any(|folder| same_path(parent, folder))
}

/// Decide installed versus portable from the running file, the PATH value and
/// the explicit `portable.txt` marker. The inputs are separate so the decision
/// is testable without touching the real environment.
pub fn install_method_for(exe: &Path, path_value: &str, portable_marker: bool) -> InstallMethod {
    if portable_marker {
        InstallMethod::Portable
    } else if executable_is_in_path(exe, path_value) {
        InstallMethod::Installed
    } else {
        InstallMethod::Portable
    }
}

/// PATH as this process sees it. Windows also reads the stored user PATH,
/// because a fresh install or update may not be visible to the current shell
/// environment yet.
fn runtime_path_value() -> String {
    let mut parts = Vec::new();
    if let Some(path) = std::env::var_os("PATH") {
        parts.push(path.to_string_lossy().into_owned());
    }
    #[cfg(windows)]
    if let Some(stored) = crate::cli::stored_user_path_text() {
        parts.push(stored);
    }
    let separator = if cfg!(windows) { ';' } else { ':' };
    parts.join(&separator.to_string())
}

/// How the running copy is installed. Android is always an installed package;
/// AppImages replace themselves whatever folder they live in.
pub fn install_method() -> InstallMethod {
    let kind = current_kind();
    if kind == Some(UpdateKind::Apk) {
        return InstallMethod::Installed;
    }
    if kind == Some(UpdateKind::AppImage) {
        return InstallMethod::Portable;
    }
    let Ok(exe) = std::env::current_exe() else {
        return InstallMethod::Portable;
    };
    install_method_for(&exe, &runtime_path_value(), crate::cli::cli_path_portable())
}

/// What the updater must do for one package type and install method.
pub fn install_strategy(kind: Option<UpdateKind>, method: InstallMethod) -> InstallStrategy {
    match kind {
        Some(UpdateKind::Apk) => InstallStrategy::SystemInstaller,
        Some(UpdateKind::AppImage) => InstallStrategy::SelfReplace,
        Some(UpdateKind::Deb | UpdateKind::Rpm) => {
            if method == InstallMethod::Installed {
                InstallStrategy::SystemInstaller
            } else {
                InstallStrategy::DownloadOnly
            }
        }
        Some(UpdateKind::Windows) => {
            if method == InstallMethod::Installed {
                InstallStrategy::SelfReplace
            } else {
                InstallStrategy::DownloadOnly
            }
        }
        None => InstallStrategy::DownloadOnly,
    }
}

pub fn current_install_strategy() -> InstallStrategy {
    install_strategy(current_kind(), install_method())
}

pub fn current_kind() -> Option<UpdateKind> {
    #[cfg(windows)]
    {
        Some(UpdateKind::Windows)
    }
    #[cfg(target_os = "linux")]
    {
        let appimage = std::env::var_os("APPIMAGE")
            .map(PathBuf::from)
            .filter(|path| path.is_file());
        let os_release = fs::read_to_string("/etc/os-release").unwrap_or_default();
        linux_kind(
            appimage.as_deref(),
            &os_release,
            Path::new("/etc/debian_version").exists(),
        )
    }
    #[cfg(target_os = "android")]
    {
        Some(UpdateKind::Apk)
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "android")))]
    {
        None
    }
}

pub fn kind_uses_system_installer(kind: UpdateKind) -> bool {
    matches!(kind, UpdateKind::Deb | UpdateKind::Rpm | UpdateKind::Apk)
}

/// One `INFO` line that explains the result of a check: the two versions, and
/// which package this install would need. A feed without that package names
/// the reason here, so a log from a Linux machine shows why no update came.
pub fn describe_check(manifest: &UpdateManifest, newer: bool, kind: Option<UpdateKind>) -> String {
    let (install, asset) = match kind {
        Some(kind) => (
            kind.package_label(),
            match manifest.asset_for(kind) {
                Ok(_) => "the feed has its package".to_string(),
                Err(error) => error,
            },
        ),
        None => (
            "an unknown Linux package",
            "the feed cannot pick a package for it".to_string(),
        ),
    };
    format!(
        "update check: running {CURRENT_VERSION}, feed {}, newer={newer}, this install: {install}; {asset}",
        manifest.version
    )
}

/// What the user must do after the install step. A self-replacing build does
/// it alone; a system package needs the package manager and one fresh start.
pub fn install_next_step(kind: UpdateKind) -> &'static str {
    if kind == UpdateKind::Apk {
        "Finish the update in the Android dialog if Android asks for one confirmation, then open Crafthost again. This window keeps the old version until then."
    } else if kind_uses_system_installer(kind) {
        "Finish the install in the package manager, then close and reopen Crafthost. This window keeps the old version until then; your servers keep running."
    } else {
        "Crafthost replaces its own file and restarts. Running servers keep running and reattach afterwards."
    }
}

fn shell_quote(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"))
}

fn install_command_for(kind: UpdateKind, path: &Path, os_release: &str) -> Option<String> {
    let quoted = shell_quote(path);
    match kind {
        UpdateKind::Deb => Some(format!("sudo apt install {quoted}")),
        UpdateKind::Rpm if os_release_ids(os_release).contains("suse") => {
            Some(format!("sudo zypper install --allow-unsigned-rpm {quoted}"))
        }
        UpdateKind::Rpm => Some(format!("sudo dnf install --nogpgcheck {quoted}")),
        UpdateKind::Windows | UpdateKind::AppImage | UpdateKind::Apk => None,
    }
}

/// The exact command a user can copy when the graphical installer does not
/// open. Crafthost never runs this command itself.
pub fn install_command(kind: UpdateKind, path: &Path) -> Option<String> {
    #[cfg(target_os = "linux")]
    let os_release = fs::read_to_string("/etc/os-release").unwrap_or_default();
    #[cfg(not(target_os = "linux"))]
    let os_release = String::new();
    install_command_for(kind, path, &os_release)
}

/// Hand a verified package to the desktop's file handler. The package manager
/// asks for elevation itself; Crafthost never starts apt, dnf or zypper.
///
/// `xdg-open` exits at once when the desktop has no handler for a package. That
/// used to look like success, so the user saw nothing. The first moments now
/// decide: a non-zero exit is a real error with the copyable command, and only
/// a handler that is still busy after the wait is treated as opened.
#[cfg(not(target_os = "android"))]
pub fn open_package_installer(path: &Path) -> Result<(), String> {
    let mut child = Command::new("xdg-open")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| {
            format!("Could not open the system installer: {error}. Run the command shown below instead.")
        })?;
    let opened_by = std::time::Instant::now() + Duration::from_millis(1500);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => {
                let code = status
                    .code()
                    .map(|code| format!("exit code {code}"))
                    .unwrap_or_else(|| "a signal".to_string());
                return Err(format!(
                    "The system installer did not open ({code}). The verified package is at {}. Run the command shown below instead.",
                    path.display()
                ));
            }
            Ok(None) if std::time::Instant::now() < opened_by => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Ok(None) => {
                // A handler is running. Reap it off the UI thread so a slow
                // desktop portal cannot freeze Crafthost or leave a zombie.
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                return Ok(());
            }
            Err(error) => {
                return Err(format!(
                    "Could not check the system installer: {error}. Run the command shown below instead."
                ));
            }
        }
    }
}

/// Android hands the verified APK to the package installer activity.
#[cfg(target_os = "android")]
pub fn open_package_installer(path: &Path) -> Result<(), String> {
    crate::android::install_apk(path)
}

fn appimage_path() -> Option<PathBuf> {
    let raw = PathBuf::from(std::env::var_os("APPIMAGE")?);
    if !raw.is_file() {
        return None;
    }
    Some(fs::canonicalize(&raw).unwrap_or(raw))
}

/// The file a self-replacing install must replace.
pub fn self_update_target() -> Result<PathBuf, String> {
    match current_kind() {
        Some(UpdateKind::Windows)
            if install_strategy(current_kind(), install_method()) == InstallStrategy::DownloadOnly =>
        {
            Err("This is a portable copy. Crafthost downloads the verified update file instead of replacing this program.".to_string())
        }
        Some(UpdateKind::Windows) => {
            std::env::current_exe().map_err(|error| format!("Could not locate the running Crafthost executable: {error}"))
        }
        Some(UpdateKind::AppImage) => appimage_path().ok_or_else(|| {
            "Crafthost could not find the AppImage file. Start the AppImage again and retry the update."
                .to_string()
        }),
        Some(kind) => Err(format!(
            "This {} is updated by the system package manager.",
            kind.package_label()
        )),
        None => Err(
            "Crafthost cannot tell which package type this Linux install uses.".to_string(),
        ),
    }
}

/// Plain-language write failure for update staging and replacing. A missing
/// permission names the path and tells the user what to check.
pub(crate) fn update_write_error(action: &str, path: &Path, error: &std::io::Error) -> String {
    if crate::platform::is_not_writable(error) {
        format!(
            "Crafthost could not {action} {}: permission denied. Check that your user can write to that folder and close other copies of Crafthost, then try again.",
            path.display()
        )
    } else {
        format!("Crafthost could not {action} {}: {error}.", path.display())
    }
}

/// ReplaceFileW reports access errors as text. Turn those into the same clear
/// permission message as the other update write paths.
#[cfg(windows)]
fn replace_failure(target: &Path, error: &str) -> String {
    let lower = error.to_ascii_lowercase();
    let denied = lower.contains("access is denied")
        || lower.contains("zugriff verweigert")
        || lower.contains("permission denied")
        || lower.contains("(os error 5)");
    if denied {
        format!(
            "Crafthost could not replace {}: permission denied. Check that your user can write to that folder and close other copies of Crafthost, then try again.",
            target.display()
        )
    } else {
        format!(
            "Could not replace the running Crafthost executable at {}: {error}",
            target.display()
        )
    }
}

pub fn updates_dir() -> PathBuf {
    model::data_dir().join("updates")
}

pub fn preferences_path() -> PathBuf {
    model::data_dir().join("update-state.json")
}

pub fn helper_error_path() -> PathBuf {
    updates_dir().join("update-helper-error.txt")
}

/// Read and consume a failure written by the already-exited helper. The old
/// app cannot show its own error after it has closed, so the next launch does.
pub fn take_helper_error() -> Option<String> {
    let path = helper_error_path();
    let text = fs::read_to_string(&path).ok()?;
    let _ = fs::remove_file(path);
    let text = text.trim().to_string();
    (!text.is_empty()).then_some(text)
}

pub fn load_preferences() -> Preferences {
    fs::read_to_string(preferences_path())
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

pub fn save_preferences(preferences: &Preferences) -> Result<(), String> {
    let path = preferences_path();
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(dir)
        .map_err(|error| format!("could not create {}: {error}", dir.display()))?;
    let tmp = path.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(preferences)
        .map_err(|error| format!("could not serialize update preferences: {error}"))?;
    if let Err(error) = fs::write(&tmp, text) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("could not write {}: {error}", tmp.display()));
    }
    if let Err(error) = fs::rename(&tmp, &path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("could not replace {}: {error}", path.display()));
    }
    Ok(())
}

fn safe_version(version: &str) -> String {
    let cleaned: String = version
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '+'))
        .take(64)
        .collect();
    if cleaned.is_empty() {
        "update".to_string()
    } else {
        cleaned
    }
}

const ASSET_SUFFIX: &str = "-windows-x64.exe";

/// Release asset name. One function names both the saved download and the
/// installed executable, so an updated app cannot keep an old version name.
pub fn asset_name(version: &str) -> String {
    format!("crafthost-{}{ASSET_SUFFIX}", safe_version(version))
}

/// One file a visitor can download for a system. The URL is the site download
/// route, so it always hands out the newest build the feed names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DownloadLink {
    pub kind: UpdateKind,
    pub action: &'static str,
    pub label: &'static str,
    pub file_name: String,
    pub url: String,
}

/// The newest build for one system.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PlatformDownloads {
    pub platform: &'static str,
    pub version: String,
    pub links: Vec<DownloadLink>,
}

/// The system name shown beside the installed version.
pub fn platform_name(kind: UpdateKind) -> &'static str {
    match kind {
        UpdateKind::Windows => "Windows",
        UpdateKind::AppImage | UpdateKind::Deb | UpdateKind::Rpm => "Linux",
        UpdateKind::Apk => "Android",
    }
}

/// The newest version the feed publishes for each system. `None` means the
/// feed has no valid file for that system, so the page never shows a version
/// that cannot be downloaded.
pub fn latest_by_platform(manifest: &UpdateManifest) -> [(&'static str, Option<&str>); 3] {
    let windows = manifest.asset_for(UpdateKind::Windows).ok();
    let linux = [UpdateKind::AppImage, UpdateKind::Deb, UpdateKind::Rpm]
        .into_iter()
        .find(|kind| manifest.asset_for(*kind).is_ok());
    let android = manifest.asset_for(UpdateKind::Apk).ok();
    let version = manifest.version.as_str();
    [
        ("Windows", windows.as_ref().map(|_| version)),
        ("Linux", linux.map(|_| version)),
        ("Android", android.as_ref().map(|_| version)),
    ]
}

/// Download links for every system's newest build, including the system that
/// is running. That system is listed first so every device and platform has a
/// direct download link right at the top. Only systems with a valid package in
/// the feed are listed.
pub fn platform_downloads(
    current: UpdateKind,
    manifest: &UpdateManifest,
) -> Vec<PlatformDownloads> {
    let version = manifest.version.clone();
    // The site's counted routes always hand out the stable release. A beta
    // manifest therefore links straight to its own pre-release file, so the
    // shown version and file name match what the link downloads.
    let link_url = |kind: UpdateKind, route: &str| -> Option<String> {
        let asset = manifest.asset_for(kind).ok()?;
        Some(if crate::version::is_prerelease_str(&version) {
            asset.download_url
        } else {
            format!("{SITE_URL}{route}")
        })
    };
    let mut groups = Vec::new();

    if let Some(url) = link_url(UpdateKind::Windows, "/download/windows-x64") {
        groups.push(PlatformDownloads {
            platform: "Windows",
            version: version.clone(),
            links: vec![DownloadLink {
                kind: UpdateKind::Windows,
                action: "Download .exe",
                label: "Windows x64 (portable .exe)",
                file_name: package_name(UpdateKind::Windows, &version),
                url,
            }],
        });
    }

    let mut links = Vec::new();
    for (kind, label, route) in [
        (
            UpdateKind::Deb,
            "Linux .deb (Debian, Ubuntu)",
            "/download/linux-deb",
        ),
        (
            UpdateKind::Rpm,
            "Linux .rpm (Fedora, openSUSE)",
            "/download/linux-rpm",
        ),
        (
            UpdateKind::AppImage,
            "Linux .AppImage (any Linux)",
            "/download/linux-appimage",
        ),
    ] {
        if let Some(url) = link_url(kind, route) {
            links.push(DownloadLink {
                kind,
                action: match kind {
                    UpdateKind::Deb => "Download .deb",
                    UpdateKind::Rpm => "Download .rpm",
                    _ => "Download .AppImage",
                },
                label,
                file_name: package_name(kind, &version),
                url,
            });
        }
    }
    if !links.is_empty() {
        groups.push(PlatformDownloads {
            platform: "Linux",
            version: version.clone(),
            links,
        });
    }

    if let Some(url) = link_url(UpdateKind::Apk, "/download/android-apk") {
        groups.push(PlatformDownloads {
            platform: "Android",
            version: version.clone(),
            links: vec![DownloadLink {
                kind: UpdateKind::Apk,
                action: "Download .apk",
                label: "Android app (APK)",
                file_name: package_name(UpdateKind::Apk, &version),
                url,
            }],
        });
    }

    // Stable sort: the running system's group moves to the top and the other
    // groups keep the Windows, Linux, Android order.
    let current_platform = platform_name(current);
    groups.sort_by_key(|group| u8::from(group.platform != current_platform));
    groups
}

/// Release package name for each install kind.
pub fn package_name(kind: UpdateKind, version: &str) -> String {
    let version = safe_version(version);
    match kind {
        UpdateKind::Windows => asset_name(&version),
        UpdateKind::AppImage => format!("Crafthost-{version}-x86_64.AppImage"),
        UpdateKind::Deb => format!("crafthost_{version}_amd64.deb"),
        UpdateKind::Rpm => format!("crafthost-{version}-1.x86_64.rpm"),
        UpdateKind::Apk => format!("crafthost-{version}-android.apk"),
    }
}

pub fn staged_path_for(dir: &Path, version: &str) -> PathBuf {
    dir.join(asset_name(version))
}

fn staged_path_for_kind(
    kind: UpdateKind,
    version: &str,
    updates: &Path,
) -> Result<PathBuf, String> {
    if kind == UpdateKind::AppImage {
        let target = appimage_path().ok_or_else(|| {
            "Crafthost could not find the AppImage file to update. Start the AppImage again."
                .to_string()
        })?;
        let name = target
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("Crafthost.AppImage");
        return Ok(target.with_file_name(format!(".{name}.new")));
    }
    Ok(updates.join(package_name(kind, version)))
}

/// Where a verified update is installed: beside the running executable, under
/// the stable command name. The downloaded release keeps its version in the
/// asset name, but PATH must always resolve `crafthost.exe`.
#[cfg(windows)]
fn installed_target(target: &Path, _version: &str) -> PathBuf {
    target.with_file_name(crate::cli::INSTALLED_EXE_NAME)
}

/// A file that belongs to a release or an interrupted helper run. The running
/// executable is never passed here as a candidate.
fn is_release_file(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    let stem = lower
        .strip_suffix(".new")
        .or_else(|| lower.strip_suffix(".old"))
        .unwrap_or(&lower);
    stem.strip_suffix(ASSET_SUFFIX)
        .and_then(|stem| stem.strip_prefix("crafthost-"))
        .is_some_and(|version| !version.is_empty())
}

/// Removes old release files and helper leftovers beside `keep`, so one EXE
/// for the current version remains.
fn cleanup_release_files(dir: &Path, keep: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path != keep && is_release_file(&path) {
            let _ = fs::remove_file(path);
        }
    }
}

pub fn staged_path(version: &str) -> PathBuf {
    current_kind()
        .and_then(|kind| staged_path_for_kind(kind, version, &updates_dir()).ok())
        .unwrap_or_else(|| staged_path_for(&updates_dir(), version))
}

/// Remove an interrupted download. Called at startup and before a new download,
/// so a killed process cannot leave a half-written installer behind.
pub fn cleanup_stale() {
    // A helper interrupted after the atomic swap can leave the previous exe and
    // its verified sibling next to the running one. The running target is
    // already valid at this point, so both are disposable.
    #[cfg(windows)]
    if let Ok(exe) = std::env::current_exe() {
        // Keep the `.old` backup from the last successful swap. Only a stale
        // `.new` sibling is incomplete and safe to remove.
        let _ = fs::remove_file(temporary_target_path(&exe));
        if let Some(dir) = exe.parent() {
            cleanup_release_files(dir, &exe);
        }
    }
    #[cfg(target_os = "linux")]
    if current_kind() == Some(UpdateKind::AppImage) {
        if let Some(target) = appimage_path() {
            let name = target
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("Crafthost.AppImage");
            let _ = fs::remove_file(target.with_file_name(format!(".{name}.new")));
        }
    }
    // A staged update from an earlier session has no pending install any more.
    // Remove saved packages and partial downloads so the folder stays clean.
    // A portable copy keeps the verified file it already marked as done.
    let dir = updates_dir();
    let keep_portable = if current_install_strategy() == InstallStrategy::DownloadOnly {
        let preferences = load_preferences();
        if preferences.portable_done_version.is_empty() {
            None
        } else {
            current_kind().and_then(|kind| {
                staged_path_for_kind(kind, &preferences.portable_done_version, &dir).ok()
            })
        }
    } else {
        None
    };
    let Ok(entries) = fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if keep_portable.as_deref() == Some(path.as_path()) {
            continue;
        }
        if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                name.ends_with(".part")
                    || name.ends_with(".exe")
                    || name.ends_with(".deb")
                    || name.ends_with(".rpm")
                    || name.ends_with(".apk")
            })
        {
            let _ = fs::remove_file(path);
        }
    }
}

fn verify_file_parts(path: &Path, sha256: &str, size: u64) -> Result<(), String> {
    let metadata =
        fs::metadata(path).map_err(|error| format!("downloaded update is missing: {error}"))?;
    if !metadata.is_file() {
        return Err("downloaded update is not a file".to_string());
    }
    if metadata.len() != size {
        return Err(format!(
            "downloaded update is {} bytes; the manifest says {} bytes",
            metadata.len(),
            size
        ));
    }
    let bytes =
        fs::read(path).map_err(|error| format!("could not read the downloaded update: {error}"))?;
    let actual = minecraft::sha256_hex(&bytes);
    if !actual.eq_ignore_ascii_case(sha256) {
        return Err(format!(
            "update SHA-256 mismatch: expected {}, found {actual}",
            sha256
        ));
    }
    Ok(())
}

fn verify_asset(path: &Path, asset: &UpdateAsset) -> Result<(), String> {
    verify_file_parts(path, &asset.sha256, asset.size)
}

pub fn verify_staged(manifest: &UpdateManifest) -> Result<PathBuf, String> {
    let kind = current_kind()
        .ok_or_else(|| "Crafthost cannot tell which package type this install uses.".to_string())?;
    let asset = manifest.asset_for(kind)?;
    let path = staged_path_for_kind(kind, &manifest.version, &updates_dir())?;
    verify_asset(&path, &asset)?;
    Ok(path)
}

/// Verify the size and SHA-256, then publish the staged file with one atomic
/// rename. A failed or cancelled download removes its own partial file.
fn download_asset_to(
    asset: &UpdateAsset,
    version: &str,
    staged: &Path,
    kind: UpdateKind,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<PathBuf, String> {
    let dir = staged
        .parent()
        .ok_or_else(|| "The update has no target folder.".to_string())?;
    fs::create_dir_all(dir)
        .map_err(|error| update_write_error("create the update folder", dir, &error))?;
    if verify_asset(staged, asset).is_ok() {
        progress(1.0, "Using the already verified update");
        return Ok(staged.to_path_buf());
    }
    let part = dir.join(format!(
        ".crafthost-{}.{}.part",
        safe_version(version),
        std::process::id()
    ));
    let _ = fs::remove_file(&part);
    let _ = fs::remove_file(staged);

    let outcome = (|| {
        progress(0.01, "Downloading the Crafthost update...");
        let limit = asset_download_limit(kind);
        minecraft::download_to_limited_cancellable(
            &asset.download_url,
            &part,
            Some(limit),
            cancel,
            &mut |fraction, note| progress(fraction.min(0.9), note),
        )
        .map_err(|error| {
            let text = error.to_string();
            if kind == UpdateKind::Apk && (text.contains("the limit is") || text.contains("install limit")) {
                format!(
                    "The Android APK is larger than the {} in-app update limit. Download the APK from the Crafthost site and install it by hand. ({text})",
                    minecraft::human_bytes(limit)
                )
            } else {
                format!("Could not download the update: {text}")
            }
        })?;
        if cancel.load(Ordering::SeqCst) {
            return Err("Update download cancelled.".to_string());
        }
        progress(0.94, "Checking the update SHA-256...");
        verify_asset(&part, asset)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&part, fs::Permissions::from_mode(0o755)).map_err(|error| {
                update_write_error("make the update executable at", &part, &error)
            })?;
        }
        fs::rename(&part, staged)
            .map_err(|error| update_write_error("write the update file to", staged, &error))?;
        if kind == UpdateKind::Windows {
            cleanup_release_files(dir, staged);
        }
        progress(1.0, "Update verified and ready to install");
        Ok(())
    })();

    if let Err(error) = outcome {
        let _ = fs::remove_file(&part);
        let _ = fs::remove_file(staged);
        return Err(error);
    }
    Ok(staged.to_path_buf())
}

/// Test-facing download into a chosen folder.
#[cfg(test)]
fn download_update_into(
    manifest: &UpdateManifest,
    dir: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<PathBuf, String> {
    let kind = current_kind().unwrap_or(UpdateKind::Windows);
    validate_manifest_for_kind(manifest, Some(kind))?;
    let asset = manifest.asset_for(kind)?;
    let staged = dir.join(package_name(kind, &manifest.version));
    download_asset_to(&asset, &manifest.version, &staged, kind, cancel, progress)
}

/// Production entry point used by the background downloader.
pub fn download_update(
    manifest: &UpdateManifest,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<PathBuf, String> {
    validate_manifest(manifest)?;
    let kind = current_kind()
        .ok_or_else(|| "Crafthost cannot tell which Linux package to download.".to_string())?;
    let asset = manifest.asset_for(kind)?;
    crate::applog::info(&format!(
        "update download: {} {} from {}",
        manifest.version,
        kind.package_label(),
        asset.download_url
    ));
    let staged = staged_path_for_kind(kind, &manifest.version, &updates_dir())?;
    download_asset_to(&asset, &manifest.version, &staged, kind, cancel, progress)
}

/// Build the helper command without starting it. The new executable starts in
/// helper mode, waits for the old process, swaps the file and relaunches with
/// `--crafthost-updated <version>`. Tests inspect this exact argument list
/// without launching a process.
pub fn helper_command(
    kind: UpdateKind,
    staged: &Path,
    target: &Path,
    version: &str,
    sha256: &str,
    size: u64,
    parent_pid: u32,
) -> Result<Command, String> {
    if !kind.replaces_itself() {
        return Err(format!(
            "This {} uses the system installer and does not replace its own file.",
            kind.package_label()
        ));
    }
    parse_version(version)?;
    if !valid_sha256(sha256) || size == 0 || size > MAX_DOWNLOAD_BYTES {
        return Err("the pending update has no valid verified hash and size".to_string());
    }
    if !staged.is_file() {
        return Err("the verified update file is missing".to_string());
    }
    if !target.is_file() {
        return Err("could not locate the running Crafthost executable".to_string());
    }
    let mut command = Command::new(staged);
    command
        .arg(HELPER_FLAG)
        .arg(target)
        .arg(staged)
        .arg(version)
        .arg(sha256)
        .arg(size.to_string())
        .arg(parent_pid.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    Ok(command)
}

/// Plain-language message when the helper cannot start, including the common
/// permission case on a read-only or protected folder.
fn helper_start_error(staged: &Path, error: &std::io::Error) -> String {
    if crate::platform::is_not_writable(error) {
        format!(
            "Could not start the update helper from {}: permission denied. Check the folder and file permissions, then try again.",
            staged.display()
        )
    } else {
        format!(
            "Could not start the update helper from {}: {error}",
            staged.display()
        )
    }
}

/// Start the staged executable in helper mode.
pub fn launch_helper(
    staged: &Path,
    target: &Path,
    version: &str,
    sha256: &str,
    size: u64,
    parent_pid: u32,
) -> Result<(), String> {
    let kind = current_kind()
        .ok_or_else(|| "Crafthost cannot tell which package type this install uses.".to_string())?;
    let mut command = helper_command(kind, staged, target, version, sha256, size, parent_pid)?;
    let _ = fs::remove_file(helper_error_path());
    command
        .spawn()
        .map_err(|error| helper_start_error(staged, &error))?;
    Ok(())
}

#[cfg(any(windows, target_os = "linux"))]
fn backup_path(target: &Path) -> PathBuf {
    let name = target
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("Crafthost.exe");
    target.with_file_name(format!("{name}.old"))
}

#[cfg(windows)]
fn temporary_target_path(target: &Path) -> PathBuf {
    let name = target
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("Crafthost.exe");
    target.with_file_name(format!("{name}.new"))
}

#[cfg(windows)]
fn wait_for_parent(pid: u32, timeout: Duration) -> Result<(), String> {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
    };

    if pid == 0 {
        return Err("the update helper has no parent process id".to_string());
    }
    // A synchronize handle is enough to wait without inspecting or modifying
    // the old app's memory. If it is already gone, the atomic replace retry
    // below is the final authority (and avoids a reused-PID race).
    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    if handle.is_null() {
        return Ok(());
    }
    let wait =
        unsafe { WaitForSingleObject(handle, timeout.as_millis().min(u32::MAX as u128) as u32) };
    unsafe {
        CloseHandle(handle);
    }
    if wait == WAIT_OBJECT_0 {
        Ok(())
    } else if wait == WAIT_TIMEOUT {
        Err("Crafthost did not exit in time; the update was not installed".to_string())
    } else {
        Err(format!(
            "could not wait for Crafthost to exit (wait code {wait})"
        ))
    }
}

#[cfg(target_os = "linux")]
fn wait_for_parent(pid: u32, timeout: Duration) -> Result<(), String> {
    if pid == 0 {
        return Err("The update helper has no parent process id.".to_string());
    }
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        // Signal 0 checks that the process exists without changing it.
        let alive = unsafe { libc::kill(pid as i32, 0) } == 0;
        if !alive {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err("Crafthost did not exit in time; the update was not installed.".to_string())
}

/// Keep the old AppImage as a backup, then swap the verified new file into the
/// launch path with one atomic rename. The new file is already complete and
/// executable, so the launch path never shows a partial file.
#[cfg(target_os = "linux")]
fn replace_appimage_files(target: &Path, staged: &Path) -> Result<(), String> {
    let backup = backup_path(target);
    let _ = fs::remove_file(&backup);
    fs::copy(target, &backup)
        .map_err(|error| update_write_error("back up the old AppImage at", &backup, &error))?;
    if let Err(error) = fs::rename(staged, target) {
        let _ = fs::remove_file(&backup);
        return Err(update_write_error(
            "replace the AppImage at",
            target,
            &error,
        ));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn apply_appimage_helper(
    target: &Path,
    staged: &Path,
    version: &str,
    sha256: &str,
    size: u64,
    parent_pid: u32,
) -> Result<(), String> {
    parse_version(version)?;
    if !valid_sha256(sha256) || size == 0 || size > MAX_DOWNLOAD_BYTES {
        return Err("The update helper received an invalid update hash and size.".to_string());
    }
    if !target.is_file() {
        return Err("The AppImage to replace does not exist.".to_string());
    }
    if !staged.is_file() {
        return Err("The verified AppImage is missing.".to_string());
    }
    verify_file_parts(staged, sha256, size)?;
    wait_for_parent(parent_pid, Duration::from_secs(30))?;
    verify_file_parts(staged, sha256, size)?;
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(staged, fs::Permissions::from_mode(0o755)).map_err(|error| {
        update_write_error("make the new AppImage executable at", staged, &error)
    })?;
    replace_appimage_files(target, staged)?;
    Command::new(target)
        .arg(UPDATED_FLAG)
        .arg(version)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("The AppImage was installed but did not relaunch: {error}"))?;
    Ok(())
}

/// Swap the verified sibling into the target path. Windows `ReplaceFileW`
/// atomically replaces the target and creates the old-file backup in one step,
/// so a crash cannot leave the launch path missing.
#[cfg(windows)]
fn replace_executable(target: &Path, replacement: &Path, backup: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::ReplaceFileW;

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain(Some(0)).collect()
    }
    let _ = fs::remove_file(backup);
    let target = wide(target);
    let replacement = wide(replacement);
    let backup = wide(backup);
    let replaced = unsafe {
        ReplaceFileW(
            target.as_ptr(),
            replacement.as_ptr(),
            backup.as_ptr(),
            0,
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    if replaced != 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error().to_string())
    }
}

#[cfg(windows)]
fn replace_executable_retry(
    target: &Path,
    replacement: &Path,
    backup: &Path,
) -> Result<(), String> {
    let mut last_error = String::new();
    for _ in 0..300 {
        match replace_executable(target, replacement, backup) {
            Ok(()) => return Ok(()),
            Err(error) => {
                last_error = error;
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }
    Err(replace_failure(target, &last_error))
}

#[cfg(windows)]
fn apply_update_helper(
    target: &Path,
    staged: &Path,
    version: &str,
    sha256: &str,
    size: u64,
    parent_pid: u32,
) -> Result<(), String> {
    parse_version(version)?;
    if !valid_sha256(sha256) || size == 0 || size > MAX_DOWNLOAD_BYTES {
        return Err("the helper received an invalid update hash and size".to_string());
    }
    if !target.is_file() {
        return Err("the Crafthost executable to replace does not exist".to_string());
    }
    verify_file_parts(staged, sha256, size)?;
    // Explicitly wait for the process that launched this helper. The atomic
    // replace below still retries briefly if Windows has not released the exe.
    wait_for_parent(parent_pid, Duration::from_secs(30))?;

    // The new build gets the release name for the version it contains. An old
    // executable with the previous name is removed after the swap.
    let installed = installed_target(target, version);
    let previous = (installed != target).then(|| target.to_path_buf());
    let backup = backup_path(&installed);
    let temporary = temporary_target_path(&installed);
    let _ = fs::remove_file(&temporary);

    let replace = (|| -> Result<(), String> {
        // Never expose a partially copied executable at the launch path:
        // copy and verify a sibling, then swap or rename it into place.
        fs::copy(staged, &temporary).map_err(|error| {
            update_write_error("copy the verified update to", &temporary, &error)
        })?;
        verify_file_parts(&temporary, sha256, size)?;
        if installed == target {
            replace_executable_retry(target, &temporary, &backup)?;
        } else {
            // The new name is not the running file, so a plain rename cannot
            // expose a partial executable. Remove only a leftover from an
            // earlier attempt after the verified copy is ready.
            if installed.exists() {
                fs::remove_file(&installed).map_err(|error| {
                    update_write_error("remove the old update file at", &installed, &error)
                })?;
            }
            fs::rename(&temporary, &installed).map_err(|error| {
                update_write_error("install the verified update at", &installed, &error)
            })?;
        }
        let mut relaunch = Command::new(&installed);
        relaunch
            .arg(UPDATED_FLAG)
            .arg(version)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            relaunch.creation_flags(0x0800_0000);
        }
        relaunch
            .spawn()
            .map_err(|error| format!("the update was installed but did not relaunch: {error}"))?;
        Ok(())
    })();

    if let Err(error) = replace {
        let _ = fs::remove_file(&temporary);
        if installed == target {
            // A failed launch still left a valid new target; restore the old
            // one so the next manual start is the version the user was already
            // running. The atomic swap avoids an empty launch-path window.
            if target.is_file() && backup.is_file() {
                let failed = target.with_extension("failed");
                let _ = replace_executable_retry(target, &backup, &failed);
                let _ = fs::remove_file(&failed);
            }
        } else {
            // The old executable was never replaced; discard the new file so
            // the next start is still the version that is installed.
            let _ = fs::remove_file(&installed);
        }
        return Err(error);
    }
    // Keep the previous executable as `crafthost.exe.old` next to the new one.
    // A later update replaces that one backup, so at most one old build stays.
    let _ = fs::remove_file(staged);
    if let Some(previous) = previous {
        let _ = fs::remove_file(previous);
    }
    if let Some(dir) = installed.parent() {
        cleanup_release_files(dir, &installed);
    }
    Ok(())
}

/// Called from `main` before eframe starts. `args` excludes the program name.
pub fn run_helper_from_args<I>(args: I) -> Option<Result<(), String>>
where
    I: IntoIterator<Item = OsString>,
{
    let args: Vec<OsString> = args.into_iter().collect();
    if args.first().and_then(|arg| arg.to_str()) != Some(HELPER_FLAG) {
        return None;
    }
    if args.len() != 7 {
        return Some(Err(
            "update helper requires target, staged file, version, hash, size and parent pid"
                .to_string(),
        ));
    }
    let target = PathBuf::from(&args[1]);
    let staged = PathBuf::from(&args[2]);
    let version = args[3].to_string_lossy().into_owned();
    let sha256 = args[4].to_string_lossy().into_owned();
    let size = args[5].to_string_lossy().parse::<u64>().unwrap_or(0);
    let parent_pid = args[6].to_string_lossy().parse::<u32>().unwrap_or(0);
    #[cfg(windows)]
    let result = apply_update_helper(&target, &staged, &version, &sha256, size, parent_pid);
    #[cfg(target_os = "linux")]
    let result = apply_appimage_helper(&target, &staged, &version, &sha256, size, parent_pid);
    #[cfg(not(any(windows, target_os = "linux")))]
    let result: Result<(), String> = Err("Updates are not supported on this system.".to_string());
    #[cfg(not(any(windows, target_os = "linux")))]
    let _ = (&target, &staged, &version, &sha256, size, parent_pid);
    if let Err(error) = &result {
        if let Some(parent) = helper_error_path().parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(helper_error_path(), error);
    }
    Some(result)
}

/// Remove the relaunch flag and its version from an argument list, so the new
/// process opens the desktop app instead of treating it as a CLI command.
pub fn strip_updated_args(args: &mut Vec<OsString>) -> Option<String> {
    let index = args
        .iter()
        .position(|arg| arg.to_str() == Some(UPDATED_FLAG))?;
    let version = args.get(index + 1)?.to_string_lossy().into_owned();
    if parse_version(&version).is_err() {
        return None;
    }
    args.drain(index..=index + 1);
    Some(version)
}

/// The relaunched app announces the version that the helper installed.
pub fn updated_notice() -> Option<String> {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let index = args
        .iter()
        .position(|arg| arg.to_str() == Some(UPDATED_FLAG))?;
    let version = args.get(index + 1)?.to_string_lossy().into_owned();
    parse_version(&version).ok().map(|_| version)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::AtomicBool;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn scratch(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "crafthost-update-{name}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn serve(body: Vec<u8>, content_type: &str) -> (String, std::thread::JoinHandle<()>) {
        let content_type = content_type.to_string();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/update", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 2048];
            let _ = stream.read(&mut request);
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(header.as_bytes()).unwrap();
            stream.write_all(&body).unwrap();
        });
        (url, handle)
    }

    fn manifest(version: &str, url: String, bytes: &[u8]) -> UpdateManifest {
        let asset = UpdateAsset {
            download_url: url.clone(),
            sha256: minecraft::sha256_hex(bytes),
            size: bytes.len() as u64,
        };
        UpdateManifest {
            version: version.to_string(),
            build: 0,
            download_url: url,
            sha256: asset.sha256.clone(),
            size: asset.size,
            notes: String::new(),
            mandatory: false,
            linux: LinuxAssets {
                appimage: Some(asset.clone()),
                deb: Some(asset.clone()),
                rpm: Some(asset),
            },
            android: AndroidAssets::default(),
        }
    }

    fn selected_asset_mut(manifest: &mut UpdateManifest) -> Option<&mut UpdateAsset> {
        match current_kind()? {
            UpdateKind::Windows => None,
            UpdateKind::AppImage => manifest.linux.appimage.as_mut(),
            UpdateKind::Deb => manifest.linux.deb.as_mut(),
            UpdateKind::Rpm => manifest.linux.rpm.as_mut(),
            UpdateKind::Apk => manifest.android.apk.as_mut(),
        }
    }

    fn set_selected_hash(manifest: &mut UpdateManifest, hash: &str) {
        if let Some(asset) = selected_asset_mut(manifest) {
            asset.sha256 = hash.to_string();
        } else {
            manifest.sha256 = hash.to_string();
        }
    }

    fn bump_selected_size(manifest: &mut UpdateManifest) {
        if let Some(asset) = selected_asset_mut(manifest) {
            asset.size += 1;
        } else {
            manifest.size += 1;
        }
    }

    #[test]
    fn the_linux_package_type_is_detected_from_the_install_environment() {
        let appimage = Path::new("/home/alex/Apps/Crafthost.AppImage");
        assert_eq!(
            linux_kind(Some(appimage), "ID=ubuntu\nID_LIKE=debian\n", true),
            Some(UpdateKind::AppImage)
        );
        assert_eq!(
            linux_kind(None, "ID=ubuntu\nID_LIKE=debian\n", true),
            Some(UpdateKind::Deb)
        );
        assert_eq!(
            linux_kind(None, "ID=fedora\nID_LIKE=\"rhel centos\"\n", false),
            Some(UpdateKind::Rpm)
        );
        assert_eq!(
            linux_kind(
                None,
                "ID=\"opensuse-tumbleweed\"\nID_LIKE=\"suse opensuse\"\n",
                false
            ),
            Some(UpdateKind::Rpm)
        );
        assert_eq!(linux_kind(None, "ID=arch\n", false), None);
    }

    #[test]
    fn the_feed_selects_the_package_for_each_install_type() {
        let hash = "a".repeat(64);
        let text = format!(
            r#"{{
                "version": "9.9.9",
                "download_url": "https://example.com/crafthost-9.9.9-windows-x64.exe",
                "sha256": "{hash}",
                "size": 10,
                "linux": {{
                    "appimage": {{"download_url": "https://example.com/Crafthost-9.9.9-x86_64.AppImage", "sha256": "{hash}", "size": 20}},
                    "deb": {{"download_url": "https://example.com/crafthost_9.9.9_amd64.deb", "sha256": "{hash}", "size": 30}},
                    "rpm": {{"download_url": "https://example.com/crafthost-9.9.9-1.x86_64.rpm", "sha256": "{hash}", "size": 40}}
                }},
                "android": {{
                    "apk": {{"download_url": "https://example.com/crafthost-9.9.9-android.apk", "sha256": "{hash}", "size": 50}}
                }}
            }}"#
        );
        let manifest: UpdateManifest = serde_json::from_str(&text).unwrap();
        assert!(manifest
            .asset_for(UpdateKind::Windows)
            .unwrap()
            .download_url
            .ends_with(".exe"));
        assert!(manifest
            .asset_for(UpdateKind::AppImage)
            .unwrap()
            .download_url
            .ends_with(".AppImage"));
        assert!(manifest.asset_for(UpdateKind::Deb).unwrap().size == 30);
        assert!(manifest.asset_for(UpdateKind::Rpm).unwrap().size == 40);
        assert!(manifest
            .asset_for(UpdateKind::Apk)
            .unwrap()
            .download_url
            .ends_with("-android.apk"));
        let mut missing = manifest;
        missing.linux.deb = None;
        assert!(missing.asset_for(UpdateKind::Deb).is_err());
        missing.android.apk = None;
        let android_error = missing.asset_for(UpdateKind::Apk).unwrap_err();
        assert!(android_error.contains("no Android APK"), "{android_error}");
    }

    fn download_manifest(version: &str) -> UpdateManifest {
        let hash = "c".repeat(64);
        let asset = |name: &str| UpdateAsset {
            download_url: format!("https://example.com/{name}"),
            sha256: hash.clone(),
            size: 10,
        };
        UpdateManifest {
            version: version.into(),
            build: 0,
            download_url: format!("https://example.com/crafthost-{version}-windows-x64.exe"),
            sha256: hash.clone(),
            size: 10,
            notes: String::new(),
            mandatory: false,
            linux: LinuxAssets {
                appimage: Some(asset(&format!("Crafthost-{version}-x86_64.AppImage"))),
                deb: Some(asset(&format!("crafthost_{version}_amd64.deb"))),
                rpm: Some(asset(&format!("crafthost-{version}-1.x86_64.rpm"))),
            },
            android: AndroidAssets {
                apk: Some(asset(&format!("crafthost-{version}-android.apk"))),
            },
        }
    }

    #[test]
    fn settings_download_links_name_every_systems_newest_build_and_current_first() {
        let manifest = download_manifest("9.9.9");

        let on_windows = platform_downloads(UpdateKind::Windows, &manifest);
        assert_eq!(
            on_windows
                .iter()
                .map(|group| group.platform)
                .collect::<Vec<_>>(),
            vec!["Windows", "Linux", "Android"]
        );
        assert_eq!(on_windows[0].version, "9.9.9");
        assert_eq!(on_windows[0].links.len(), 1);
        assert_eq!(on_windows[0].links[0].kind, UpdateKind::Windows);
        assert_eq!(
            on_windows[0].links[0].url,
            "https://crafthost.freebuff.site/download/windows-x64"
        );
        assert_eq!(
            on_windows[0].links[0].file_name,
            "crafthost-9.9.9-windows-x64.exe"
        );
        assert_eq!(on_windows[1].links.len(), 3);
        assert_eq!(
            on_windows[1].links[0].url,
            "https://crafthost.freebuff.site/download/linux-deb"
        );
        assert_eq!(
            on_windows[1].links[0].file_name,
            "crafthost_9.9.9_amd64.deb"
        );
        assert_eq!(
            on_windows[1].links[1].url,
            "https://crafthost.freebuff.site/download/linux-rpm"
        );
        assert_eq!(
            on_windows[1].links[2].url,
            "https://crafthost.freebuff.site/download/linux-appimage"
        );
        assert_eq!(
            on_windows[2].links[0].url,
            "https://crafthost.freebuff.site/download/android-apk"
        );
        assert_eq!(
            on_windows[2].links[0].file_name,
            "crafthost-9.9.9-android.apk"
        );

        // A Linux package also gets the Linux group first, with all three
        // Linux packages, so it can hand out the newest .deb, .rpm or AppImage.
        let on_linux = platform_downloads(UpdateKind::Deb, &manifest);
        assert_eq!(
            on_linux
                .iter()
                .map(|group| group.platform)
                .collect::<Vec<_>>(),
            vec!["Linux", "Windows", "Android"]
        );
        assert_eq!(on_linux[0].links.len(), 3);
        assert_eq!(on_linux[0].links[0].kind, UpdateKind::Deb);
        assert_eq!(
            on_linux[1].links[0].url,
            "https://crafthost.freebuff.site/download/windows-x64"
        );
        assert_eq!(
            on_linux[1].links[0].file_name,
            "crafthost-9.9.9-windows-x64.exe"
        );

        let on_android = platform_downloads(UpdateKind::Apk, &manifest);
        assert_eq!(
            on_android
                .iter()
                .map(|group| group.platform)
                .collect::<Vec<_>>(),
            vec!["Android", "Windows", "Linux"]
        );
        assert_eq!(on_android[0].links[0].kind, UpdateKind::Apk);
        assert_eq!(on_android[2].links.len(), 3);
    }

    #[test]
    fn beta_download_links_point_at_the_beta_files_not_the_stable_routes() {
        let manifest = download_manifest("9.9.9-beta.2");
        let on_windows = platform_downloads(UpdateKind::Windows, &manifest);
        assert_eq!(on_windows.len(), 3);
        for group in &on_windows {
            for link in &group.links {
                assert!(
                    link.url.contains("9.9.9-beta.2") && !link.url.contains("/download/"),
                    "a beta link must open its own pre-release file, got {}",
                    link.url
                );
                assert!(link.url.starts_with("https://"));
            }
        }
        let linux = &on_windows[1];
        assert_eq!(linux.platform, "Linux");
        assert_eq!(linux.links[0].file_name, "crafthost_9.9.9-beta.2_amd64.deb");
        assert!(linux.links[0]
            .url
            .ends_with("/crafthost_9.9.9-beta.2_amd64.deb"));
        let windows = &on_windows[0];
        assert_eq!(windows.links[0].kind, UpdateKind::Windows);
        assert!(windows.links[0]
            .url
            .ends_with("/crafthost-9.9.9-beta.2-windows-x64.exe"));
    }

    #[test]
    fn settings_latest_versions_skip_files_missing_from_the_feed() {
        let mut manifest = download_manifest("9.9.9");
        assert_eq!(
            latest_by_platform(&manifest),
            [
                ("Windows", Some("9.9.9")),
                ("Linux", Some("9.9.9")),
                ("Android", Some("9.9.9")),
            ]
        );
        manifest.linux.deb = None;
        manifest.linux.rpm = None;
        manifest.linux.appimage = None;
        manifest.android.apk = None;
        let latest = latest_by_platform(&manifest);
        assert_eq!(latest[0], ("Windows", Some("9.9.9")));
        assert_eq!(latest[1], ("Linux", None));
        assert_eq!(latest[2], ("Android", None));
        let remaining = platform_downloads(UpdateKind::Windows, &manifest);
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].platform, "Windows");
        assert_eq!(remaining[0].links.len(), 1);
        assert!(platform_downloads(UpdateKind::Apk, &manifest)
            .iter()
            .all(|group| group.platform != "Android"));
    }

    #[test]
    fn each_install_type_has_its_release_package_name() {
        assert_eq!(
            package_name(UpdateKind::AppImage, "9.9.9"),
            "Crafthost-9.9.9-x86_64.AppImage"
        );
        assert_eq!(
            package_name(UpdateKind::Deb, "9.9.9"),
            "crafthost_9.9.9_amd64.deb"
        );
        assert_eq!(
            package_name(UpdateKind::Apk, "9.9.9"),
            "crafthost-9.9.9-android.apk"
        );
        assert_eq!(
            package_name(UpdateKind::Rpm, "9.9.9"),
            "crafthost-9.9.9-1.x86_64.rpm"
        );
    }

    #[test]
    fn package_install_commands_are_exact_and_copyable() {
        let path = Path::new("/home/alex/Downloads/crafthost_9.9.9_amd64.deb");
        assert_eq!(
            install_command_for(UpdateKind::Deb, path, "ID=ubuntu\n").as_deref(),
            Some("sudo apt install '/home/alex/Downloads/crafthost_9.9.9_amd64.deb'")
        );
        assert_eq!(
            install_command_for(UpdateKind::Rpm, path, "ID=fedora\n").as_deref(),
            Some("sudo dnf install --nogpgcheck '/home/alex/Downloads/crafthost_9.9.9_amd64.deb'")
        );
        assert_eq!(
            install_command_for(UpdateKind::Rpm, path, "ID=\"opensuse-tumbleweed\"\n").as_deref(),
            Some(
                "sudo zypper install --allow-unsigned-rpm '/home/alex/Downloads/crafthost_9.9.9_amd64.deb'"
            )
        );
        assert_eq!(
            install_command_for(UpdateKind::AppImage, path, "ID=ubuntu\n"),
            None
        );
    }

    #[test]
    fn the_log_line_names_the_linux_package_and_its_asset() {
        let hash = "b".repeat(64);
        let deb = UpdateAsset {
            download_url: "https://example.com/crafthost_9.9.9_amd64.deb".into(),
            sha256: hash.clone(),
            size: 7,
        };
        let manifest = UpdateManifest {
            version: "9.9.9".into(),
            build: 0,
            download_url: "https://example.com/Crafthost-9.9.9.exe".into(),
            sha256: hash.clone(),
            size: 1,
            notes: String::new(),
            mandatory: false,
            linux: LinuxAssets {
                appimage: None,
                deb: Some(deb),
                rpm: None,
            },
            android: AndroidAssets::default(),
        };
        let line = describe_check(&manifest, true, Some(UpdateKind::Deb));
        assert!(line.contains(CURRENT_VERSION), "{line}");
        assert!(line.contains("feed 9.9.9, newer=true"), "{line}");
        assert!(
            line.contains("this install: deb package; the feed has its package"),
            "{line}"
        );
        let rpm = describe_check(&manifest, true, Some(UpdateKind::Rpm));
        assert!(
            rpm.contains("The update feed has no rpm package"),
            "a missing package must be the logged reason: {rpm}"
        );
        let unknown = describe_check(&manifest, true, None);
        assert!(unknown.contains("an unknown Linux package"), "{unknown}");
    }

    #[test]
    fn a_package_install_tells_the_user_to_finish_and_reopen() {
        for kind in [UpdateKind::Deb, UpdateKind::Rpm] {
            let next = install_next_step(kind);
            assert!(next.contains("Finish the install"), "{next}");
            assert!(next.contains("close and reopen Crafthost"), "{next}");
            assert!(next.contains("servers keep running"), "{next}");
        }
        for kind in [UpdateKind::Windows, UpdateKind::AppImage] {
            let next = install_next_step(kind);
            assert!(next.contains("replaces its own file"), "{next}");
            assert!(next.contains("restarts"), "{next}");
        }
        let android = install_next_step(UpdateKind::Apk);
        assert!(android.contains("Android dialog"), "{android}");
        assert!(android.contains("open Crafthost again"), "{android}");
    }

    #[test]
    fn a_relaunch_flag_is_removed_before_cli_dispatch() {
        let mut args = vec![
            OsString::from(UPDATED_FLAG),
            OsString::from("9.9.9"),
            OsString::from("--help"),
        ];
        assert_eq!(strip_updated_args(&mut args), Some("9.9.9".to_string()));
        assert_eq!(args, [OsString::from("--help")]);
        let mut ordinary = vec![OsString::from("list")];
        assert_eq!(strip_updated_args(&mut ordinary), None);
    }

    #[test]
    fn semver_comparison_table_handles_prefixes_and_prereleases() {
        let cases = [
            ("1.2.3", "1.2.3", false),
            ("1.2.3", "1.2.4", true),
            ("1.2.3", "v1.2.4", true),
            ("v1.2.4", "1.2.3", false),
            ("1.0.0-rc.1", "1.0.0", true),
            ("1.0.0", "1.0.0-rc.1", false),
            ("1.0.0-beta.2", "1.0.0-beta.11", true),
            ("1.0.0+build.1", "1.0.0+build.2", false),
            (" 1.2.3 ", "V2.0.0", true),
        ];
        for (current, candidate, expected) in cases {
            assert_eq!(
                compare_versions(current, candidate),
                Ok(expected),
                "{current} vs {candidate}"
            );
        }
        assert!(parse_version("not-a-version").is_err());
        assert!(parse_version("0.1").is_err());
        assert!(parse_version("v").is_err());
    }

    #[test]
    fn same_version_updates_only_with_a_higher_build_counter() {
        assert_eq!(compare_release("0.4.7", 2, "0.4.7", 3), Ok(true));
        assert_eq!(compare_release("0.4.7", 2, "0.4.7", 2), Ok(false));
        assert_eq!(compare_release("0.4.7", 2, "0.4.7", 1), Ok(false));
        assert_eq!(compare_release("0.4.7", 2, "0.4.7", 0), Ok(false));
        assert_eq!(compare_release("0.4.7", 2, "0.4.8", 0), Ok(true));
        assert_eq!(compare_release("0.4.7", 2, "0.4.6", 9), Ok(false));
        assert_eq!(compare_release("0.4.7", 1, "0.4.7", 2), Ok(true));
    }

    #[test]
    fn beta_versions_sort_in_release_order() {
        assert_eq!(
            compare_release("0.4.8-beta.1", 0, "0.4.8-beta.2", 0),
            Ok(true)
        );
        assert_eq!(
            compare_release("0.4.8-beta.2", 0, "0.4.8-beta.1", 0),
            Ok(false)
        );
        assert_eq!(compare_release("0.4.8-beta.5", 0, "0.4.8", 0), Ok(true));
        assert_eq!(compare_release("0.4.8", 0, "0.4.8-beta.5", 0), Ok(false));
        assert_eq!(compare_release("0.4.7", 2, "0.4.8-beta.1", 0), Ok(true));
        assert_eq!(
            compare_release("0.4.8-beta.5", 0, "0.4.9-beta.1", 0),
            Ok(true)
        );
        assert_eq!(
            compare_release("0.4.8-beta.10", 0, "0.4.8-beta.9", 0),
            Ok(false)
        );
        assert_eq!(
            compare_release("0.4.8-beta.2", 0, "0.4.8-beta.2", 1),
            Ok(true)
        );
    }

    #[test]
    fn the_beta_channel_uses_the_beta_feed_address() {
        assert_eq!(
            manifest_url_for_channel("https://site.test/updates.json", Channel::Stable),
            "https://site.test/updates.json"
        );
        assert_eq!(
            manifest_url_for_channel("https://site.test/updates.json", Channel::Beta),
            "https://site.test/updates.json?channel=beta"
        );
        assert_eq!(
            manifest_url_for_channel("https://site.test/updates.json?x=1", Channel::Beta),
            "https://site.test/updates.json?x=1&channel=beta"
        );
    }

    #[test]
    fn old_preferences_without_a_channel_default_to_stable() {
        let old: Preferences = serde_json::from_str(
            r#"{"skipped_version":"","last_success_version":"","portable_done_version":""}"#,
        )
        .unwrap();
        assert_eq!(old.channel, Channel::Stable);
        let beta = Preferences {
            channel: Channel::Beta,
            ..Default::default()
        };
        let text = serde_json::to_string(&beta).unwrap();
        assert!(text.contains("\"channel\":\"beta\""), "{text}");
        let round: Preferences = serde_json::from_str(&text).unwrap();
        assert_eq!(round.channel, Channel::Beta);
    }

    #[test]
    fn manifest_parses_the_build_counter_and_defaults_to_zero() {
        let json = r#"{"version":"0.4.7","build":2,"download_url":"https://example.com/a.exe","sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","size":1}"#;
        let manifest: UpdateManifest = serde_json::from_str(json).unwrap();
        assert_eq!(manifest.build, 2);
        let legacy = r#"{"version":"0.4.7","download_url":"https://example.com/a.exe","sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","size":1}"#;
        let manifest: UpdateManifest = serde_json::from_str(legacy).unwrap();
        assert_eq!(manifest.build, 0);
    }

    #[test]
    fn the_check_compares_against_the_package_version() {
        assert_eq!(current_version(), env!("CARGO_PKG_VERSION"));
        let bytes = b"same";
        let body = format!(
            r#"{{"version":"{}","download_url":"https://example.com/Crafthost.exe","sha256":"{}","size":1}}"#,
            CURRENT_VERSION,
            minecraft::sha256_hex(bytes)
        )
        .into_bytes();
        let (url, server) = serve(body, "application/json");
        let result = check(&url).unwrap();
        assert!(
            !result.newer,
            "the running version must not look newer than itself"
        );
        server.join().unwrap();

        let mut next = parse_version(CURRENT_VERSION).unwrap();
        next.patch += 1;
        assert!(compare_versions(CURRENT_VERSION, &next.to_string()).unwrap());
    }

    #[test]
    fn manifests_require_https_a_real_hash_and_a_bounded_size() {
        let bytes = b"update";
        let mut good = manifest(
            "9.9.9",
            "https://crafthost.freebuff.site/downloads/Crafthost-9.9.9.exe".into(),
            bytes,
        );
        assert!(validate_manifest_for_kind(&good, Some(UpdateKind::Windows)).is_ok());
        good.download_url = "http://example.com/Crafthost.exe".into();
        assert!(validate_manifest_for_kind(&good, Some(UpdateKind::Windows)).is_err());
        good.download_url = "https://example.com/Crafthost.exe".into();
        good.sha256 = "not-a-hash".into();
        assert!(validate_manifest_for_kind(&good, Some(UpdateKind::Windows)).is_err());
        good.sha256 = minecraft::sha256_hex(bytes);
        good.size = MAX_DOWNLOAD_BYTES + 1;
        assert!(validate_manifest_for_kind(&good, Some(UpdateKind::Windows)).is_err());
    }

    #[test]
    fn android_apk_can_be_larger_than_the_desktop_limit() {
        let mut manifest = download_manifest("9.9.9");
        // The beta.2 APK is 67,862,328 bytes; it must pass the Android limit
        // while the desktop executable keeps the 64 MiB cap.
        let apk = manifest.android.apk.as_mut().unwrap();
        apk.size = 67_862_328;
        assert!(validate_manifest_for_kind(&manifest, Some(UpdateKind::Apk)).is_ok());
        let message = android_update_message("9.9.9", 67_862_328, false);
        assert!(message.contains("64.7 MB"), "{message}");
        assert!(message.contains("160.0 MB"), "{message}");
        assert!(message.contains("package installer"), "{message}");
        assert!(message.contains("SHA-256"), "{message}");
        let downloaded = android_update_message("9.9.9", 67_862_328, true);
        assert!(
            downloaded.contains("downloaded and SHA-256 verified"),
            "{downloaded}"
        );
        assert!(downloaded.contains("64.7 MB"), "{downloaded}");
        let mut desktop_too_big = manifest.clone();
        desktop_too_big.size = MAX_DOWNLOAD_BYTES + 1;
        assert!(validate_manifest_for_kind(&desktop_too_big, Some(UpdateKind::Windows)).is_err());
        let apk = manifest.android.apk.as_mut().unwrap();
        apk.size = MAX_ANDROID_DOWNLOAD_BYTES + 1;
        let error = validate_manifest_for_kind(&manifest, Some(UpdateKind::Apk)).unwrap_err();
        assert!(
            error.contains("accepts Android APKs up to 160.0 MB"),
            "{error}"
        );
        assert!(
            error.contains("Download the APK from the Crafthost site"),
            "{error}"
        );
        // An oversized APK must not block the Windows or Linux update from the
        // same feed; only Android shows the clear APK error.
        assert!(validate_manifest_for_kind(&manifest, Some(UpdateKind::Windows)).is_ok());
        assert!(validate_manifest_for_kind(&manifest, Some(UpdateKind::Deb)).is_ok());
        assert!(validate_manifest_for_kind(&manifest, Some(UpdateKind::Apk)).is_err());
    }

    #[test]
    fn check_reads_a_local_manifest_and_compares_versions() {
        let bytes = b"nothing";
        let body = format!(
            r#"{{"version":"9.9.9","download_url":"https://example.com/Crafthost.exe","sha256":"{}","size":1,"notes":"test"}}"#,
            minecraft::sha256_hex(bytes)
        )
        .into_bytes();
        let (url, server) = serve(body, "application/json");
        let result = check(&url).unwrap();
        assert!(result.newer);
        assert_eq!(result.manifest.version, "9.9.9");
        server.join().unwrap();

        let (bad_url, bad_server) = serve(b"{".to_vec(), "application/json");
        assert!(check(&bad_url).is_err());
        bad_server.join().unwrap();
    }

    #[test]
    fn download_verifies_size_and_hash_and_removes_partial_files_on_mismatch() {
        let dir = scratch("download");
        let bytes = b"verified desktop update payload";
        let (url, server) = serve(bytes.to_vec(), "application/octet-stream");
        let good = manifest("9.9.9", url, bytes);
        let mut progress = Vec::new();
        let cancel = AtomicBool::new(false);
        let staged = download_update_into(&good, &dir, &cancel, &mut |fraction, note| {
            progress.push((fraction, note.to_string()));
        })
        .unwrap();
        assert!(staged.is_file());
        assert_eq!(fs::read(&staged).unwrap(), bytes);
        assert!(progress
            .last()
            .is_some_and(|(fraction, _)| *fraction == 1.0));
        server.join().unwrap();

        let (bad_url, bad_server) = serve(bytes.to_vec(), "application/octet-stream");
        let mut bad = manifest("9.9.9", bad_url, bytes);
        set_selected_hash(&mut bad, &"0".repeat(64));
        let error = download_update_into(&bad, &dir, &cancel, &mut |_, _| {}).unwrap_err();
        assert!(error.contains("SHA-256 mismatch"), "{error}");
        assert!(!staged.exists(), "a rejected update must not remain staged");
        assert!(
            fs::read_dir(&dir)
                .unwrap()
                .flatten()
                .all(|entry| !entry.file_name().to_string_lossy().ends_with(".part")),
            "no partial file may remain"
        );
        bad_server.join().unwrap();
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn sizes_that_do_not_match_the_manifest_are_refused() {
        let dir = scratch("size");
        let bytes = b"short";
        let (url, server) = serve(bytes.to_vec(), "application/octet-stream");
        let mut bad = manifest("9.9.9", url, bytes);
        bump_selected_size(&mut bad);
        let cancel = AtomicBool::new(false);
        let error = download_update_into(&bad, &dir, &cancel, &mut |_, _| {}).unwrap_err();
        assert!(error.contains("manifest says"), "{error}");
        server.join().unwrap();
        assert!(fs::read_dir(&dir).unwrap().flatten().next().is_none());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn the_download_keeps_its_version_but_the_installed_file_is_stable() {
        let dir = scratch("asset-name");
        assert_eq!(
            asset_name("9.9.9"),
            "crafthost-9.9.9-windows-x64.exe",
            "the downloaded asset keeps the release version"
        );
        assert_eq!(
            staged_path_for(&dir, "9.9.9"),
            dir.join("crafthost-9.9.9-windows-x64.exe")
        );
        #[cfg(windows)]
        assert_eq!(
            installed_target(Path::new("crafthost-0.2.1-windows-x64.exe"), "0.2.2"),
            PathBuf::from("crafthost.exe"),
            "PATH always resolves the stable command name"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn old_release_files_are_removed_but_the_current_exe_is_kept() {
        let dir = scratch("release-cleanup");
        let keep = dir.join("crafthost-0.2.2-windows-x64.exe");
        fs::write(&keep, b"current").unwrap();
        for old in [
            "crafthost-0.2.0-windows-x64.exe",
            "crafthost-0.2.1-windows-x64.exe.old",
            "crafthost-0.2.2-windows-x64.exe.new",
        ] {
            fs::write(dir.join(old), b"old").unwrap();
        }
        fs::write(dir.join("readme.txt"), b"keep me").unwrap();

        cleanup_release_files(&dir, &keep);

        assert!(keep.is_file(), "the installed exe must stay");
        assert!(
            dir.join("readme.txt").is_file(),
            "unrelated files must stay"
        );
        assert!(
            !dir.join("crafthost-0.2.0-windows-x64.exe").exists(),
            "an old release exe must be removed"
        );
        assert!(!dir.join("crafthost-0.2.1-windows-x64.exe.old").exists());
        assert!(!dir.join("crafthost-0.2.2-windows-x64.exe.new").exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn helper_mode_is_not_triggered_by_an_ordinary_launch() {
        assert!(run_helper_from_args(std::iter::empty()).is_none());
        assert!(run_helper_from_args([OsString::from("--not-the-helper")]).is_none());
        assert!(run_helper_from_args([OsString::from(HELPER_FLAG)]).is_some());
    }

    #[cfg(windows)]
    #[test]
    fn a_windows_update_installs_the_stable_command_name() {
        let target = Path::new(r"C:\Apps\crafthost-0.3.0-windows-x64.exe");
        assert_eq!(
            installed_target(target, "0.3.1"),
            PathBuf::from(r"C:\Apps\crafthost.exe")
        );
    }

    #[cfg(windows)]
    #[test]
    fn helper_swap_replaces_the_target_and_keeps_the_old_file_as_backup() {
        let dir = scratch("helper-swap");
        let target = dir.join("Crafthost.exe");
        let replacement = dir.join("Crafthost.new");
        let backup = dir.join("Crafthost.old");
        fs::write(&target, b"old executable").unwrap();
        fs::write(&replacement, b"new executable").unwrap();

        replace_executable_retry(&target, &replacement, &backup).unwrap();

        assert_eq!(fs::read(&target).unwrap(), b"new executable");
        assert_eq!(fs::read(&backup).unwrap(), b"old executable");
        assert!(!replacement.exists(), "the sibling is consumed by the swap");
        let _ = fs::remove_dir_all(dir);
    }

    #[cfg(windows)]
    #[test]
    fn windows_path_search_matches_the_install_folder_and_ignores_case_and_quotes() {
        let installed = Path::new(r"C:\Users\me\AppData\Local\Crafthost\crafthost.exe");
        let path = r#"C:\Windows;C:\Tools;"C:\Users\ME\AppData\Local\Crafthost\""#;
        assert!(
            executable_is_in_path(installed, path),
            "the installed folder on PATH must be recognised"
        );
        assert_eq!(
            install_method_for(installed, path, false),
            InstallMethod::Installed
        );
        let portable = Path::new(r"D:\Games\Crafthost\crafthost.exe");
        assert!(!executable_is_in_path(portable, path));
        assert_eq!(
            install_method_for(portable, path, false),
            InstallMethod::Portable
        );
        assert_eq!(
            install_method_for(installed, path, true),
            InstallMethod::Portable,
            "portable.txt always opts out of installed behaviour"
        );
        assert!(
            !executable_is_in_path(installed, r"C:\Users\me\AppData\Local\Other"),
            "a sibling folder must not count as the install folder"
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn unix_path_search_matches_install_folders_and_not_portable_downloads() {
        let installed = Path::new("/usr/bin/crafthost");
        let path = "/usr/local/bin:/usr/bin:/bin";
        assert!(executable_is_in_path(installed, path));
        assert_eq!(
            install_method_for(installed, path, false),
            InstallMethod::Installed
        );
        let local = Path::new("/usr/local/bin/crafthost");
        assert!(executable_is_in_path(local, path));
        let portable = Path::new("/home/alex/Downloads/Crafthost/crafthost");
        assert!(!executable_is_in_path(portable, path));
        assert_eq!(
            install_method_for(portable, path, false),
            InstallMethod::Portable
        );
        assert_eq!(
            install_method_for(installed, path, true),
            InstallMethod::Portable
        );
    }

    #[test]
    fn path_comparison_handles_trailing_slashes_and_canonical_paths() {
        let dir = scratch("path-compare");
        assert!(same_path(&dir, &dir));
        let with_slash = PathBuf::from(format!("{}{}", dir.display(), std::path::MAIN_SEPARATOR));
        assert!(same_path(&dir, &with_slash));
        let other = scratch("path-compare-other");
        assert!(!same_path(&dir, &other));
        let _ = fs::remove_dir_all(dir);
        let _ = fs::remove_dir_all(other);
    }

    #[test]
    fn install_strategy_separates_installed_and_portable_copies() {
        assert_eq!(
            install_strategy(Some(UpdateKind::Windows), InstallMethod::Installed),
            InstallStrategy::SelfReplace
        );
        assert_eq!(
            install_strategy(Some(UpdateKind::Windows), InstallMethod::Portable),
            InstallStrategy::DownloadOnly
        );
        for kind in [UpdateKind::Deb, UpdateKind::Rpm] {
            assert_eq!(
                install_strategy(Some(kind), InstallMethod::Installed),
                InstallStrategy::SystemInstaller
            );
            assert_eq!(
                install_strategy(Some(kind), InstallMethod::Portable),
                InstallStrategy::DownloadOnly
            );
        }
        assert_eq!(
            install_strategy(Some(UpdateKind::AppImage), InstallMethod::Portable),
            InstallStrategy::SelfReplace,
            "an AppImage always replaces itself"
        );
        assert_eq!(
            install_strategy(Some(UpdateKind::Apk), InstallMethod::Portable),
            InstallStrategy::SystemInstaller,
            "Android hands the APK to the package installer"
        );
    }

    #[test]
    fn helper_command_has_the_exact_arguments_for_the_staged_build() {
        let dir = scratch("helper-command");
        let staged = dir.join("crafthost-9.9.9-windows-x64.exe");
        let target = dir.join("crafthost.exe");
        fs::write(&staged, b"new build").unwrap();
        fs::write(&target, b"old build").unwrap();
        let hash = "a".repeat(64);

        let command = helper_command(
            UpdateKind::Windows,
            &staged,
            &target,
            "9.9.9",
            &hash,
            123,
            4242,
        )
        .expect("valid helper command");
        assert_eq!(command.get_program(), staged.as_os_str());
        let args: Vec<String> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            vec![
                HELPER_FLAG.to_string(),
                target.to_string_lossy().into_owned(),
                staged.to_string_lossy().into_owned(),
                "9.9.9".to_string(),
                hash,
                "123".to_string(),
                "4242".to_string(),
            ]
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn helper_command_refuses_invalid_requests_before_starting_a_process() {
        let dir = scratch("helper-invalid");
        let staged = dir.join("staged.exe");
        let target = dir.join("crafthost.exe");
        fs::write(&staged, b"new build").unwrap();
        fs::write(&target, b"old build").unwrap();
        let hash = "b".repeat(64);

        let error =
            helper_command(UpdateKind::Deb, &staged, &target, "9.9.9", &hash, 10, 1).unwrap_err();
        assert!(error.contains("system installer"), "{error}");

        assert!(helper_command(
            UpdateKind::Windows,
            &staged,
            &target,
            "not-a-version",
            &hash,
            10,
            1
        )
        .is_err());
        assert!(helper_command(
            UpdateKind::Windows,
            &staged,
            &target,
            "9.9.9",
            "short",
            10,
            1
        )
        .is_err());
        assert!(
            helper_command(UpdateKind::Windows, &staged, &target, "9.9.9", &hash, 0, 1).is_err()
        );
        let missing = dir.join("missing.exe");
        let error = helper_command(
            UpdateKind::Windows,
            &missing,
            &target,
            "9.9.9",
            &hash,
            10,
            1,
        )
        .unwrap_err();
        assert!(error.contains("missing"), "{error}");
        let error = helper_command(
            UpdateKind::Windows,
            &staged,
            &missing,
            "9.9.9",
            &hash,
            10,
            1,
        )
        .unwrap_err();
        assert!(error.contains("running Crafthost executable"), "{error}");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn helper_start_and_write_errors_explain_permission_problems() {
        let staged = Path::new("/opt/crafthost/crafthost-9.9.9-windows-x64.exe");
        let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        let started = helper_start_error(staged, &denied);
        assert!(started.contains("permission denied"), "{started}");
        assert!(started.contains(&staged.display().to_string()), "{started}");
        let other = std::io::Error::new(std::io::ErrorKind::NotFound, "gone");
        let missing = helper_start_error(staged, &other);
        assert!(missing.contains("gone"), "{missing}");

        let path = Path::new("/usr/local/bin/crafthost");
        let write = update_write_error("replace the update at", path, &denied);
        assert!(write.contains("permission denied"), "{write}");
        assert!(write.contains("Check that your user can write"), "{write}");
        let full = update_write_error(
            "write the update file to",
            path,
            &std::io::Error::other("disk full"),
        );
        assert!(full.contains("disk full"), "{full}");
    }

    #[cfg(windows)]
    #[test]
    fn replace_failure_explains_windows_access_denied() {
        let target = Path::new(r"C:\Program Files\Crafthost\crafthost.exe");
        let message = replace_failure(target, "Access is denied. (os error 5)");
        assert!(message.contains("permission denied"), "{message}");
        assert!(message.contains(&target.display().to_string()), "{message}");
        let other = replace_failure(target, "The process cannot access the file");
        assert!(
            other.contains("could not") || other.contains("Could not"),
            "{other}"
        );
        assert!(other.contains("process cannot access"), "{other}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn appimage_replacement_keeps_the_old_file_as_backup() {
        let dir = scratch("appimage-backup");
        let target = dir.join("Crafthost.AppImage");
        let staged = dir.join(".Crafthost.AppImage.new");
        fs::write(&target, b"old appimage").unwrap();
        fs::write(&staged, b"new appimage").unwrap();

        replace_appimage_files(&target, &staged).unwrap();

        assert_eq!(fs::read(&target).unwrap(), b"new appimage");
        assert_eq!(fs::read(backup_path(&target)).unwrap(), b"old appimage");
        assert!(!staged.exists(), "the verified new file becomes the target");
        let _ = fs::remove_dir_all(dir);
    }
}
