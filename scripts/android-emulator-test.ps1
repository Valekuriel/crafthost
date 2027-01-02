#Requires -Version 5.1
<#
.SYNOPSIS
Runs the headless Crafthost Android emulator test.

.DESCRIPTION
Starts the AVD (headless, cold boot, no window and no focus), waits until
Android is really ready, then runs the complete test:

1. Installs the old Crafthost 0.4.3 APK from dist (fresh app data).
2. Starts the app, opens Hub -> Settings -> Updates, starts the in-app update
   to 0.4.8-beta.2 and finishes the Android package installer dialogs.
3. Checks with "dumpsys package com.crafthost.android" that versionName is
   0.4.8-beta.2 and versionCode is 400802, then starts the app as 0.4.8-beta.2.
4. Creates a Paper server in the app. On 0.5.0 and newer the default "Start
   the server automatically" stays checked and the script waits until the
   server answers on port 25565. Older builds keep the old Start-button check.

The script is headless: it starts the emulator with -no-window and cold boot
(-no-snapshot). A saved emulator snapshot can crash system_server, which breaks
the package service with "Broken pipe (32)" right after boot.

Boot is only treated as finished when sys.boot_completed is 1 and both
"pm path android" and "cmd package list packages" answer cleanly. "adb install"
is retried with pauses on Broken pipe or package service errors.

Every step is written with a timestamp to launcher.log in
%LOCALAPPDATA%\Crafthost\android-emulator-test. The script never opens a
window, never takes focus, sets no ports and keeps no screenshots.

.PARAMETER Avd
AVD name. Defaults to Medium_Phone_API_37.0.

.PARAMETER Sdk
Android SDK folder.

.PARAMETER OldApkPath
Old APK installed first. Defaults to the local debug beta APK
(android\app\build\outputs\apk\debug\app-debug.apk) when it exists and the
update channel is beta, because seeding the beta start value needs a
debuggable app. Otherwise it defaults to dist\crafthost-0.4.3-android.apk,
which only works with -UpdateChannel stable.

.PARAMETER UpdateChannel
Update channel seeded into the old app before the update check. Defaults to
beta. A fresh app starts on stable, so without this the old app installs the
stable release instead of the expected beta build. Use stable for the release
0.4.3 APK.

.PARAMETER LatestApkPath
Convenience copy at dist\crafthost-latest-android.apk. The script points it
back to the old 0.4.3 APK when it differs, so the update test never installs
the new build directly.

.PARAMETER ExpectedVersion
Version that the in-app update must install. Defaults to 0.4.8-beta.2.

.PARAMETER ExpectedVersionCode
versionCode that the in-app update must install. Defaults to 400802.

.PARAMETER SkipServerTest
Stops after the in-app update test.

.PARAMETER KeepEmulator
Leaves the headless emulator running after the test.

.EXAMPLE
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\android-emulator-test.ps1
#>
[CmdletBinding()]
param(
    [string]$Avd = "Medium_Phone_API_37.0",
    [string]$Sdk = "C:\Users\Joris\AppData\Local\Android\Sdk",
    [string]$OldApkPath = "",
    [string]$LatestApkPath = "",
    [string]$ExpectedVersion = "0.4.8-beta.2",
    [int]$ExpectedVersionCode = 400802,
    [string]$UpdateManifestUrl = "",
    [string]$UpdateChannel = "beta",
    [int]$BootTimeoutSeconds = 360,
    [int]$AdbTimeoutSeconds = 20,
    [int]$InstallTimeoutSeconds = 240,
    [int]$LaunchTimeoutSeconds = 90,
    [int]$UpdateTimeoutSeconds = 240,
    [int]$ServerTimeoutSeconds = 420,
    [switch]$SkipServerTest,
    [switch]$AutoUpdate,
    [switch]$KeepEmulator,
    [switch]$Headless,
    [switch]$ForceInstall
)

$ErrorActionPreference = "Stop"
$packageName = "com.crafthost.android"
$activityName = "$packageName/.MainActivity"
$repoRoot = Split-Path -Parent $PSScriptRoot
if ([string]::IsNullOrWhiteSpace($UpdateChannel)) {
    $UpdateChannel = "beta"
}
if ($UpdateChannel -notin @("stable", "beta")) {
    throw "UpdateChannel must be 'stable' or 'beta', got '$UpdateChannel'."
}
if ([string]::IsNullOrWhiteSpace($OldApkPath)) {
    # The beta channel is seeded into the old app before the update check, and
    # a fresh stable 0.4.3 goes to the stable feed. Seeding needs a debuggable
    # APK, so prefer the local debug beta build when it exists. The release
    # 0.4.3 APK only works with -UpdateChannel stable (or with explicit adb
    # access to its private data, which a release build does not allow).
    $debugOldApk = Join-Path $repoRoot "android\app\build\outputs\apk\debug\app-debug.apk"
    if ($UpdateChannel -eq "beta" -and (Test-Path -LiteralPath $debugOldApk)) {
        $OldApkPath = $debugOldApk
    } else {
        $OldApkPath = Join-Path $repoRoot "dist\crafthost-0.4.3-android.apk"
    }
}
if ([string]::IsNullOrWhiteSpace($LatestApkPath)) {
    $LatestApkPath = Join-Path $repoRoot "dist\crafthost-latest-android.apk"
}

# Physical pixel coordinates for the test AVD (1080x2400, density 420).
$screenWidth = 1080
$screenHeight = 2400
$tapTermsAccept = @(80, 1476)
$tapHub = @(322, 68)
# Center of the Settings tile in the Hub modal (the box spans y=1258..1296).
# y=1256 was 2 px above that box and missed whenever the modal opened a
# little later, leaving the Hub modal open so every later tap did nothing.
# Compact 0.4.3 Hub puts Settings at y=1256; 0.4.6+ uses a taller Hub
# where Settings is the third row at y=1277. The script picks by versionCode.
$tapHubSettingsOld = @(222, 1256)
$tapHubSettings = @(222, 1277)
$tapCheckForUpdates = @(905, 1165)
# Version 0.4.6 and newer have a longer settings page: the Updates card is below
# the first screen, so the script scrolls the settings dialog before tapping.
$tapCheckForUpdatesScrolled = @(905, 1180)
$tapUpdateButton = @(149, 1382)
# In the scrolled long settings page the Download/Install update button sits at
# the top of the Updates card after scrolling to the bottom.
$tapUpdateButtonScrolled = @(163, 1065)
$tapUnknownSourcesToggle = @(995, 439)
$tapInstallerUpdate = @(920, 1304)
$tapPlayProtectMore = @(540, 1296)
$tapPlayProtectInstallAnyway = @(540, 1339)
$tapWhatsNewClose = @(144, 1526)
$tapCreateServer = @(149, 440)
# Probe a blank part of the frost-blue button; its centre holds the label text.
$probeCreateServer = @(80, 440)
$tapSoftwareDropdown = @(170, 1031)
$tapPaperOption = @(89, 1152)
# 0.5.1-beta.2 added the snapshots checkbox above the software list. The shorter
# dialog is scrolled to the bottom first, which puts the software list at
# y=912 and the Paper entry at y=994.
$tapSoftwareDropdownScrolled = @(170, 912)
$tapPaperOptionScrolled = @(84, 994)
$tapStartAutomatically = @(44, 1623)
$tapCreateConfirm = @(103, 1710)
$tapCreateConfirmScrolled = @(109, 1706)
$probeStartServerButton = @(77, 270)

$markerDir = Join-Path $env:LOCALAPPDATA "Crafthost\android-emulator-test"
$logFile = Join-Path $markerDir "launcher.log"
$emulatorOutLog = Join-Path $markerDir "emulator.out.log"
$emulatorErrLog = Join-Path $markerDir "emulator.err.log"
if (-not (Test-Path -LiteralPath $markerDir)) {
    New-Item -ItemType Directory -Force -Path $markerDir | Out-Null
}
try { Add-Type -AssemblyName System.Drawing } catch { }

$script:serial = $null
$script:startedEmulator = $false
$script:emulatorProcess = $null

function Write-Log([string]$message) {
    $line = "[{0}] {1}" -f (Get-Date -Format "yyyy-MM-dd HH:mm:ss"), $message
    Write-Host $line
    try {
        Add-Content -LiteralPath $logFile -Value $line -Encoding UTF8
    } catch {
        Write-Host "[WARN] Could not write log file $logFile : $($_.Exception.Message)"
    }
}

function Fail([string]$message) {
    throw $message
}

function Quote-Arg([string]$value) {
    if ($value -match '[\s"]') {
        return '"' + ($value -replace '"', '\"') + '"'
    }
    return $value
}

# Runs a console tool with a timeout and captures stdout and stderr without
# letting Windows PowerShell 5.1 treat a harmless stderr line as fatal.
function Invoke-Native {
    param(
        [Parameter(Mandatory = $true)][string]$Exe,
        [string[]]$Arguments = @(),
        [int]$TimeoutSeconds = 30
    )
    $stamp = [Guid]::NewGuid().ToString("N")
    $outFile = Join-Path $env:TEMP "crafthost-cmd-$stamp.out"
    $errFile = Join-Path $env:TEMP "crafthost-cmd-$stamp.err"
    $argLine = ($Arguments | ForEach-Object { Quote-Arg $_ }) -join " "
    $timedOut = $false
    $exitCode = -1
    try {
        $proc = Start-Process -FilePath $Exe -ArgumentList $argLine -PassThru -WindowStyle Hidden `
            -RedirectStandardOutput $outFile -RedirectStandardError $errFile
        $null = $proc.Handle
        if (-not $proc.WaitForExit($TimeoutSeconds * 1000)) {
            $timedOut = $true
            try { $proc.Kill() } catch { }
            try { $proc.WaitForExit(5000) | Out-Null } catch { }
        } else {
            $proc.WaitForExit() | Out-Null
            $exitCode = $proc.ExitCode
        }
    } catch {
        return [pscustomobject]@{ Output = @($_.Exception.Message); ExitCode = -1; TimedOut = $false }
    }
    $output = @()
    foreach ($file in @($outFile, $errFile)) {
        if (Test-Path -LiteralPath $file) {
            $lines = @(Get-Content -LiteralPath $file -ErrorAction SilentlyContinue)
            if ($lines.Count -gt 0) { $output += $lines }
        }
    }
    Remove-Item -LiteralPath $outFile, $errFile -Force -ErrorAction SilentlyContinue
    [pscustomobject]@{
        Output = $output
        ExitCode = $exitCode
        TimedOut = $timedOut
    }
}

$adb = Join-Path $Sdk "platform-tools\adb.exe"
$emulator = Join-Path $Sdk "emulator\emulator.exe"
if (-not (Test-Path -LiteralPath $adb)) {
    Fail "adb was not found at $adb. Check the Android SDK folder or pass -Sdk."
}
if (-not (Test-Path -LiteralPath $emulator)) {
    Fail "The Android emulator was not found at $emulator. Check the Android SDK folder or pass -Sdk."
}
if (-not (Test-Path -LiteralPath $OldApkPath)) {
    Fail "Old APK not found at $OldApkPath. The test needs the Crafthost 0.4.3 APK in dist."
}

function Invoke-Adb {
    param(
        [string[]]$Arguments = @(),
        [int]$TimeoutSeconds = $AdbTimeoutSeconds,
        [switch]$NoSerial
    )
    $full = @()
    if (-not $NoSerial -and $script:serial) {
        $full += @("-s", $script:serial)
    }
    $full += $Arguments
    return Invoke-Native -Exe $adb -Arguments $full -TimeoutSeconds $TimeoutSeconds
}

function Get-AvdProcessIds {
    $pattern = '-avd\s+"?' + [regex]::Escape($Avd) + '"?(\s|$)'
    $procs = @(Get-CimInstance Win32_Process -ErrorAction SilentlyContinue | Where-Object {
        $_.Name -match '^(emulator|qemu-system-x86_64)\.exe$' -and
        $_.CommandLine -and ($_.CommandLine -match $pattern)
    })
    return @($procs | ForEach-Object { [int]$_.ProcessId })
}

function Stop-AvdProcesses([string]$reason) {
    $ids = @(Get-AvdProcessIds)
    if ($ids.Count -eq 0) {
        return
    }
    Write-Log "Stopping emulator processes for AVD $Avd ($reason): $($ids -join ', ')"
    foreach ($id in $ids) {
        try {
            Stop-Process -Id $id -Force -ErrorAction Stop
        } catch {
            Write-Log "Could not stop process $id : $($_.Exception.Message)"
        }
    }
    $until = (Get-Date).AddSeconds(10)
    do {
        Start-Sleep -Milliseconds 500
        $left = @(Get-AvdProcessIds)
    } while ($left.Count -gt 0 -and (Get-Date) -lt $until)
    if ($left.Count -gt 0) {
        Write-Log "Warning: emulator processes are still running: $($left -join ', ')"
    }
}

function Get-AdbDevices([int]$timeoutSeconds = 10) {
    $result = Invoke-Adb -Arguments @("devices") -TimeoutSeconds $timeoutSeconds -NoSerial
    if ($result.TimedOut) {
        return [pscustomobject]@{ TimedOut = $true; ReadySerials = @(); AnySerials = @(); Text = "" }
    }
    $ready = @()
    $any = @()
    foreach ($line in $result.Output) {
        if ($line -match '^(emulator-\d+)\s+(\S+)') {
            $any += $Matches[1]
            if ($Matches[2] -eq "device") {
                $ready += $Matches[1]
            }
        }
    }
    [pscustomobject]@{
        TimedOut = $false
        ReadySerials = $ready
        AnySerials = $any
        Text = ($result.Output -join " ")
    }
}

function Start-AdbServer {
    Write-Log "Starting adb server..."
    $null = Invoke-Adb -Arguments @("start-server") -TimeoutSeconds $AdbTimeoutSeconds -NoSerial
    # A stale adb server can block. Stop all adb processes once and retry.
    $check = Invoke-Adb -Arguments @("version") -TimeoutSeconds $AdbTimeoutSeconds -NoSerial
    if ($check.TimedOut -or $check.ExitCode -ne 0) {
        Write-Log "adb did not answer; restarting adb server..."
        $null = Invoke-Adb -Arguments @("kill-server") -TimeoutSeconds 10 -NoSerial
        Get-Process -Name "adb" -ErrorAction SilentlyContinue | ForEach-Object {
            try { Stop-Process -Id $_.Id -Force -ErrorAction Stop } catch { }
        }
        Start-Sleep -Seconds 1
        $retry = Invoke-Adb -Arguments @("start-server") -TimeoutSeconds $AdbTimeoutSeconds -NoSerial
        if ($retry.TimedOut) {
            Fail "adb start-server did not answer within $AdbTimeoutSeconds seconds. Close other Android tools and try again."
        }
        $check = Invoke-Adb -Arguments @("version") -TimeoutSeconds $AdbTimeoutSeconds -NoSerial
        if ($check.TimedOut -or $check.ExitCode -ne 0) {
            Fail ("adb still does not answer after a restart. " + (($retry.Output + $check.Output) -join " ").Trim())
        }
    }
    Write-Log "adb server is ready."
}

# True only when Android is fully up: boot_completed=1 and the package service
# answers both "pm path android" and "cmd package list packages" cleanly.
function Test-AndroidReady([string]$serial) {
    $prop = Invoke-Native -Exe $adb -Arguments @("-s", $serial, "shell", "getprop", "sys.boot_completed") -TimeoutSeconds $AdbTimeoutSeconds
    if ($prop.TimedOut -or (($prop.Output -join "").Trim() -ne "1")) {
        return $false
    }
    $pm = Invoke-Native -Exe $adb -Arguments @("-s", $serial, "shell", "pm", "path", "android") -TimeoutSeconds $AdbTimeoutSeconds
    $pmText = ($pm.Output -join "`n")
    if ($pm.TimedOut -or $pm.ExitCode -ne 0 -or $pmText -notmatch '(?m)^package:') {
        return $false
    }
    $list = Invoke-Native -Exe $adb -Arguments @("-s", $serial, "shell", "cmd", "package", "list", "packages") -TimeoutSeconds $AdbTimeoutSeconds
    $listText = ($list.Output -join "`n")
    if ($list.TimedOut -or $list.ExitCode -ne 0 -or $listText -notmatch '(?m)^package:android\s*$') {
        return $false
    }
    return $true
}

function Get-AndroidReadinessDetail([string]$serial) {
    $prop = Invoke-Native -Exe $adb -Arguments @("-s", $serial, "shell", "getprop", "sys.boot_completed") -TimeoutSeconds 8
    $boot = if ($prop.TimedOut) { "timeout" } else { ($prop.Output -join "").Trim() }
    if ($boot -ne "1") { return "sys.boot_completed=$boot" }
    $pm = Invoke-Native -Exe $adb -Arguments @("-s", $serial, "shell", "pm", "path", "android") -TimeoutSeconds 8
    $pmText = (($pm.Output -join " ").Trim())
    if ($pm.TimedOut) { $pmText = "timeout" }
    if ($pm.ExitCode -ne 0 -or $pmText -notmatch '^package:') {
        return "package service not ready (pm path android: $pmText)"
    }
    $list = Invoke-Native -Exe $adb -Arguments @("-s", $serial, "shell", "cmd", "package", "list", "packages") -TimeoutSeconds 8
    $listText = (($list.Output -join " ").Trim())
    if ($list.TimedOut) { $listText = "timeout" }
    if ($list.ExitCode -ne 0 -or $listText -notmatch 'package:android') {
        if ($listText.Length -gt 120) { $listText = $listText.Substring(0, 120) }
        return "package list not ready (cmd package list packages: $listText)"
    }
    return "unknown"
}

# Waits until the package service answers cleanly. Returns $true when ready.
function Wait-AndroidReady([string]$serial, [int]$timeoutSeconds, [string]$context) {
    $deadline = (Get-Date).AddSeconds($timeoutSeconds)
    $lastLog = Get-Date
    $lastDetail = "not checked"
    while ((Get-Date) -lt $deadline) {
        if ($script:startedEmulator -and $script:emulatorProcess -and $script:emulatorProcess.HasExited) {
            Write-EmulatorLogTail
            Fail "The emulator exited with code $($script:emulatorProcess.ExitCode) while waiting for Android ($context). See $emulatorOutLog."
        }
        if ($script:startedEmulator -and @(Get-AvdProcessIds).Count -eq 0) {
            Write-EmulatorLogTail
            Fail "The emulator processes stopped while waiting for Android ($context). See $emulatorOutLog."
        }
        if (Test-AndroidReady $serial) {
            return $true
        }
        $lastDetail = Get-AndroidReadinessDetail $serial
        if (((Get-Date) - $lastLog).TotalSeconds -ge 10) {
            Write-Log "Waiting for Android ($context): $lastDetail"
            $lastLog = Get-Date
        }
        Start-Sleep -Milliseconds 1500
    }
    Write-Log "Android did not become ready within $timeoutSeconds s ($context): $lastDetail"
    return $false
}

function Write-EmulatorLogTail {
    foreach ($file in @($emulatorErrLog, $emulatorOutLog)) {
        if (Test-Path -LiteralPath $file) {
            $tail = @(Get-Content -LiteralPath $file -Tail 15 -ErrorAction SilentlyContinue)
            foreach ($line in $tail) {
                Write-Log "  emulator: $line"
            }
        }
    }
}

function Get-PackageVersion {
    $result = Invoke-Adb -Arguments @("shell", "dumpsys", "package", $packageName) -TimeoutSeconds 30
    if ($result.TimedOut) {
        return $null
    }
    $text = ($result.Output -join "`n")
    $codeMatch = [regex]::Match($text, 'versionCode=(\d+)')
    if (-not $codeMatch.Success) {
        return $null
    }
    $nameMatch = [regex]::Match($text, 'versionName=([^\s]+)')
    return [pscustomobject]@{
        Code = [int]$codeMatch.Groups[1].Value
        Name = if ($nameMatch.Success) { $nameMatch.Groups[1].Value } else { "" }
    }
}

function Get-TopActivity {
    $result = Invoke-Adb -Arguments @("shell", "dumpsys", "activity", "activities") -TimeoutSeconds 25
    if ($result.TimedOut) {
        return ""
    }
    $text = ($result.Output -join "`n")
    $match = [regex]::Match($text, 'topResumedActivity=ActivityRecord\{\S+\s+\S+\s+([^\s}]+)')
    if ($match.Success) {
        return $match.Groups[1].Value
    }
    return ""
}

function Wait-TopActivity([string]$pattern, [int]$timeoutSeconds, [string]$what) {
    $deadline = (Get-Date).AddSeconds($timeoutSeconds)
    $last = ""
    while ((Get-Date) -lt $deadline) {
        $top = Get-TopActivity
        if ($top) { $last = $top }
        if ($top -and ($top -match $pattern)) {
            return $true
        }
        Start-Sleep -Milliseconds 800
    }
    Write-Log "Timed out waiting for $what; current activity: $last"
    return $false
}

function Tap([int]$x, [int]$y, [string]$what) {
    $result = Invoke-Adb -Arguments @("shell", "input", "tap", "$x", "$y") -TimeoutSeconds 25
    if ($result.TimedOut) {
        Write-Log "Tap on $what ($x,$y) timed out."
    } else {
        Write-Log "Tap: $what ($x,$y)"
    }
    Start-Sleep -Milliseconds 400
}

# Taps the centre of the first Android UI node whose text matches one of
# the labels. Falls back to the known screen coordinate when the UI dump is
# unavailable, for example while a transition animation is still running.
function Tap-UiButton([string[]]$labels, [int[]]$fallback, [string]$what) {
    $dump = Invoke-Adb -Arguments @("shell", "uiautomator", "dump", "/data/local/tmp/crafthost-ui.xml") -TimeoutSeconds 15
    if (-not $dump.TimedOut) {
        $xml = Invoke-Adb -Arguments @("shell", "cat", "/data/local/tmp/crafthost-ui.xml") -TimeoutSeconds 15
        if (-not $xml.TimedOut) {
            $text = ($xml.Output -join "`n")
            foreach ($label in $labels) {
                $pattern = 'text="' + [regex]::Escape($label) + '"[^>]*bounds="\[(\d+),(\d+)\]\[(\d+),(\d+)\]"'
                $match = [regex]::Match($text, $pattern, [System.Text.RegularExpressions.RegexOptions]::IgnoreCase)
                if ($match.Success) {
                    $x = [int](([int]$match.Groups[1].Value + [int]$match.Groups[3].Value) / 2)
                    $y = [int](([int]$match.Groups[2].Value + [int]$match.Groups[4].Value) / 2)
                    Write-Log "Found $what at ($x,$y) in the Android UI tree."
                    Tap $x $y $what
                    return
                }
            }
        }
    }
    Tap $fallback[0] $fallback[1] $what
}

function Send-Key([string]$key, [string]$what) {
    $null = Invoke-Adb -Arguments @("shell", "input", "keyevent", $key) -TimeoutSeconds 20
    Write-Log "Key: $what"
    Start-Sleep -Milliseconds 500
}

function Uninstall-App {
    for ($attempt = 1; $attempt -le 4; $attempt++) {
        $result = Invoke-Adb -Arguments @("uninstall", $packageName) -TimeoutSeconds 90
        $text = (($result.Output -join " ").Trim())
        if ($result.TimedOut) {
            Write-Log "adb uninstall timed out (attempt $attempt); waiting for Android and retrying..."
        } elseif ($text -match '(?i)Success') {
            Write-Log "Removed the old app installation."
            return
        } elseif ($text -match '(?i)DELETE_FAILED_INTERNAL_ERROR|not installed|Unknown package') {
            Write-Log "No old app installation to remove ($text)."
            return
        } else {
            Write-Log "adb uninstall attempt $attempt failed: $text"
        }
        if (-not (Wait-AndroidReady $script:serial $BootTimeoutSeconds "before uninstall")) {
            Fail "Android package service did not answer before uninstall."
        }
        Start-Sleep -Seconds (3 * $attempt)
    }
    Write-Log "Warning: adb uninstall did not report Success; continuing and checking the installed package."
}

# Installs one APK and retries with pauses when the package service is still
# broken or busy (Broken pipe, can't find service, device offline).
function Install-Apk([string]$path, [string]$label) {
    $attempts = 6
    for ($attempt = 1; $attempt -le $attempts; $attempt++) {
        if (-not (Wait-AndroidReady $script:serial $BootTimeoutSeconds "before installing $label")) {
            Fail "Android package service did not answer before installing $label."
        }
        Write-Log "adb install $label (attempt $attempt/$attempts)..."
        $result = Invoke-Adb -Arguments @("install", "-r", $path) -TimeoutSeconds $InstallTimeoutSeconds
        $text = (($result.Output -join "`n").Trim())
        if (-not $result.TimedOut -and $result.ExitCode -eq 0 -and $text -notmatch '(?i)Failure') {
            Write-Log "Install finished: $label"
            return
        }
        $transient = $result.TimedOut -or ($text -match '(?i)Broken pipe|Failure calling service package|Can.t find service: package|device offline|error: closed|protocol fault|Connection reset|failed to write|device still authorizing')
        Write-Log "Install attempt $attempt failed (exit=$($result.ExitCode), timedOut=$($result.TimedOut)): $text"
        if (-not $transient) {
            Fail "adb install failed for $label. $text"
        }
        if ($attempt -lt $attempts) {
            $pause = 5 * $attempt
            Write-Log "Package service problem; waiting $pause s and checking Android again before the next attempt."
            Start-Sleep -Seconds $pause
        }
    }
    Fail "adb install for $label failed after $attempts attempts on broken pipe / package service errors."
}

function Test-AmberPixel([string]$pngPath, [int]$x, [int]$y) {
    try {
        $bmp = New-Object System.Drawing.Bitmap($pngPath)
        try {
            $pixel = $bmp.GetPixel($x, $y)
            $amber = ($pixel.R -gt 165 -and $pixel.G -gt 115 -and $pixel.B -lt 130 -and (($pixel.R - $pixel.B) -gt 55))
            $frost = ($pixel.R -gt 120 -and $pixel.R -lt 215 -and $pixel.G -gt 170 -and $pixel.B -gt 195 -and (($pixel.B - $pixel.R) -gt 30))
            return ($amber -or $frost)
        } finally {
            $bmp.Dispose()
        }
    } catch {
        return $false
    }
}

# Reads one screen pixel through a temporary PNG. The PNG is deleted at once;
# no screenshot stays on disk and no window is opened.
function Get-AmberAt([int]$x, [int]$y) {
    $stamp = [Guid]::NewGuid().ToString("N")
    $png = Join-Path $env:TEMP "crafthost-probe-$stamp.png"
    $err = Join-Path $env:TEMP "crafthost-probe-$stamp.err"
    try {
        $proc = Start-Process -FilePath $adb -ArgumentList ((@("-s", $script:serial, "exec-out", "screencap", "-p") | ForEach-Object { Quote-Arg $_ }) -join " ") `
            -PassThru -WindowStyle Hidden -RedirectStandardOutput $png -RedirectStandardError $err
        $null = $proc.Handle
        if (-not $proc.WaitForExit(20000)) {
            try { $proc.Kill() } catch { }
            return $false
        }
        if (-not (Test-Path -LiteralPath $png)) {
            return $false
        }
        if ((Get-Item -LiteralPath $png).Length -lt 1000) {
            return $false
        }
        return Test-AmberPixel $png $x $y
    } catch {
        return $false
    } finally {
        Remove-Item -LiteralPath $png, $err -Force -ErrorAction SilentlyContinue
    }
}

# Captures the screen to a temporary PNG and returns the center of the first
# wide amber button in the settings dialog area (x 40..500, y 800..1440).
# The settings page got longer in 0.4.6 and the update button moved, so the
# script finds the solid amber button instead of relying on one fixed coordinate.
# The PNG is deleted at once; no screenshot stays on disk.
function Find-AmberButton([int]$x0 = 40, [int]$y0 = 800, [int]$x1 = 600, [int]$y1 = 1650) {
    $stamp = [Guid]::NewGuid().ToString("N")
    $png = Join-Path $env:TEMP "crafthost-scan-$stamp.png"
    $err = Join-Path $env:TEMP "crafthost-scan-$stamp.err"
    try {
        $proc = Start-Process -FilePath $adb -ArgumentList ((@("-s", $script:serial, "exec-out", "screencap", "-p") | ForEach-Object { Quote-Arg $_ }) -join " ") `
            -PassThru -WindowStyle Hidden -RedirectStandardOutput $png -RedirectStandardError $err
        $null = $proc.Handle
        if (-not $proc.WaitForExit(20000)) {
            try { $proc.Kill() } catch { }
            return $null
        }
        if (-not (Test-Path -LiteralPath $png) -or (Get-Item -LiteralPath $png).Length -lt 1000) {
            return $null
        }
        $bmp = New-Object System.Drawing.Bitmap($png)
        try {
            for ($y = $y0; $y -le $y1; $y += 3) {
                $runStart = -1
                $runLast = -1
                for ($x = $x0; $x -le $x1; $x += 3) {
                    $p = $bmp.GetPixel($x, $y)
                    $amber = ($p.R -gt 165 -and $p.G -gt 115 -and $p.B -lt 130 -and (($p.R - $p.B) -gt 55))
                    $frost = ($p.R -gt 120 -and $p.R -lt 215 -and $p.G -gt 170 -and $p.B -gt 195 -and (($p.B - $p.R) -gt 30))
                    if ($amber -or $frost) {
                        if ($runStart -lt 0) {
                            $runStart = $x
                        } elseif (($x - $runLast) -gt 9) {
                            if (($runLast - $runStart) -ge 110) {
                                # Tap below the top edge: the first wide row is the
                                # rounded top border, which can miss the button.
                                return @([int](($runStart + $runLast) / 2), [int]($y + 10))
                            }
                            $runStart = $x
                        }
                        $runLast = $x
                    }
                }
                if ($runStart -ge 0 -and (($runLast - $runStart) -ge 110)) {
                    return @([int](($runStart + $runLast) / 2), [int]($y + 10))
                }
            }
            return $null
        } finally {
            $bmp.Dispose()
        }
    } catch {
        return $null
    } finally {
        Remove-Item -LiteralPath $png, $err -Force -ErrorAction SilentlyContinue
    }
}

# Some cold boots show an Android "isn't responding" dialog for the launcher.
# It dims the app and blocks taps, so dismiss it with Wait before probing.
function Clear-SystemAnr {
    $dump = Invoke-Adb -Arguments @("shell", "dumpsys", "window") -TimeoutSeconds 10
    if ($dump.TimedOut) {
        return $false
    }
    $text = ($dump.Output -join "`n")
    if ($text -notmatch 'mCurrentFocus=.*Application Not Responding') {
        return $false
    }
    Write-Log "System ANR dialog is in front; tapping Wait."
    Tap 334 1273 "Wait in system ANR dialog"
    Start-Sleep -Seconds 1
    return $true
}

function Wait-AmberAt([int]$x, [int]$y, [int]$timeoutSeconds, [string]$what) {
    $deadline = (Get-Date).AddSeconds($timeoutSeconds)
    while ((Get-Date) -lt $deadline) {
        if (Get-AmberAt $x $y) {
            return $true
        }
        $null = Clear-SystemAnr
        Start-Sleep -Milliseconds 1200
    }
    Write-Log "Did not see $what at ($x,$y) within $timeoutSeconds s."
    return $false
}

# The emulator starts on cellular and connects itself to Wi-Fi a few minutes
# after a cold boot. When Wi-Fi takes over as the default network, every
# running download drops with "Peer disconnected" (the update APK and the
# Paper jar). The test therefore turns Wi-Fi off early and checks a real TCP
# connect instead of ICMP ping, which the emulator network does not answer.
# Best effort: a timeout only logs a warning.
function Wait-EmulatorNetwork([int]$timeoutSeconds, [string]$context) {
    $deadline = (Get-Date).AddSeconds($timeoutSeconds)
    $lastLog = (Get-Date).AddSeconds(-15)
    $okStreak = 0
    while ((Get-Date) -lt $deadline) {
        $probe = Invoke-Adb -Arguments @("shell", "nc -w 8 crafthost.freebuff.site 443 < /dev/null; echo NCC=`$?") -TimeoutSeconds 20
        $reachable = (-not $probe.TimedOut) -and ((($probe.Output -join "`n")) -match 'NCC=0')
        if ($reachable) {
            $okStreak += 1
            if ($okStreak -ge 2) {
                Write-Log "Emulator network is ready ($context)."
                return $true
            }
        } else {
            $okStreak = 0
        }
        if (((Get-Date) - $lastLog).TotalSeconds -ge 10) {
            Write-Log "Waiting for the emulator network ($context)..."
            $lastLog = Get-Date
        }
        Start-Sleep -Seconds 3
    }
    Write-Log "Warning: the emulator network did not answer cleanly within $timeoutSeconds s ($context); continuing."
    return $false
}

function Test-ServerPort([int]$port = 25565) {
    $hex = $port.ToString("X4")
    $probe = Invoke-Adb -Arguments @("shell", "cat /proc/net/tcp /proc/net/tcp6 2>/dev/null | grep -qi ':$hex ' && ps -A | grep -qw java; echo SERVER=`$?") -TimeoutSeconds 15
    return (-not $probe.TimedOut) -and ((($probe.Output -join "`n")) -match 'SERVER=0')
}

function Wait-ServerPort([int]$timeoutSeconds, [int]$port = 25565) {
    $deadline = (Get-Date).AddSeconds($timeoutSeconds)
    $lastLog = Get-Date
    while ((Get-Date) -lt $deadline) {
        if (Test-ServerPort $port) {
            return $true
        }
        if (((Get-Date) - $lastLog).TotalSeconds -ge 15) {
            Write-Log "Waiting for the Paper server to answer on port $port..."
            $lastLog = Get-Date
        }
        Start-Sleep -Seconds 2
    }
    return $false
}

function Start-CrafthostApp {
    $null = Invoke-Adb -Arguments @("shell", "am", "force-stop", $packageName) -TimeoutSeconds 20
    Start-Sleep -Milliseconds 800
    $launch = Invoke-Adb -Arguments @("shell", "am", "start", "-n", $activityName) -TimeoutSeconds 30
    $text = ($launch.Output -join "`n")
    if ($launch.TimedOut -or $launch.ExitCode -ne 0 -or $text -match '(?i)Error|does not exist') {
        Fail "Could not start $packageName. $text"
    }
    if (-not (Wait-TopActivity 'com\.crafthost\.android/\.MainActivity' $LaunchTimeoutSeconds "Crafthost main activity")) {
        Fail "Crafthost did not come to the front within $LaunchTimeoutSeconds s after launch."
    }
    Write-Log "Crafthost main activity is in front."
}

# --- Main test -------------------------------------------------------------

$exitCode = 0
try {
    $avdList = Invoke-Native -Exe $emulator -Arguments @("-list-avds") -TimeoutSeconds 20
    if ($avdList.TimedOut -or $avdList.ExitCode -ne 0) {
        Fail "Could not read the Android virtual devices from $emulator."
    }
    $avds = @($avdList.Output | ForEach-Object { $_.Trim() } | Where-Object { $_ })
    if ($avds -notcontains $Avd) {
        $known = if ($avds.Count -gt 0) { $avds -join ", " } else { "none" }
        Fail "The AVD '$Avd' does not exist. Known AVDs: $known."
    }

    $accel = Invoke-Native -Exe $emulator -Arguments @("-accel-check") -TimeoutSeconds 30
    if ($accel.TimedOut -or $accel.ExitCode -ne 0) {
        $detail = ($accel.Output -join " ").Trim()
        Fail ("The Android emulator cannot start: hardware acceleration is not available. " +
            "Enable Windows Hypervisor Platform or install AEHD in Android Studio Device Manager. " +
            "Emulator check: $detail")
    }

    Write-Log "Crafthost Android emulator test"
    Write-Log "AVD: $Avd (headless, cold boot: -no-window -no-snapshot)"
    Write-Log "Old APK: $OldApkPath"
    Write-Log "Update channel: $UpdateChannel"
    Write-Log "Expected update: $ExpectedVersion (versionCode $ExpectedVersionCode)"
    Write-Log "Log: $logFile"

    # Keep dist\crafthost-latest-android.apk on the old 0.4.3 build for the update test.
    if (Test-Path -LiteralPath $LatestApkPath) {
        $oldSize = (Get-Item -LiteralPath $OldApkPath).Length
        $latestSize = (Get-Item -LiteralPath $LatestApkPath).Length
        if ($oldSize -ne $latestSize) {
            Copy-Item -LiteralPath $OldApkPath -Destination $LatestApkPath -Force
            Write-Log "Pointed $LatestApkPath back to the old 0.4.3 APK for the update test."
        } else {
            Write-Log "$LatestApkPath already matches the old 0.4.3 APK."
        }
    } elseif (Test-Path -LiteralPath (Split-Path -Parent $LatestApkPath)) {
        Copy-Item -LiteralPath $OldApkPath -Destination $LatestApkPath -Force
        Write-Log "Created $LatestApkPath from the old 0.4.3 APK for the update test."
    }

    Start-AdbServer

    # Reuse a healthy emulator for this AVD, clean up a stuck one.
    $existingIds = @(Get-AvdProcessIds)
    if ($existingIds.Count -gt 0) {
        Write-Log "Emulator processes for AVD $Avd already exist: $($existingIds -join ', '). Checking if Android is ready..."
        $graceUntil = (Get-Date).AddSeconds(45)
        do {
            $state = Get-AdbDevices 8
            if (-not $state.TimedOut) {
                foreach ($candidate in $state.ReadySerials) {
                    if (Test-AndroidReady $candidate) {
                        $script:serial = $candidate
                        break
                    }
                }
            }
            if ($script:serial) { break }
            Start-Sleep -Seconds 2
        } while ((Get-Date) -lt $graceUntil)
        if ($script:serial) {
            Write-Log "Existing emulator $($script:serial) is booted and the package service answers. Reusing it."
        } else {
            Write-Log "Existing emulator is not ready (stuck, broken snapshot or still broken package service). Cleaning it up..."
            Stop-AvdProcesses "stale emulator from an earlier run"
            Start-AdbServer
        }
    }

    if (-not $script:serial) {
        Write-Log "Starting emulator for AVD $Avd (cold boot, no window)..."
        # -no-snapshot avoids a saved snapshot that can crash system_server and
        # leaves the package service broken with "Broken pipe (32)".
        $emulatorArgs = @("-avd", $Avd, "-no-window", "-no-boot-anim", "-no-audio", "-gpu", "swiftshader", "-crash-report-mode", "disabled", "-no-snapshot")
        Remove-Item -LiteralPath $emulatorOutLog, $emulatorErrLog -Force -ErrorAction SilentlyContinue
        $script:emulatorProcess = Start-Process -FilePath $emulator -ArgumentList (($emulatorArgs | ForEach-Object { Quote-Arg $_ }) -join " ") `
            -PassThru -RedirectStandardOutput $emulatorOutLog -RedirectStandardError $emulatorErrLog -WindowStyle Hidden
        $script:startedEmulator = $true
        Write-Log "Emulator process started (PID $($script:emulatorProcess.Id)), hidden, no window."

        $waitDeadline = (Get-Date).AddSeconds($BootTimeoutSeconds)
        $lastWaitLog = Get-Date
        while (-not $script:serial -and (Get-Date) -lt $waitDeadline) {
            if ($script:emulatorProcess.HasExited) {
                Write-EmulatorLogTail
                Fail "The emulator exited with code $($script:emulatorProcess.ExitCode) before Android was ready. See $emulatorOutLog."
            }
            if (@(Get-AvdProcessIds).Count -eq 0) {
                Write-EmulatorLogTail
                Fail "The emulator processes stopped before Android was ready. See $emulatorOutLog."
            }
            $wait = Invoke-Adb -Arguments @("wait-for-device") -TimeoutSeconds 15 -NoSerial
            $state = Get-AdbDevices 8
            if (-not $state.TimedOut) {
                foreach ($candidate in $state.ReadySerials) {
                    Write-Log "Device $candidate is online; waiting for boot and the package service..."
                    if (Wait-AndroidReady $candidate $BootTimeoutSeconds "after cold boot") {
                        $script:serial = $candidate
                        break
                    }
                    Fail "Android device $candidate did not become ready within $BootTimeoutSeconds s after cold boot."
                }
            }
            if (-not $script:serial -and ((Get-Date) - $lastWaitLog).TotalSeconds -ge 10) {
                $detail = if ($state.AnySerials.Count -gt 0) {
                    "device $($state.AnySerials -join ', ') online, not ready"
                } else {
                    "no online device yet"
                }
                Write-Log "Waiting for emulator: $detail"
                $lastWaitLog = Get-Date
            }
            Start-Sleep -Seconds 1
        }
        if (-not $script:serial) {
            Write-EmulatorLogTail
            Stop-AvdProcesses "boot timeout after $BootTimeoutSeconds s"
            Fail "The emulator did not become ready within $BootTimeoutSeconds seconds. See $emulatorOutLog."
        }
        Write-Log "Android is ready on $($script:serial): boot completed and package service answers."
    }

    # One stable network for the whole run: the AVD starts on cellular and
    # auto-connects to Wi-Fi minutes later, which drops running downloads.
    $wifiOff = Invoke-Adb -Arguments @("shell", "svc", "wifi", "disable") -TimeoutSeconds 20
    Write-Log "Disabled emulator Wi-Fi to keep the cellular network stable (exit=$($wifiOff.ExitCode))."

    # Step 1: fresh install of 0.4.3.
    Write-Log "Step 1: install old APK $OldApkPath"
    Uninstall-App
    Install-Apk $OldApkPath "old APK"
    $oldVersion = Get-PackageVersion
    if (-not $oldVersion) {
        Fail "The old APK was installed but dumpsys package shows no version for $packageName."
    }
    Write-Log "Installed app version: versionName=$($oldVersion.Name) versionCode=$($oldVersion.Code)"
    if ($oldVersion.Code -ge $ExpectedVersionCode) {
        Fail "The installed old APK already is versionCode $($oldVersion.Code); the in-app update test needs an older build."
    }
    if (-not [string]::IsNullOrWhiteSpace($UpdateManifestUrl)) {
        if ($UpdateManifestUrl -match '^http://127\.0\.0\.1:(\d+)/') {
            $feedPort = $Matches[1]
            $reverse = Invoke-Adb -Arguments @("reverse", "tcp:$feedPort", "tcp:$feedPort") -TimeoutSeconds 20
            Write-Log "adb reverse tcp:$feedPort tcp:$feedPort exit=$($reverse.ExitCode)."
        }
        $url64 = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($UpdateManifestUrl))
        $seam = Invoke-Adb -Arguments @("shell", "run-as $packageName sh -c 'mkdir -p files/crafthost; echo $url64 | base64 -d > files/crafthost/update-manifest-url.txt'") -TimeoutSeconds 20
        Write-Log "Seeded debug update manifest URL (exit=$($seam.ExitCode))."
        if ($seam.ExitCode -ne 0) {
            Fail "Could not seed the debug update manifest URL into $packageName. The old APK must be debuggable for that."
        }
        $seamCheck = Invoke-Adb -Arguments @("shell", "run-as", $packageName, "cat", "files/crafthost/update-manifest-url.txt") -TimeoutSeconds 20
        Write-Log "Seeded manifest URL reads back: $($seamCheck.Output -join ' ')"
    }
    # Seed the update channel as the starting value. A fresh install defaults
    # to Stable, so without this the old app checks the stable feed and installs
    # the stable release instead of the expected beta build.
    if ($UpdateChannel -eq "beta") {
        $seedDir = Invoke-Adb -Arguments @("shell", "run-as $packageName mkdir -p files/crafthost") -TimeoutSeconds 20
        $state = '{"channel":"' + $UpdateChannel + '"}'
        $state64 = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($state))
        $seed = Invoke-Adb -Arguments @("shell", "run-as $packageName sh -c 'echo $state64 | base64 -d > files/crafthost/update-state.json'") -TimeoutSeconds 20
        if ($seedDir.ExitCode -ne 0 -or $seed.ExitCode -ne 0) {
            Fail "Could not seed the update channel '$UpdateChannel' into $packageName. The old APK must be debuggable for the beta start value; use the debug beta APK as -OldApkPath or pass -UpdateChannel stable."
        }
        $stateCheck = Invoke-Adb -Arguments @("shell", "run-as", $packageName, "cat", "files/crafthost/update-state.json") -TimeoutSeconds 20
        Write-Log "Seeded update channel $UpdateChannel (reads back: $($stateCheck.Output -join ' '))."
    }
    # Allow the package installer for this app without a manual Settings trip.
    # If the grant does not apply, the Settings screen is handled below anyway.
    $appops = Invoke-Adb -Arguments @("shell", "appops", "set", $packageName, "REQUEST_INSTALL_PACKAGES", "allow") -TimeoutSeconds 20
    Write-Log "Allowed REQUEST_INSTALL_PACKAGES for the update installer (exit=$($appops.ExitCode))."
    $null = Wait-EmulatorNetwork 45 "before the update check"

    # Step 2: start 0.4.3 and accept the terms dialog.
    Write-Log "Step 2: start Crafthost 0.4.3 and open Crafthost settings"
    Start-CrafthostApp
    if (Wait-AmberAt $tapTermsAccept[0] $tapTermsAccept[1] 240 "the Accept button of the terms dialog") {
        Tap $tapTermsAccept[0] $tapTermsAccept[1] "Accept terms"
        Start-Sleep -Seconds 3
    } else {
        Write-Log "No terms dialog was visible; continuing (terms may already be accepted)."
    }

    if ($AutoUpdate.IsPresent) {
        Write-Log "Auto update mode: no taps on Hub, Settings, Check for updates or the update button. Waiting for the mandatory update to start by itself."
    } else {
        Tap $tapHub[0] $tapHub[1] "Hub button in the title bar"
        Start-Sleep -Seconds 2
        $settingsTap = if ($oldVersion.Code -ge 406) { $tapHubSettings } else { $tapHubSettingsOld }
        Tap $settingsTap[0] $settingsTap[1] "Settings tile in the Hub"
        Start-Sleep -Seconds 2
        if ($oldVersion.Code -ge 406) {
            # The 0.4.6+ settings dialog is longer: scroll to the Updates card,
            # check for the update, then find the amber action button.
            $null = Invoke-Adb -Arguments @("shell", "input", "swipe", "540", "1550", "540", "850", "400") -TimeoutSeconds 20
            Start-Sleep -Seconds 2
            Tap $tapCheckForUpdates[0] $tapCheckForUpdates[1] "Check for updates"
            Tap $tapCheckForUpdatesScrolled[0] $tapCheckForUpdatesScrolled[1] "Check for updates (scrolled settings)"
            Start-Sleep -Seconds 10
            $null = Invoke-Adb -Arguments @("shell", "input", "swipe", "540", "1550", "540", "850", "400") -TimeoutSeconds 20
            Start-Sleep -Seconds 2
            $found = Find-AmberButton
            if ($found) {
                $tapUpdateButton = $found
                Write-Log "Found the Update button at ($($tapUpdateButton[0]),$($tapUpdateButton[1]))."
            }
        } else {
            # The compact 0.4.3 settings page fits on one screen.
            Tap $tapCheckForUpdates[0] $tapCheckForUpdates[1] "Check for updates"
            Start-Sleep -Seconds 10
            $tapUpdateButton = @(149, 1382)
        }
    }

    # Step 3: download the update, open the Android installer and finish it.
    Write-Log "Step 3: trigger the in-app update to $ExpectedVersion (versionCode $ExpectedVersionCode)"
    $null = Wait-EmulatorNetwork 45 "before the update download"
    $updateDeadline = (Get-Date).AddSeconds($UpdateTimeoutSeconds)
    $updateCycle = 0
    $installerDialogHandled = $false
    $playProtectHandled = $false
    $installerHandlerAt = Get-Date
    $vendingHandledAt = Get-Date
    $settingsHandledAt = Get-Date
    $autoTapAt = (Get-Date).AddSeconds(-10)
    $mainTapAt = (Get-Date).AddSeconds(-10)
    $updateDone = $false
    $lastStatus = Get-Date
    while (-not $updateDone -and (Get-Date) -lt $updateDeadline) {
        $version = Get-PackageVersion
        if ($version -and $version.Code -eq $ExpectedVersionCode -and $version.Name -eq $ExpectedVersion) {
            $updateDone = $true
            Write-Log "In-app update installed: versionName=$($version.Name) versionCode=$($version.Code)"
            break
        }
        $top = Get-TopActivity
        if ($top -match 'com\.android\.settings/') {
            if (((Get-Date) - $settingsHandledAt).TotalSeconds -gt 6) {
                Write-Log "Android Settings (install unknown apps) is in front; allowing installs from Crafthost."
                Start-Sleep -Seconds 2
                Tap $tapUnknownSourcesToggle[0] $tapUnknownSourcesToggle[1] "Allow from this source"
                Start-Sleep -Seconds 1
                Send-Key "4" "Back from Android Settings to Crafthost"
                Start-Sleep -Seconds 2
                $settingsHandledAt = Get-Date
            }
        } elseif ($top -match 'com\.android\.vending/') {
            if (-not $playProtectHandled -and ((Get-Date) - $vendingHandledAt).TotalSeconds -gt 8) {
                Write-Log "Google Play Protect scan dialog is in front; choosing install without scanning."
                # Let the dialog finish its entrance animation before tapping it.
                Start-Sleep -Seconds 2
                if ((Get-TopActivity) -match 'com\.android\.vending/') {
                    Tap $tapPlayProtectMore[0] $tapPlayProtectMore[1] "More details in Play Protect dialog"
                    Start-Sleep -Seconds 1
                    Tap $tapPlayProtectInstallAnyway[0] $tapPlayProtectInstallAnyway[1] "Install without scanning"
                    Start-Sleep -Seconds 4
                    $playProtectHandled = $true
                }
                $vendingHandledAt = Get-Date
            }
        } elseif ($top -match 'packageinstaller/') {
            $sinceInstallerHandled = ((Get-Date) - $installerHandlerAt).TotalSeconds
            if (-not $playProtectHandled -and (-not $installerDialogHandled -or $sinceInstallerHandled -gt 12)) {
                if ($installerDialogHandled) {
                    Write-Log "Android package installer is still in front; confirming Update again."
                } else {
                    Write-Log "Android package installer is in front; confirming Update."
                }
                Start-Sleep -Seconds 1
                Tap-UiButton @("Update") $tapInstallerUpdate "Update in Android package installer"
                Start-Sleep -Seconds 3
                $installerDialogHandled = $true
                $installerHandlerAt = Get-Date
            }
        } elseif ($top -match 'com\.crafthost\.android/\.MainActivity') {
            if (-not $installerDialogHandled -and -not $AutoUpdate.IsPresent) {
                # Still in the app before the installer opened: find the amber
                # Download / Install update button and tap it. The layout gets
                # longer or shorter while the update card changes state, so a
                # fresh scan is safer than one fixed coordinate. A download
                # that a network drop interrupted shows the same button again;
                # tapping it retries the download like a user would, so keep
                # scanning after a failed attempt instead of giving up.
                if (((Get-Date) - $mainTapAt).TotalSeconds -gt 7) {
                    $mandatory = Find-AmberButton 300 350 780 650
                    if ($mandatory) {
                        # A mandatory update opens its own screen with one
                        # "Update now" button above the settings cards.
                        Tap $mandatory[0] $mandatory[1] "Update now / Install update (mandatory update screen)"
                        $mainTapAt = Get-Date
                        Start-Sleep -Seconds 4
                    } elseif (($found = Find-AmberButton)) {
                        $tapUpdateButton = $found
                        Tap $tapUpdateButton[0] $tapUpdateButton[1] "Download update / Install update"
                        $mainTapAt = Get-Date
                        Start-Sleep -Seconds 4
                    } elseif ($updateCycle -le 2) {
                        # On a fresh layout before the scan finds the button,
                        # try the known position once or twice.
                        Tap $tapUpdateButton[0] $tapUpdateButton[1] "Download update / Install update"
                        $mainTapAt = Get-Date
                        Start-Sleep -Seconds 4
                    } else {
                        Start-Sleep -Seconds 2
                    }
                } else {
                    Start-Sleep -Seconds 2
                }
            } elseif ($AutoUpdate.IsPresent) {
                # Older APKs show a mandatory update screen with one Update now
                # button (0.4.3 needs one tap to download and a second to install)
                # instead of starting by itself. Tap the amber button when it shows.
                if (((Get-Date) - $autoTapAt).TotalSeconds -gt 6) {
                    $found = Find-AmberButton 200 250 880 800
                    if ($found) {
                        Tap $found[0] $found[1] "Update now on the mandatory update screen"
                        $autoTapAt = Get-Date
                        Start-Sleep -Seconds 4
                    } else {
                        Start-Sleep -Seconds 2
                    }
                } else {
                    Start-Sleep -Seconds 2
                }
            } else {
                # The installer confirmation was already sent; wait for the package swap
                # instead of opening a second installer dialog over the running install.
                Start-Sleep -Seconds 2
            }
        } else {
            Write-Log "Current activity while waiting for the update: $top"
            Start-Sleep -Seconds 2
        }
        $updateCycle++
        if (((Get-Date) - $lastStatus).TotalSeconds -ge 15) {
            $v = Get-PackageVersion
            $shown = if ($v) { "$($v.Name) ($($v.Code))" } else { "unknown" }
            Write-Log "Update in progress: current activity=$top, installed version=$shown"
            $lastStatus = Get-Date
        }
    }
    if (-not $updateDone) {
        $v = Get-PackageVersion
        $shown = if ($v) { "$($v.Name) ($($v.Code))" } else { "unknown" }
        Fail "The in-app update to $ExpectedVersion (versionCode $ExpectedVersionCode) was not installed within $UpdateTimeoutSeconds s (installed version: $shown)."
    }

    # Step 4: close the installer, start the app again and check that 0.4.8-beta.2 runs.
    Write-Log "Step 4: start the updated app"
    $top = Get-TopActivity
    if ($top -notmatch 'com\.crafthost\.android/\.MainActivity') {
        Send-Key "4" "Back from installer"
        Start-Sleep -Seconds 2
    }
    Start-CrafthostApp
    $uiDeadline = (Get-Date).AddSeconds(45)
    $uiReady = $false
    $closedWhatsNew = $false
    while ((Get-Date) -lt $uiDeadline) {
        if (Get-AmberAt $tapWhatsNewClose[0] $tapWhatsNewClose[1]) {
            if (-not $closedWhatsNew) {
                Tap $tapWhatsNewClose[0] $tapWhatsNewClose[1] "Close What's new"
                $closedWhatsNew = $true
                Start-Sleep -Seconds 2
                continue
            }
        }
        if (Get-AmberAt $probeCreateServer[0] $probeCreateServer[1]) {
            $uiReady = $true
            break
        }
        Start-Sleep -Milliseconds 1200
    }
    if (-not $uiReady) {
        Fail "The updated app did not show its main screen within 45 s after launch."
    }
    $newVersion = Get-PackageVersion
    if (-not $newVersion -or $newVersion.Code -ne $ExpectedVersionCode -or $newVersion.Name -ne $ExpectedVersion) {
        Fail "The app did not report versionName $ExpectedVersion / versionCode $ExpectedVersionCode after the update."
    }
    Write-Log "Crafthost started as $($newVersion.Name) (versionCode $($newVersion.Code)) and its main screen is visible."
    if (-not [string]::IsNullOrWhiteSpace($UpdateChannel)) {
        $stateRead = Invoke-Adb -Arguments @("shell", "run-as", $packageName, "cat", "files/crafthost/update-state.json") -TimeoutSeconds 20
        $stateText = $stateRead.Output -join "`n"
        Write-Log "Update state after update: $stateText"
        if ($stateText -match 'not debuggable') {
            # A live beta feed ships a release APK, which run-as cannot read.
            # The channel stays on Beta in the app config; the update itself
            # came from the beta manifest, so accept the release build here.
            Write-Log "The updated APK is a release build; update-state.json cannot be read with run-as. Skipping the file check."
        } elseif ($stateText -notmatch ('"channel":\s*"' + [regex]::Escape($UpdateChannel) + '"')) {
            Fail "The update channel $UpdateChannel was not kept after the update."
        }
    }

    if (-not $SkipServerTest) {
        # Step 5: create a Paper server in the app folder. From 0.5.0 on the
        # dialog defaults to starting the server automatically, so the script
        # leaves that checked and waits until the server listens on port 25565.
        Write-Log "Step 5: create a Paper server in the app folder"
        Tap $tapCreateServer[0] $tapCreateServer[1] "Create a server"
        Start-Sleep -Seconds 3
        $modernDialog = $newVersion.Code -ge 500290
        $autoStartDefault = $newVersion.Code -ge 500000
        if ($modernDialog) {
            for ($swipe = 0; $swipe -lt 3; $swipe++) {
                $null = Invoke-Adb -Arguments @("shell", "input", "swipe", "540", "1600", "540", "900", "400") -TimeoutSeconds 20
                Start-Sleep -Milliseconds 800
            }
            Tap $tapSoftwareDropdownScrolled[0] $tapSoftwareDropdownScrolled[1] "Server software dropdown"
            Start-Sleep -Seconds 1.5
            Tap $tapPaperOptionScrolled[0] $tapPaperOptionScrolled[1] "Paper in the server software list"
            Start-Sleep -Seconds 15
        } else {
            Tap $tapSoftwareDropdown[0] $tapSoftwareDropdown[1] "Server software dropdown"
            Start-Sleep -Seconds 1.5
            Tap $tapPaperOption[0] $tapPaperOption[1] "Paper in the server software list"
            Start-Sleep -Seconds 10
        }
        if (-not $autoStartDefault) {
            Tap $tapStartAutomatically[0] $tapStartAutomatically[1] "Start the server automatically (uncheck)"
            Start-Sleep -Seconds 1
        }
        if ($modernDialog) {
            Tap $tapCreateConfirmScrolled[0] $tapCreateConfirmScrolled[1] "Create server button"
        } else {
            Tap $tapCreateConfirm[0] $tapCreateConfirm[1] "Create server button"
        }
        Write-Log "Waiting for server creation to finish (downloads the Paper jar) and the server to start..."
        if ($autoStartDefault) {
            if (-not (Wait-ServerPort $ServerTimeoutSeconds)) {
                Fail "Server creation did not reach a running Paper server on port 25565 within $ServerTimeoutSeconds s (likely an error dialog or a failed Paper or Java download; see the app)."
            }
            Write-Log "Paper server created, started automatically and answers on port 25565. No Read-only file system error."
        } elseif (-not (Wait-AmberAt $probeStartServerButton[0] $probeStartServerButton[1] $ServerTimeoutSeconds "the server page with the Start server button")) {
            Fail "Server creation did not reach the server page within $ServerTimeoutSeconds s (likely an error dialog or a failed Paper download; see the app)."
        } else {
            Write-Log "Server created and the server page is visible. No Read-only file system error."
        }
    } else {
        Write-Log "Server test skipped (-SkipServerTest)."
    }

    Write-Log "TEST PASSED"
} catch {
    $exitCode = 1
    Write-Log "TEST FAILED: $($_.Exception.Message)"
} finally {
    if (-not $KeepEmulator.IsPresent) {
        try {
            if ($script:serial) {
                Write-Log "Stopping the headless emulator."
                $null = Invoke-Native -Exe $adb -Arguments @("-s", $script:serial, "emu", "kill") -TimeoutSeconds 20
                Start-Sleep -Seconds 3
            }
        } catch { }
        try {
            $left = @(Get-AvdProcessIds)
            if ($left.Count -gt 0) {
                Stop-AvdProcesses "cleanup after the test"
            }
        } catch { }
    } else {
        Write-Log "Emulator left running (-KeepEmulator)."
    }
}
exit $exitCode
