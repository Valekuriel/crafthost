//! Node-side Modrinth installation.
//!
//! The panel sends only the project, version and install options. The node
//! resolves the version against Modrinth, downloads the archive to a temporary
//! file, validates it and moves it into the server folder.

use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::content_install::{self, InstallContentKind};
use crate::content_source;
use crate::minecraft;
use crate::node::protocol::{ModrinthInstallRequest, ModrinthInstallResult};

fn allowed_download_url(url: &str) -> bool {
    let url = url.trim();
    url.starts_with("https://")
        || url.starts_with("http://127.0.0.1:")
        || url.starts_with("http://localhost:")
        || url.starts_with("http://[::1]:")
}

fn allowed_api_base(base: &str) -> bool {
    let base = base.trim();
    base.starts_with("https://")
        || base.starts_with("http://127.0.0.1:")
        || base.starts_with("http://localhost:")
        || base.starts_with("http://[::1]:")
}

/// Downloads and installs one Modrinth version on this node. Progress runs from
/// 0.0 to 1.0; cancellation stops the download and removes the temporary file.
pub fn install_modrinth(
    request: &ModrinthInstallRequest,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<ModrinthInstallResult, String> {
    if !request.kind.can_install_to_server() && request.kind != InstallContentKind::Modpacks {
        return Err(format!(
            "{} is client-side and has no server install folder.",
            request.kind.folder_label("")
        ));
    }
    let slug = request.slug.trim();
    let version_id = request.version_id.trim();
    if slug.is_empty() || version_id.is_empty() {
        return Err("Choose a Modrinth project and version first.".to_string());
    }
    let api_base = request.api_base.trim().trim_end_matches('/');
    if !allowed_api_base(api_base) {
        return Err("Modrinth returned an address that is not secure.".to_string());
    }
    progress(0.02, "Reading Modrinth versions");
    let versions = content_source::project_versions(api_base, slug)
        .map_err(|error| format!("Could not read Modrinth versions: {error:#}"))?;
    let version = versions
        .into_iter()
        .find(|version| version.id == version_id)
        .ok_or_else(|| "That version is no longer listed on Modrinth. Search again.".to_string())?;
    let file = version
        .files
        .iter()
        .find(|file| file.primary)
        .or_else(|| version.files.first())
        .cloned()
        .ok_or_else(|| "That Modrinth version has no downloadable file.".to_string())?;
    if !allowed_download_url(&file.url) {
        return Err("Modrinth returned a download address that is not secure.".to_string());
    }
    let file_name = content_install::sanitize_install_name(&file.filename)?;
    let world = if request.kind == InstallContentKind::DataPacks {
        crate::minecraft::Properties::load(&request.server_dir)
            .level_name()
            .to_string()
    } else {
        String::new()
    };
    // Android has no shared writable /tmp, so downloads use the app's own
    // scratch folder through platform::temp_dir there.
    let temp_root = crate::platform::temp_dir().join(format!(
        "crafthost-node-content-{}-{}.tmp",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    fs::create_dir_all(&temp_root)
        .map_err(|error| format!("Could not prepare the download: {error}"))?;
    let source = temp_root.join(&file_name);
    let result = (|| {
        progress(0.05, &format!("Downloading {file_name}"));
        minecraft::download_to_limited_cancellable(
            &file.url,
            &source,
            Some(content_install::MAX_INSTALL_BYTES),
            cancel,
            &mut |fraction, note| progress(0.05 + fraction * 0.8, note),
        )
        .map_err(|error| format!("Download failed for {file_name}: {error:#}"))?;
        if cancel.load(Ordering::Relaxed) {
            return Err("Install cancelled.".to_string());
        }
        progress(0.9, &format!("Installing {file_name}"));
        if request.kind == InstallContentKind::Modpacks {
            let mut download = |url: &str, target: &std::path::Path| {
                if !crate::mrpack::is_allowed_download_url(url) {
                    return Err(
                        "the modpack returned a download address that is not secure".to_string()
                    );
                }
                minecraft::download_to_limited_cancellable(
                    url,
                    target,
                    Some(content_install::MAX_INSTALL_BYTES),
                    cancel,
                    &mut |_, _| {},
                )
                .map_err(|error| format!("{error:#}"))
            };
            crate::mrpack::install_mrpack(
                &source,
                &request.server_dir,
                request.overwrite,
                cancel,
                &mut |fraction, note| progress(0.9 + fraction * 0.05, note),
                &mut download,
            )?;
            return Ok(ModrinthInstallResult {
                installed: format!("{slug} {}", version.version_number),
                folder: "server folder".to_string(),
                file_name: file_name.clone(),
                version_number: version.version_number,
            });
        }
        let target = content_install::install_file(
            &source,
            &request.server_dir,
            request.kind,
            &world,
            &file_name,
            request.overwrite,
        )?;
        let folder = target
            .parent()
            .and_then(|parent| parent.strip_prefix(&request.server_dir).ok())
            .map(|path| path.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        Ok(ModrinthInstallResult {
            installed: format!("{slug} {}", version.version_number),
            folder,
            file_name: file_name.clone(),
            version_number: version.version_number,
        })
    })();
    let _ = fs::remove_dir_all(&temp_root);
    if result.is_ok() {
        progress(1.0, &format!("Installed {file_name}"));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::path::PathBuf;
    use std::time::Duration;

    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "crafthost-node-content-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn stub(downloads: usize) -> (String, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let jar = b"PK\x03\x04node-test-plugin".to_vec();
        let version_body = format!(
            r#"[{{"id":"ver-1","name":"Release 1.0","version_number":"1.0","version_type":"release","game_versions":["1.21.4"],"loaders":["paper"],"date_published":"2026-01-01T00:00:00Z","environment":"server_only","files":[{{"url":"http://127.0.0.1:{port}/files/plugin.jar","filename":"node-plugin.jar","primary":true,"size":{}}}]}}]"#,
            jar.len()
        );
        let handle = std::thread::spawn(move || {
            for index in 0..downloads {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut request = Vec::new();
                let mut buffer = [0u8; 4096];
                loop {
                    let read = stream.read(&mut buffer).unwrap_or(0);
                    if read == 0 {
                        break;
                    }
                    request.extend_from_slice(&buffer[..read]);
                    if request.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                }
                let path = String::from_utf8_lossy(&request)
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("")
                    .to_string();
                let (status, content_type, body): (u16, &str, Vec<u8>) =
                    if path.starts_with("/project/test-plugin/version") {
                        (200, "application/json", version_body.as_bytes().to_vec())
                    } else if path == "/files/plugin.jar" && index == downloads - 1 {
                        (200, "application/java-archive", jar.clone())
                    } else {
                        (404, "application/json", b"{}".to_vec())
                    };
                let head = format!(
                    "HTTP/1.1 {status} Stub\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
                let _ = stream.flush();
            }
        });
        (format!("http://127.0.0.1:{port}"), handle)
    }

    #[test]
    fn downloads_and_installs_a_plugin_into_the_server_plugins_folder() {
        let root = scratch("plugin");
        let server = root.join("server");
        fs::create_dir_all(&server).unwrap();
        let (base, handle) = stub(2);
        let request = ModrinthInstallRequest {
            server_dir: server.clone(),
            kind: InstallContentKind::Plugins,
            slug: "test-plugin".to_string(),
            version_id: "ver-1".to_string(),
            overwrite: false,
            api_base: base,
        };
        let mut stages = Vec::new();
        let result = install_modrinth(&request, &AtomicBool::new(false), &mut |fraction, note| {
            stages.push((fraction, note.to_string()))
        })
        .unwrap();
        assert_eq!(result.installed, "test-plugin 1.0");
        assert_eq!(result.folder, "plugins");
        assert_eq!(result.file_name, "node-plugin.jar");
        assert_eq!(
            fs::read(server.join("plugins").join("node-plugin.jar")).unwrap(),
            b"PK\x03\x04node-test-plugin"
        );
        assert_eq!(stages.last().unwrap().0, 1.0);
        handle.join().unwrap();

        let _ = fs::remove_dir_all(root);
    }
}
