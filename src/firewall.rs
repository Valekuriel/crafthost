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

/// Fixed PowerShell helper that asks for administrator approval once and adds
/// one Windows Defender exclusion for the Crafthost app folder. The folder
/// travels in an environment variable, so no path is interpolated into the
/// script source. The elevated child gets the escaped path in its own script;
/// it writes only a real failure message to a temporary file for the app.
///
/// Exit codes: 0 added, 1 UAC cancelled or elevation refused, 2 missing input,
/// 4 the elevated Add-MpPreference call failed (the message is in the file).
pub const DEFENDER_ADD_SCRIPT: &str = r#"$ErrorActionPreference = 'Stop'
$path = $env:CRAFTHOST_DEFENDER_PATH
$result = $env:CRAFTHOST_DEFENDER_RESULT
if (-not $path -or -not $result) { exit 2 }
$escapedPath = $path.Replace("'", "''")
$escapedResult = $result.Replace("'", "''")
$inner = @"
`$ErrorActionPreference = 'Stop'
try {
    Add-MpPreference -ExclusionPath '$escapedPath' -ErrorAction Stop
} catch {
    try { [System.IO.File]::WriteAllText('$escapedResult', `$_.Exception.Message) } catch {}
    exit 3
}
exit 0
"@
$encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($inner))
try {
    $p = Start-Process -FilePath powershell.exe -ArgumentList @('-NoProfile','-NonInteractive','-ExecutionPolicy','Bypass','-EncodedCommand',$encoded) -Verb RunAs -WindowStyle Hidden -Wait -PassThru
} catch {
    try { [System.IO.File]::WriteAllText('$escapedResult', $_.Exception.Message) } catch {}
    exit 1
}
if ($p.ExitCode -ne 0) {
    if (-not (Test-Path -LiteralPath $result)) {
        try { [System.IO.File]::WriteAllText('$escapedResult', "Administrator PowerShell exited with code $($p.ExitCode).") } catch {}
    }
    exit 4
}
exit 0
"#;

/// Read-only check for an existing Defender exclusion that matches the app
/// folder. It never changes Defender settings and never opens a UAC prompt.
/// Exit codes: 0 found, 1 not found, 2 missing path, 3 Get-MpPreference failed.
#[cfg(windows)]
const DEFENDER_CHECK_SCRIPT: &str = r#"$ErrorActionPreference = 'Stop'
$path = $env:CRAFTHOST_DEFENDER_PATH
if (-not $path) { [Console]::Error.WriteLine('CRAFTHOST_DEFENDER_PATH is missing'); exit 2 }
try { $prefs = Get-MpPreference -ErrorAction Stop } catch { [Console]::Error.WriteLine($_.Exception.Message); exit 3 }
$target = $path.TrimEnd('\')
foreach ($item in @($prefs.ExclusionPath)) {
    if ($item -and ($item.TrimEnd('\') -ieq $target)) { exit 0 }
}
exit 1
"#;

/// Plain English explanation shown next to the Defender action. It names the
/// exact folder, why the false alarm happens, and what stays unchanged.
pub fn defender_explanation(path: &Path) -> String {
    format!(
        "Windows Defender reports Crafthost as \"Trojan:Win32/Bearfoos.B!ml\". This is a false positive: Crafthost is a self-built app, and the exe has no digital signature from a known publisher. Antivirus tools often flag new, unsigned programs like this. Fixing the warning adds one Windows Defender exclusion for the Crafthost folder: {}. It does not turn off real-time protection. It does not exclude other folders, your Minecraft servers or a whole drive. It does not change firewall rules or open ports. Windows asks for administrator approval in a User Account Control (UAC) window first; Crafthost changes nothing if you cancel that prompt.",
        path.display()
    )
}

/// The exact command a user can copy when the automatic elevated helper fails.
/// It changes only the given folder and never disables other protection.
pub fn defender_fallback_command(path: &Path) -> String {
    let escaped = path.to_string_lossy().replace('\'', "''");
    format!("Add-MpPreference -ExclusionPath '{escaped}'")
}

/// The folder that holds the running Crafthost executable. A drive or filesystem
/// root is rejected, so the fallback and the helper can never exclude a whole
/// drive.
pub fn app_folder() -> Option<std::path::PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
        .filter(|folder| defender_target_is_safe(folder))
}

fn defender_target_is_safe(path: &Path) -> bool {
    path.is_absolute() && path.parent().is_some()
}

#[cfg(windows)]
pub fn defender_exclusion_status(path: &Path) -> Result<bool, String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            DEFENDER_CHECK_SCRIPT,
        ])
        .env("CRAFTHOST_DEFENDER_PATH", path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|error| format!("could not check Windows Defender: {error}"))?;
    match output.status.code().unwrap_or(-1) {
        0 => Ok(true),
        1 => Ok(false),
        2 => Err("the Defender check did not receive the folder path".to_string()),
        3 => {
            let detail = String::from_utf8_lossy(&output.stderr).trim().to_string();
            if detail.is_empty() {
                Err("Get-MpPreference failed without a message".to_string())
            } else {
                Err(format!("Get-MpPreference failed: {detail}"))
            }
        }
        code => Err(format!(
            "the Defender check failed (PowerShell exit {code})"
        )),
    }
}

#[cfg(not(windows))]
pub fn defender_exclusion_status(_path: &Path) -> Result<bool, String> {
    Err("Windows Defender exclusions are only available on Windows.".to_string())
}

#[cfg(windows)]
pub fn defender_exclusion_installed(path: &Path) -> bool {
    defender_exclusion_status(path).unwrap_or(false)
}

#[cfg(not(windows))]
pub fn defender_exclusion_installed(_path: &Path) -> bool {
    false
}

/// Adds one Defender exclusion for `path` through a UAC prompt and verifies it
/// with Get-MpPreference. A cancelled UAC prompt or a real Add-MpPreference
/// error is returned as a clear message, never as success.
#[cfg(windows)]
pub fn add_defender_exclusion(path: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    use std::time::{SystemTime, UNIX_EPOCH};
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    if !defender_target_is_safe(path) {
        return Err(
            "Refusing to exclude a whole drive or filesystem root. Only the Crafthost app folder can be excluded."
                .to_string(),
        );
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let result_file = std::env::temp_dir().join(format!(
        "crafthost-defender-{}-{nanos}.txt",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&result_file);

    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            DEFENDER_ADD_SCRIPT,
        ])
        .env("CRAFTHOST_DEFENDER_PATH", path)
        .env("CRAFTHOST_DEFENDER_RESULT", &result_file)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|error| format!("could not ask Windows for approval: {error}"))?;
    let code = output.status.code().unwrap_or(-1);
    let detail = std::fs::read_to_string(&result_file)
        .ok()
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty());
    let _ = std::fs::remove_file(&result_file);
    if code == 1 {
        return Err(match detail {
            Some(detail) => format!(
                "Administrator approval was cancelled or not granted. Nothing was changed. Windows said: {detail}"
            ),
            None => "Administrator approval was cancelled or not granted. Nothing was changed.".to_string(),
        });
    }
    if code != 0 {
        return Err(match detail {
            Some(detail) => format!("Windows did not add the Defender exclusion: {detail}"),
            None => format!(
                "Windows did not add the Defender exclusion (helper exit {code}). Nothing was changed."
            ),
        });
    }
    match defender_exclusion_status(path) {
        Ok(true) => Ok(()),
        Ok(false) => Err(
            "Windows reported success, but Get-MpPreference does not list this folder. The exclusion is not confirmed."
                .to_string(),
        ),
        Err(error) => Err(format!(
            "Windows reported success, but the Get-MpPreference check failed: {error}"
        )),
    }
}

#[cfg(not(windows))]
pub fn add_defender_exclusion(_path: &Path) -> Result<(), String> {
    Err("Windows Defender exclusions are only available on Windows.".to_string())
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
    fn defender_helper_uses_one_folder_and_asks_for_approval() {
        assert!(DEFENDER_ADD_SCRIPT.contains("Add-MpPreference -ExclusionPath"));
        assert!(DEFENDER_ADD_SCRIPT.contains("CRAFTHOST_DEFENDER_PATH"));
        assert!(DEFENDER_ADD_SCRIPT.contains("-Verb RunAs"));
        assert!(!DEFENDER_ADD_SCRIPT.contains("Get-MpPreference"));
        assert!(!DEFENDER_ADD_SCRIPT.contains(r"C:\Program Files"));
        // Only one exclusion path is added. Realtime protection and all other
        // Defender features stay untouched.
        assert!(!DEFENDER_ADD_SCRIPT.contains("Set-MpPreference"));
        assert!(!DEFENDER_ADD_SCRIPT.contains("DisableRealtimeMonitoring"));
        assert!(!DEFENDER_ADD_SCRIPT.contains("ExclusionExtension"));
        assert!(!DEFENDER_ADD_SCRIPT.contains("ExclusionProcess"));
        assert!(!DEFENDER_ADD_SCRIPT.contains(r"C:\*"));
        let text = defender_explanation(Path::new(r"C:\Users\Test\Crafthost"));
        assert!(text.contains(r"C:\Users\Test\Crafthost"), "{text}");
        assert!(text.contains("Trojan:Win32/Bearfoos.B!ml"), "{text}");
        assert!(text.contains("false positive"), "{text}");
        assert!(text.contains("self-built"), "{text}");
        assert!(text.contains("unsigned"), "{text}");
        assert!(
            text.contains("does not turn off real-time protection"),
            "{text}"
        );
        assert!(text.contains("administrator approval"), "{text}");
        assert!(text.contains("User Account Control (UAC)"), "{text}");
        assert!(text.contains("does not exclude other folders"), "{text}");
    }

    #[test]
    fn defender_fallback_command_targets_only_the_app_folder() {
        let path = Path::new(r"C:\Users\Joris\AppData\Local\Programs\Crafthost");
        let command = defender_fallback_command(path);
        assert_eq!(
            command,
            r"Add-MpPreference -ExclusionPath 'C:\Users\Joris\AppData\Local\Programs\Crafthost'"
        );
        assert!(command.starts_with("Add-MpPreference -ExclusionPath '"));
        assert!(!command.contains(r"C:\*"));
        assert!(!command.contains("-ExclusionExtension"));
        assert!(!command.contains("DisableRealtimeMonitoring"));
        assert!(!command.contains("Set-MpPreference"));
        let quote = defender_fallback_command(Path::new(r"C:\Users\O'Brien\Crafthost"));
        assert_eq!(
            quote,
            r"Add-MpPreference -ExclusionPath 'C:\Users\O''Brien\Crafthost'"
        );
    }

    #[test]
    fn defender_refuses_whole_drives_and_filesystem_roots() {
        assert!(!defender_target_is_safe(Path::new("/")));
        assert!(!defender_target_is_safe(Path::new("crafthost")));
        #[cfg(windows)]
        {
            assert!(!defender_target_is_safe(Path::new(r"C:\")));
            assert!(defender_target_is_safe(Path::new(
                r"C:\Users\Test\Crafthost"
            )));
        }
        #[cfg(not(windows))]
        assert!(defender_target_is_safe(Path::new("/opt/crafthost")));
    }

    #[cfg(windows)]
    #[test]
    fn defender_check_script_reads_the_exclusion_without_changing_anything() {
        assert!(DEFENDER_CHECK_SCRIPT.contains("Get-MpPreference"));
        assert!(DEFENDER_CHECK_SCRIPT.contains("ExclusionPath"));
        assert!(DEFENDER_CHECK_SCRIPT.contains("CRAFTHOST_DEFENDER_PATH"));
        assert!(!DEFENDER_CHECK_SCRIPT.contains("Add-MpPreference"));
        assert!(!DEFENDER_CHECK_SCRIPT.contains("Set-MpPreference"));
        assert!(!DEFENDER_CHECK_SCRIPT.contains("Remove-MpPreference"));
        assert!(!DEFENDER_CHECK_SCRIPT.contains("Start-Process"));
    }

    #[cfg(windows)]
    #[test]
    fn defender_helper_rejects_missing_input_before_asking_for_elevation() {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let status = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                DEFENDER_ADD_SCRIPT,
            ])
            .env_remove("CRAFTHOST_DEFENDER_PATH")
            .env_remove("CRAFTHOST_DEFENDER_RESULT")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .expect("PowerShell should be available on Windows");
        assert_eq!(
            status.code(),
            Some(2),
            "the Defender helper must stop before UAC when its inputs are missing"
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
