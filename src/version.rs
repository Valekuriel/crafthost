//! Single source for the application version and network identities.
//!
//! `Cargo.toml` owns the release number; `env!("CARGO_PKG_VERSION")` expands it
//! at compile time, so there is no second hand-copied version anywhere.

/// Bare application version, e.g. `1.2.3`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Release build counter for the current version, e.g. `0.4.7+2`. The app keeps
/// showing the bare version; the updater uses the counter to notice a newer
/// build of the same version. The Android Gradle build reads this value from
/// `src/version.rs` and adds it to its version code.
pub const BUILD: u32 = 2;

/// Full release label with the build counter, e.g. `0.4.7+2`.
pub fn build_label() -> String {
    format!("{VERSION}+{BUILD}")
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
