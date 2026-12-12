//! Windows Firewall setup for the Java runtime a server is launched with.
//!
//! Windows asks whether `java.exe` may accept connections whenever it listens
//! without an existing rule. Creating that rule needs administrator approval, so
//! Crafthost asks once, before Java starts, and then reuses the rule.
//!
//! Linux distributions use different firewall tools. Crafthost never starts a
//! firewall command there; the UI names the TCP port the owner must allow.

use std::path::Path;

#[cfg(windows)]
use std::process::{Command, Stdio};

/// Stable, path-specific display name. A rule for an old Java build must not be
/// mistaken for a rule for the runtime selected today.
pub fn rule_name(java: &Path) -> String {
    let key = java.to_string_lossy().to_lowercase();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in key.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("Crafthost Java ({hash:016x})")
}

/// The `netsh` arguments used by the elevated helper. Kept here so the quoting
/// can be checked without starting an elevated process.
pub fn netsh_add_args(java: &Path) -> String {
    format!(
        "advfirewall firewall add rule name=\"{}\" dir=in action=allow program=\"{}\" protocol=TCP enable=yes profile=any",
        rule_name(java),
        java.display()
    )
}

/// The delete counterpart. Deleting a server removes the exact rule Crafthost
/// added for its Java runtime; it never changes unrelated firewall rules.
pub fn netsh_delete_args(java: &Path) -> String {
    format!(
        "advfirewall firewall delete rule name=\"{}\"",
        rule_name(java)
    )
}

/// The fixed PowerShell helper. The Java path and rule name travel in
/// environment variables, so nothing from the filesystem is interpolated into
/// the script itself.
pub const ELEVATION_SCRIPT: &str = r#"$ErrorActionPreference = 'Stop'
$netshArgs = $env:CRAFTHOST_NETSH_ARGS
if (-not $netshArgs) { exit 2 }
$netsh = Join-Path $env:SystemRoot 'System32\netsh.exe'
$p = Start-Process -FilePath $netsh -ArgumentList $netshArgs -Verb RunAs -WindowStyle Hidden -Wait -PassThru
exit $p.ExitCode
"#;

/// Read-only COM check for any enabled inbound allow rule that already covers
/// this executable on the active network profile. It also finds the rules
/// Windows itself creates when the user allows a Java prompt, so Crafthost does
/// not nag about a runtime Windows already permits.
#[cfg(windows)]
const DETECTION_SCRIPT: &str = r#"$ErrorActionPreference = 'Stop'
$java = $env:CRAFTHOST_JAVA
if (-not $java) { exit 2 }
$policy = New-Object -ComObject HNetCfg.FwPolicy2
$current = [int]$policy.CurrentProfileTypes
foreach ($rule in $policy.Rules) {
    if ($rule.ApplicationName -ieq $java -and
        $rule.Direction -eq 1 -and
        $rule.Action -eq 1 -and
        $rule.Enabled -and
        ($rule.Protocol -eq 6 -or $rule.Protocol -eq 256) -and
        $rule.LocalPorts -eq '*' -and
        (($rule.Profiles -band $current) -ne 0)) {
        exit 0
    }
}
exit 1
"#;

/// Exact display-name check used before deletion. Unlike the broader check
/// above, this must only find a rule Crafthost itself named; Windows-created
/// Java rules are not ours to remove.
#[cfg(windows)]
const NAMED_RULE_SCRIPT: &str = r#"$ErrorActionPreference = 'Stop'
$name = $env:CRAFTHOST_RULE_NAME
if (-not $name) { exit 2 }
$policy = New-Object -ComObject HNetCfg.FwPolicy2
foreach ($rule in $policy.Rules) {
    if ($rule.DisplayName -ieq $name) { exit 0 }
}
exit 1
"#;

/// Whether an allow rule for this executable already exists. On platforms
/// without Windows Firewall there is nothing to ask about.
#[cfg(windows)]
pub fn rule_installed(java: &Path) -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    // Ask the firewall policy object directly: `netsh show rule name=` succeeds
    // even for a disabled rule or one for another profile, which would skip the
    // question while Windows still prompts. The result is not cached, so a rule
    // that is disabled or removed later is noticed on the next Start.
    Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            DETECTION_SCRIPT,
        ])
        .env("CRAFTHOST_JAVA", java)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

#[cfg(not(windows))]
pub fn rule_installed(_java: &Path) -> bool {
    true
}

#[cfg(windows)]
fn named_rule_installed(java: &Path) -> Result<bool, String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            NAMED_RULE_SCRIPT,
        ])
        .env("CRAFTHOST_RULE_NAME", rule_name(java))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|error| format!("could not check the Java firewall rule: {error}"))?;
    if output.status.success() {
        return Ok(true);
    }
    if output.status.code() == Some(1) {
        return Ok(false);
    }
    Err(format!(
        "could not check the Java firewall rule (PowerShell exit {})",
        output.status.code().unwrap_or(-1)
    ))
}

/// Debug-only helper used by the integration test to exercise a real nonzero
/// helper exit without opening UAC. It is never selected in release builds.
#[cfg(all(windows, debug_assertions))]
const ELEVATION_FAILURE_SCRIPT: &str = r#"$ErrorActionPreference = 'Stop'
$netshArgs = $env:CRAFTHOST_NETSH_ARGS
if (-not $netshArgs) { exit 2 }
if ($env:CRAFTHOST_TEST_FORCE_FIREWALL_FAILURE) { exit 3 }
exit 3
"#;

#[cfg(windows)]
fn elevation_script() -> &'static str {
    #[cfg(debug_assertions)]
    if std::env::var_os("CRAFTHOST_TEST_FORCE_FIREWALL_FAILURE").is_some() {
        return ELEVATION_FAILURE_SCRIPT;
    }
    ELEVATION_SCRIPT
}

/// Adds the inbound allow rule for `java` on every network profile. Windows
/// shows its administrator prompt once; a cancellation or a refused rule is
/// reported so the caller can start without a rule instead. On success this is
/// the helper's exit code (0).
#[cfg(windows)]
fn run_elevated_netsh(args: &str) -> Result<i32, String> {
    use std::os::windows::process::CommandExt;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    // The helper is fixed text; no path or user data is interpolated into it.
    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            elevation_script(),
        ])
        .env("CRAFTHOST_NETSH_ARGS", args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|err| format!("could not ask Windows for approval: {err}"))?;
    Ok(output.status.code().unwrap_or(-1))
}

#[cfg(windows)]
pub fn allow_java(java: &Path) -> Result<u32, String> {
    let code = run_elevated_netsh(&netsh_add_args(java))?;
    if code != 0 {
        return Err(format!(
            "Windows did not add the firewall rule (helper exit {code}). Administrator \
             approval may have been cancelled, so Windows Firewall may still ask about Java."
        ));
    }
    if !rule_installed(java) {
        return Err(
            "The firewall rule was requested but Windows does not report it. Windows Firewall \
             may still ask about Java."
                .to_string(),
        );
    }
    Ok(code as u32)
}

#[cfg(not(windows))]
pub fn allow_java(_java: &Path) -> Result<u32, String> {
    Ok(0)
}

/// Remove the exact rule added by [`allow_java`]. Only a rule whose display
/// name matches Crafthost's path-derived name is touched, so another program's
/// Java allowance is never deleted. Windows asks for administrator approval
/// once; a cancelled prompt reports the rule as still present.
#[cfg(windows)]
pub fn remove_java_rule(java: &Path) -> Result<(), String> {
    if !named_rule_installed(java)? {
        return Ok(());
    }
    let code = run_elevated_netsh(&netsh_delete_args(java))?;
    if code != 0 {
        return Err(format!(
            "Windows did not remove the Java firewall rule (helper exit {code}). \
             Administrator approval may have been cancelled."
        ));
    }
    if named_rule_installed(java)? {
        return Err(
            "Windows still reports the Java firewall rule after removal; administrator \
             approval may have been cancelled."
                .to_string(),
        );
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn remove_java_rule(_java: &Path) -> Result<(), String> {
    // Linux has no automatic rule to remove. No firewall command is started.
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rule_names_are_stable_and_specific_to_the_executable() {
        let one = rule_name(Path::new(r"C:\Java\jdk-21\bin\java.exe"));
        let again = rule_name(Path::new(r"C:\JAVA\JDK-21\BIN\JAVA.EXE"));
        let other = rule_name(Path::new(r"C:\Java\jdk-17\bin\java.exe"));
        assert_eq!(one, again, "Windows paths are case-insensitive");
        assert_ne!(one, other, "a different Java build needs its own rule");
        assert!(one.starts_with("Crafthost Java ("), "{one}");
    }

    #[test]
    fn delete_uses_the_same_stable_rule_name_as_add() {
        let java = Path::new(r"C:\Java\jdk-21\bin\java.exe");
        let add = netsh_add_args(java);
        let delete = netsh_delete_args(java);
        let name = rule_name(java);
        assert!(add.contains(&format!("name=\"{name}\"")));
        assert_eq!(
            delete,
            format!("advfirewall firewall delete rule name=\"{name}\"")
        );
        assert!(!delete.contains(java.to_string_lossy().as_ref()));
    }

    #[cfg(windows)]
    #[test]
    fn removing_a_missing_rule_is_a_noop_and_does_not_open_uac() {
        let missing = Path::new(r"C:\crafthost-missing-rule-removal\java.exe");
        assert!(named_rule_installed(missing).is_ok());
        assert_eq!(named_rule_installed(missing), Ok(false));
        assert!(remove_java_rule(missing).is_ok());
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "reads the real Windows Firewall on this machine"]
    fn detects_existing_rules_for_a_java_from_the_environment() {
        let Ok(java) = std::env::var("CRAFTHOST_TEST_JAVA") else {
            eprintln!("set CRAFTHOST_TEST_JAVA to a java.exe that Windows already allows");
            return;
        };
        assert!(
            rule_installed(Path::new(&java)),
            "no enabled inbound allow rule was found for {java}"
        );
        assert!(
            !rule_installed(Path::new(r"C:\crafthost-missing-rule-check\java.exe")),
            "a Java path with no rule must not be reported as allowed"
        );
    }

    #[cfg(windows)]
    #[test]
    fn existing_windows_rules_are_detected_without_an_elevated_helper() {
        assert!(DETECTION_SCRIPT.contains("HNetCfg.FwPolicy2"));
        assert!(DETECTION_SCRIPT.contains("$env:CRAFTHOST_JAVA"));
        assert!(
            DETECTION_SCRIPT.contains("$rule.Action -eq 1")
                && DETECTION_SCRIPT.contains("$rule.Direction -eq 1"),
            "only enabled inbound allow rules on the active profile count"
        );
        assert!(
            DETECTION_SCRIPT.contains("$rule.Profiles -band $current"),
            "a rule for another profile must not silence the prompt"
        );
        assert!(
            DETECTION_SCRIPT.contains("$rule.Protocol -eq 6")
                && DETECTION_SCRIPT.contains("$rule.Protocol -eq 256"),
            "Minecraft needs TCP; a UDP-only rule is not enough"
        );
        assert!(
            DETECTION_SCRIPT.contains("$rule.LocalPorts -eq '*'"),
            "a rule for another port does not cover this server"
        );
    }

    #[cfg(windows)]
    #[test]
    fn elevation_helper_parses_and_rejects_a_missing_argument() {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let status = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                ELEVATION_SCRIPT,
            ])
            .env_remove("CRAFTHOST_NETSH_ARGS")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .expect("PowerShell should be available on Windows");
        assert_eq!(
            status.code(),
            Some(2),
            "the helper must stop before elevation when its arguments are missing"
        );
    }

    #[test]
    fn the_elevated_helper_gets_quoted_netsh_arguments() {
        let args = netsh_add_args(Path::new(r"C:\Program Files\Java\bin\java.exe"));
        assert!(args.contains("name=\"Crafthost Java ("), "{args}");
        assert!(
            args.contains("program=\"C:\\Program Files\\Java\\bin\\java.exe\""),
            "{args}"
        );
        assert!(args.contains("profile=any"), "{args}");
        assert!(args.contains("protocol=TCP"), "{args}");
        assert!(ELEVATION_SCRIPT.contains("CRAFTHOST_NETSH_ARGS"));
        assert!(
            ELEVATION_SCRIPT.contains("$netshArgs"),
            "$args is PowerShell's automatic argument variable; do not overwrite it"
        );
        assert!(!ELEVATION_SCRIPT.contains(r"C:\Program Files"));
    }
}
