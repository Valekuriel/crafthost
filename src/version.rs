//! Single source for the application version and network identities.
//!
//! `Cargo.toml` owns the release number; `env!("CARGO_PKG_VERSION")` expands it
//! at compile time, so there is no second hand-copied version anywhere.

/// Bare application version, e.g. `1.2.3`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Release build counter for the current version, e.g. `0.4.7+2`. The app keeps
/// showing the bare version; the updater uses the counter to notice a newer
/// build of the same version. Beta builds use the pre-release suffix in
/// `VERSION` instead and keep this counter at 0. The Android Gradle build reads
/// this value from `src/version.rs` and adds it to its version code.
pub const BUILD: u32 = 0;

/// True for a pre-release build such as `0.4.8-beta.1`. The UI shows a Beta
/// badge beside the version so test builds are easy to recognise.
pub fn is_prerelease() -> bool {
    VERSION.contains('-')
}

/// True for a pre-release version string, including a leading `v`.
pub fn is_prerelease_str(version: &str) -> bool {
    let version = version.trim();
    let version = version
        .strip_prefix('v')
        .or_else(|| version.strip_prefix('V'))
        .unwrap_or(version);
    version.contains('-')
}

/// Full release label with the build counter, e.g. `0.4.7+2`. A beta build
/// already has its pre-release label, so no `+0` is appended.
pub fn build_label() -> String {
    let build = BUILD;
    if build > 0 {
        format!("{VERSION}+{build}")
    } else {
        VERSION.to_string()
    }
}

/// The running release as the updater compares it: package version and build.
pub fn current_build() -> u32 {
    BUILD
}

/// Public project page. Modrinth asks API clients to identify themselves with
/// the app name and a place where the owner can be reached.
pub const PROJECT_URL: &str = "https://github.com/Valekuriel/crafthost";

/// User-Agent for Crafthost's catalog and metadata requests.
pub const USER_AGENT: &str = concat!(
    "Crafthost/",
    env!("CARGO_PKG_VERSION"),
    " (Minecraft server manager)"
);

/// User-Agent for the Modrinth v2 API, as its rules ask: app name, version and
/// the project URL.
pub const MODRINTH_USER_AGENT: &str = concat!(
    "Crafthost/",
    env!("CARGO_PKG_VERSION"),
    " (+https://github.com/Valekuriel/crafthost)"
);

/// User-Agent for browser-like server software endpoints (BuildTools, etc.).
pub const BROWSER_USER_AGENT: &str = concat!(
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Crafthost/",
    env!("CARGO_PKG_VERSION")
);

/// User-Agent for the release-manifest and update download requests.
pub const UPDATER_USER_AGENT: &str = concat!("Crafthost-Updater/", env!("CARGO_PKG_VERSION"));

/// User-Agent for playit.gg setup and agent API requests.
pub const PLAYIT_USER_AGENT: &str = concat!(
    "Crafthost/",
    env!("CARGO_PKG_VERSION"),
    " (playit.gg agent setup)"
);

/// Version string sent in playit's claim request.
pub const PLAYIT_CLAIM_VERSION: &str = concat!("Crafthost ", env!("CARGO_PKG_VERSION"));

/// One-line identity for `--version` and release smoke checks.
pub fn version_line() -> String {
    format!("Crafthost {VERSION}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prerelease_versions_are_recognised_from_the_package_version() {
        assert_eq!(is_prerelease(), VERSION.contains('-'));
        assert!(is_prerelease_str("0.4.8-beta.1"));
        assert!(is_prerelease_str("v0.4.8-beta.5"));
        assert!(!is_prerelease_str("0.4.8"));
        assert!(!is_prerelease_str("0.4.7+2"));
        assert!(!build_label().contains("+0"));
    }

    #[test]
    fn network_identity_uses_the_package_version() {
        assert_eq!(VERSION, env!("CARGO_PKG_VERSION"));
        assert!(USER_AGENT.contains(env!("CARGO_PKG_VERSION")));
        assert!(BROWSER_USER_AGENT.ends_with(env!("CARGO_PKG_VERSION")));
        assert!(UPDATER_USER_AGENT.ends_with(env!("CARGO_PKG_VERSION")));
        assert!(PLAYIT_USER_AGENT.contains(env!("CARGO_PKG_VERSION")));
        assert!(PLAYIT_CLAIM_VERSION.ends_with(env!("CARGO_PKG_VERSION")));
        assert_eq!(
            version_line(),
            format!("Crafthost {}", env!("CARGO_PKG_VERSION"))
        );
    }
}
