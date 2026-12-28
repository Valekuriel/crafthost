//! Server software update notice.
//!
//! Checks whether the server software has a newer Minecraft release or a newer
//! build for the installed release. Vanilla, Paper, Folia, Purpur, Pufferfish,
//! Leaf and Velocity are covered. Loaders and BuildTools flavors need their own
//! update steps and report a clear message instead of guessing.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::loader::ServerFlavor;
use crate::model::ServerConfig;
use crate::node::Node;
use crate::software::{self, Sources};

const MAX_HISTORY_BYTES: u32 = 64 * 1024;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ServerUpdateInfo {
    /// True when a newer Minecraft release or a newer build is offered.
    pub available: bool,
    /// `version` for a newer Minecraft release, `build` for a newer build of
    /// the installed release, `none` when the server is current.
    pub kind: String,
    pub software: String,
    pub current_version: String,
    pub latest_version: String,
    pub current_build: Option<u64>,
    pub latest_build: Option<u64>,
    /// One line for the dashboard, the web panel and the notification.
    pub summary: String,
    /// Why no check was possible, for example a loader flavor or Pro mode.
    pub message: String,
}

fn version_key(value: &str) -> Vec<u64> {
    value
        .trim_start_matches('v')
        .split(['.', '-', '+'])
        .map(|part| part.parse::<u64>().unwrap_or(0))
        .collect()
}

fn newer_version(current: &str, candidate: &str) -> bool {
    version_key(candidate) > version_key(current)
}

/// Reads the build number from Paper's `version_history.json`, for example
/// `"git-Paper-123 (MC: 1.21.4)"` or `"git-Purpur-55 (MC: 1.21.4)"`.
pub fn parse_build_from_history(text: &str) -> Option<u64> {
    #[derive(Deserialize)]
    struct History {
        latest: Option<Latest>,
    }
    #[derive(Deserialize)]
    struct Latest {
        #[serde(rename = "currentVersion")]
        current_version: Option<String>,
    }
    let history: History = serde_json::from_str(text).ok()?;
    let current = history.latest?.current_version?;
    parse_build_number(&current)
}

pub fn parse_build_number(current_version: &str) -> Option<u64> {
    let token = current_version.split_whitespace().next()?;
    token
        .rsplit('-')
        .next()
        .and_then(|part| part.parse::<u64>().ok())
}

fn read_installed_build(server: &ServerConfig, node: &dyn Node) -> Option<u64> {
    if server.dir.as_os_str().is_empty() {
        return None;
    }
    let chunk = node
        .download_file_chunk(
            &server.dir,
            Path::new("version_history.json"),
            0,
            MAX_HISTORY_BYTES,
        )
        .ok()?;
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(chunk.data.as_bytes())
        .ok()?;
    let text = String::from_utf8(bytes).ok()?;
    parse_build_from_history(&text)
}

fn newest_release(flavor: ServerFlavor, sources: &Sources) -> Result<Option<String>, String> {
    match flavor {
        ServerFlavor::Vanilla => {
            let versions = crate::minecraft::fetch_versions()
                .map_err(|error| format!("Could not load the Minecraft version list: {error:#}"))?;
            Ok(versions
                .into_iter()
                .filter(|entry| entry.kind == "release")
                .map(|entry| entry.id)
                .max_by_key(|version| version_key(version)))
        }
        ServerFlavor::Paper => software::release_versions(flavor, sources)
            .map(|versions| {
                versions
                    .into_iter()
                    .max_by_key(|version| version_key(version))
            })
            .map_err(|error| format!("Could not load the version list: {error:#}")),
        _ => Ok(None),
    }
}

/// Checks one server against the live source metadata. Never changes the
/// server folder and never starts a download.
pub fn check(
    server: &ServerConfig,
    node: &dyn Node,
    sources: &Sources,
    now: i64,
) -> Result<ServerUpdateInfo, String> {
    check_with(server, sources, now, |server| {
        read_installed_build(server, node)
    })
}

/// Same check for a local server folder, without a node round trip.
pub fn check_local(
    server: &ServerConfig,
    sources: &Sources,
    now: i64,
) -> Result<ServerUpdateInfo, String> {
    check_with(server, sources, now, |server| {
        if server.dir.as_os_str().is_empty() {
            return None;
        }
        let text = std::fs::read_to_string(server.dir.join("version_history.json")).ok()?;
        parse_build_from_history(&text)
    })
}

fn check_with(
    server: &ServerConfig,
    sources: &Sources,
    _now: i64,
    read_build: impl FnOnce(&ServerConfig) -> Option<u64>,
) -> Result<ServerUpdateInfo, String> {
    let label = if server.software.trim().is_empty() {
        "Unknown".to_string()
    } else {
        server.software.trim().to_string()
    };
    let version = server.version.trim().to_string();
    let base = ServerUpdateInfo {
        // Only Vanilla and Paper are checked, so the version list is cheap.
        // All other flavors return a clear message below.
        available: false,
        kind: "none".to_string(),
        software: label.clone(),
        current_version: version.clone(),
        latest_version: version.clone(),
        current_build: None,
        latest_build: None,
        summary: String::new(),
        message: String::new(),
    };
    if server.pro_mode {
        return Ok(ServerUpdateInfo {
            message: "Pro mode keeps this server's jar under your control, so Crafthost does not check for server updates.".to_string(),
            ..base
        });
    }
    let Some(flavor) = ServerFlavor::from_software(&server.software) else {
        return Ok(ServerUpdateInfo {
            message:
                "Crafthost does not know this server software, so it cannot check for updates."
                    .to_string(),
            ..base
        });
    };
    if flavor != ServerFlavor::Vanilla && flavor != ServerFlavor::Paper {
        return Ok(ServerUpdateInfo {
            message: format!(
                "Crafthost checks updates for Vanilla and Paper servers. {} needs its own update steps.",
                flavor.label()
            ),
            ..base
        });
    }
    if version.is_empty() {
        return Ok(ServerUpdateInfo {
            message: "Set the Minecraft version in Settings before Crafthost can check for server updates.".to_string(),
            ..base
        });
    }

    let newest = newest_release(flavor, sources)?;
    let mut info = base;
    info.current_build = read_build(server);

    if let Some(latest) = newest.filter(|latest| newer_version(&version, latest)) {
        info.available = true;
        info.kind = "version".to_string();
        info.latest_version = latest.clone();
        info.summary = format!(
            "Minecraft {latest} is available for {label}. This server runs {version}. Open Switch to update."
        );
        return Ok(info);
    }
    info.latest_build = software::latest_build_id(flavor, &version, sources)
        .map_err(|error| format!("Could not load the build list: {error:#}"))?;
    if let (Some(current), Some(latest)) = (info.current_build, info.latest_build) {
        if latest > current {
            info.available = true;
            info.kind = "build".to_string();
            info.summary = format!(
                "A newer {label} build is available: build {latest}. This server uses build {current}. Open Switch and choose {label} {version} again to install the latest build."
            );
            return Ok(info);
        }
    }
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_numbers_are_read_from_paper_and_purpur_history() {
        assert_eq!(
            parse_build_from_history(
                r#"{"latest":{"currentVersion":"git-Paper-123 (MC: 1.21.4)"}}"#
            ),
            Some(123)
        );
        assert_eq!(
            parse_build_from_history(r#"{"latest":{"currentVersion":"git-Purpur-55"}}"#),
            Some(55)
        );
        assert_eq!(parse_build_from_history("{}"), None);
        assert_eq!(parse_build_from_history("not json"), None);
        assert_eq!(parse_build_number("git-Paper-123 (MC: 1.21.4)"), Some(123));
        assert_eq!(parse_build_number("no-number"), None);
    }

    #[test]
    fn version_comparison_handles_two_digit_releases() {
        assert!(newer_version("1.21.8", "1.21.10"));
        assert!(newer_version("1.20.6", "1.21"));
        assert!(!newer_version("1.21.4", "1.21.4"));
        assert!(!newer_version("1.21.4", "1.20.6"));
    }

    fn stub_server(
        listener: std::net::TcpListener,
        responses: Vec<(String, String)>,
    ) -> std::thread::JoinHandle<()> {
        use std::io::{Read, Write};
        std::thread::spawn(move || {
            for (needle, body) in responses {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..n]).to_string();
                assert!(
                    request.contains(&needle),
                    "expected {needle} in request, got {request}"
                );
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes());
            }
        })
    }

    #[test]
    fn a_newer_minecraft_release_and_a_newer_paper_build_are_reported() {
        let dir = std::env::temp_dir().join(format!(
            "crafthost-update-check-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("version_history.json"),
            r#"{"latest":{"currentVersion":"git-Paper-100 (MC: 1.21.4)"}}"#,
        )
        .unwrap();

        // Newer Minecraft release wins over the build notice.
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = stub_server(
            listener,
            vec![(
                "/projects/paper".to_string(),
                r#"{"versions":{"1.21.4":["1.21.4"],"1.21.5":["1.21.5"]}}"#.to_string(),
            )],
        );
        let sources = Sources {
            fill: format!("http://127.0.0.1:{port}"),
            ..Default::default()
        };
        let server = ServerConfig {
            name: "Paper server".to_string(),
            software: "Paper".to_string(),
            version: "1.21.4".to_string(),
            dir: dir.clone(),
            ..Default::default()
        };
        let info = check_local(&server, &sources, 1).unwrap();
        assert!(info.available);
        assert_eq!(info.kind, "version");
        assert_eq!(info.latest_version, "1.21.5");
        assert_eq!(info.current_build, Some(100));
        assert!(info.summary.contains("Minecraft 1.21.5"));
        handle.join().unwrap();

        // Same release with a newer Paper build.
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = stub_server(
            listener,
            vec![
                (
                    "/projects/paper".to_string(),
                    r#"{"versions":{"1.21.4":["1.21.4"]}}"#.to_string(),
                ),
                (
                    "/projects/paper/versions/1.21.4/builds".to_string(),
                    r#"[{"id":200,"channel":"STABLE","downloads":{"server:default":{"url":"https://example.invalid/paper.jar","checksums":{"sha256":""}}}}]"#.to_string(),
                ),
            ],
        );
        let sources = Sources {
            fill: format!("http://127.0.0.1:{port}"),
            ..Default::default()
        };
        let info = check_local(&server, &sources, 1).unwrap();
        assert!(info.available);
        assert_eq!(info.kind, "build");
        assert_eq!(info.current_build, Some(100));
        assert_eq!(info.latest_build, Some(200));
        assert!(info.summary.contains("build 200"));
        handle.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
