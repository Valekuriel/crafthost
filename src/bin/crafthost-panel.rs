//! Headless Crafthost web panel.
//!
//! This binary only listens after the owner starts it explicitly. It binds
//! `127.0.0.1` on the chosen port and serves the web panel over HTTPS with the
//! panel's self-signed certificate. The desktop app never starts it.

use std::net::IpAddr;
use std::path::PathBuf;

use crafthost::panel_web::{start_panel_with_bind, validate_port, DEFAULT_PORT};

const HELP: &str = "\
Crafthost panel - local HTTPS web panel

Usage:
  crafthost-panel [options]

Options:
  --port <port>       Listen on <bind>:<port> (default: 8443)
  --bind <ip>         Listen on this LAN address for phone or tunnel access
  --data-dir <dir>    Use a Crafthost data folder instead of the default
  --help, -h          Show this help
  --version, -V       Show the Crafthost version

The panel listens on 127.0.0.1 by default and serves HTTPS with a self-signed
certificate kept in the data folder. Start it on purpose; it never runs at
app launch or sign-in.

For access from a phone on the same network, first start on 127.0.0.1, create
an access token under Your account, stop the panel, then start it again with
--bind and the computer's LAN address. Without a token the panel refuses a
non-loopback bind and rejects external requests. Wildcard binds are refused.
";

fn main() {
    let mut port = DEFAULT_PORT;
    let mut bind: Option<IpAddr> = None;
    let mut data_dir: Option<PathBuf> = None;
    let mut args = std::env::args().skip(1);

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => {
                print!("{HELP}");
                return;
            }
            "--version" | "-V" => {
                println!("Crafthost panel {}", crafthost::version::VERSION);
                return;
            }
            "--port" => {
                let Some(value) = args.next() else {
                    eprintln!("Missing value for --port.\n\n{HELP}");
                    std::process::exit(2);
                };
                let parsed = match value.parse::<u16>() {
                    Ok(port) if validate_port(port).is_ok() => port,
                    _ => {
                        eprintln!("Invalid port: {value}. Use a number from 1 to 65535.");
                        std::process::exit(2);
                    }
                };
                port = parsed;
            }
            "--bind" => {
                let Some(value) = args.next() else {
                    eprintln!("Missing value for --bind.\n\n{HELP}");
                    std::process::exit(2);
                };
                let parsed = match value.parse::<IpAddr>() {
                    Ok(ip) if !ip.is_unspecified() && !ip.is_multicast() => ip,
                    _ => {
                        eprintln!(
                            "Invalid bind address: {value}. Use one specific IPv4 or IPv6 address of this computer."
                        );
                        std::process::exit(2);
                    }
                };
                bind = Some(parsed);
            }
            "--data-dir" => {
                let Some(value) = args.next() else {
                    eprintln!("Missing value for --data-dir.\n\n{HELP}");
                    std::process::exit(2);
                };
                data_dir = Some(PathBuf::from(value));
            }
            other => {
                eprintln!("Unknown option: {other}\n\n{HELP}");
                std::process::exit(2);
            }
        }
    }

    let dir = data_dir.unwrap_or_else(crafthost::model::data_dir);
    match start_panel_with_bind(dir, port, bind) {
        Ok(server) => {
            let scope = if server.local_addr().ip().is_loopback() {
                "loopback only"
            } else {
                "access token required for external clients"
            };
            println!(
                "Crafthost panel {} is listening on {} ({}).",
                crafthost::version::VERSION,
                server.url(),
                scope
            );
            println!("Press Ctrl+C to stop.");
            server.wait_forever();
        }
        Err(error) => {
            eprintln!("{}", start_error(&error));
            std::process::exit(1);
        }
    }
}

fn start_error(error: &str) -> String {
    format!(
        "Crafthost panel could not start: {}",
        crafthost::redact::text(error)
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn startup_errors_mask_secrets_and_home_user_names() {
        let line = super::start_error(
            "could not read C:\\Users\\Joris\\AppData\\cert.pem: token=abc123secret password=hunter2",
        );
        for secret in ["Joris", "abc123secret", "hunter2"] {
            assert!(!line.contains(secret), "{secret:?} leaked in {line:?}");
        }
        assert!(line.contains("[home]") && line.contains("[redacted]"));
    }
}
