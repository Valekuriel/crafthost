//! Guard against a Windows Firewall prompt from the test binaries.
//!
//! A test process that binds `0.0.0.0` makes Windows Defender Firewall ask the
//! user for network access for `crafthost-<hash>.exe`. Tests must never do that.
//! Only the resource-pack host may bind a wildcard address, only after the
//! owner ticks the network-sharing box, and its lines carry a `firewall:`
//! marker. This test scans the source and fails when a bind outside that one
//! reviewed path uses a wildcard address.

use std::fs;
use std::path::{Path, PathBuf};

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(read) = fs::read_dir(dir) else {
        return;
    };
    for entry in read.flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn no_test_or_app_path_binds_a_non_loopback_address_without_an_explicit_lan_opt_in() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    rust_files(&root.join("src"), &mut files);
    rust_files(&root.join("tests"), &mut files);

    let wildcards = [
        "0.0.0.0",
        "[0, 0, 0, 0]",
        "Ipv4Addr::UNSPECIFIED",
        "Ipv6Addr::UNSPECIFIED",
    ];
    let mut problems = Vec::new();
    for path in files {
        let text = fs::read_to_string(&path).unwrap_or_default();
        let lines: Vec<&str> = text.lines().collect();
        for (index, line) in lines.iter().enumerate() {
            if !(line.contains("TcpListener::bind")
                || line.contains("UdpSocket::bind")
                || line.contains("::bind("))
            {
                continue;
            }
            let start = index.saturating_sub(6);
            let end = (index + 6).min(lines.len());
            let window = lines[start..end].join(" ");
            if !wildcards.iter().any(|pattern| window.contains(pattern)) {
                continue;
            }
            let is_test_file = path.starts_with(root.join("tests"));
            if is_test_file || !window.contains("firewall:") {
                problems.push(format!("{}:{}: {}", path.display(), index + 1, line.trim()));
            }
        }
    }

    assert!(
        problems.is_empty(),
        "a wildcard listen address would make Windows Firewall ask the user for \
         network access. Use 127.0.0.1 or ::1 in tests, and mark the one reviewed \
         LAN path in src/pack_host.rs with `firewall:`:\n{}",
        problems.join("\n")
    );
}
