#Requires -Version 5.1
<#
.SYNOPSIS
Starts the Android test emulator and installs the latest Crafthost APK only once.

.DESCRIPTION
On the first run (no marker file) the script starts the AVD, waits until Android
is booted, installs dist\crafthost-latest-android.apk with "adb install -r",
writes a marker file under %LOCALAPPDATA%\Crafthost\android-emulator-test and
starts the app.

On later runs it only starts the emulator, waits for boot and starts the app.
It never reinstalls the APK, so in-app updates can be tested. Use -ForceInstall
to install the APK again on purpose.

The starter never waits for window focus, key presses or a visible window. It
prints timestamped progress lines, writes the same lines to launcher.log in the
marker folder, and uses a timeout for every step. If an emulator for this AVD
is left over from an earlier run and does not answer on adb, the script stops
only that AVD's emulator and qemu processes and starts fresh.

.PARAMETER ForceInstall
Install the APK again even when the marker file exists.

.PARAMETER ApkPath
APK to install. Defaults to dist\crafthost-latest-android.apk next to the repo.

.PARAMETER Headless
Start the emulator with -no-window and without a visible emulator window.
#>
[CmdletBinding()]
param(
    [string]$Avd = "Medium_Phone_API_37.0",
    [string]$Sdk = "C:\Users\Joris\AppData\Local\Android\Sdk",
    [string]$ApkPath = "",
    [switch]$ForceInstall,
    [switch]$Headless,
    [int]$BootTimeoutSeconds = 300,
    [int]$AdbTimeoutSeconds = 10,
    [int]$InstallTimeoutSeconds = 240,
    [int]$LaunchTimeoutSeconds = 60
)

$ErrorActionPreference = "Stop"
$packageName = "com.crafthost.android"
$activityName = "$packageName/.MainActivity"
$repoRoot = Split-Path -Parent $PSScriptRoot
if ([string]::IsNullOrWhiteSpace($ApkPath)) {
    $ApkPath = Join-Path $repoRoot "dist\crafthost-latest-android.apk"
}

$markerDir = Join-Path $env:LOCALAPPDATA "Crafthost\android-emulator-test"
$markerFile = Join-Path $markerDir "installed.marker"
$logFile = Join-Path $markerDir "launcher.log"
$emulatorOutLog = Join-Path $markerDir "emulator.out.log"
$emulatorErrLog = Join-Path $markerDir "emulator.err.log"

if (-not (Test-Path -LiteralPath $markerDir)) {
    New-Item -ItemType Directory -Force -Path $markerDir | Out-Null
}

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
if (-not (Test-Path -LiteralPath $ApkPath)) {
    Fail "APK not found at $ApkPath. Put the newest Android APK at dist\crafthost-latest-android.apk (or pass -ApkPath) and try again."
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
    $result = Invoke-Native -Exe $adb -Arguments @("devices") -TimeoutSeconds $timeoutSeconds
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
    $null = Invoke-Native -Exe $adb -Arguments @("start-server") -TimeoutSeconds $AdbTimeoutSeconds
    # A stale adb server can block. Stop all adb processes once and retry.
    $check = Invoke-Native -Exe $adb -Arguments @("version") -TimeoutSeconds $AdbTimeoutSeconds
    if ($check.TimedOut -or $check.ExitCode -ne 0) {
        Write-Log "adb did not answer; restarting adb server..."
        $null = Invoke-Native -Exe $adb -Arguments @("kill-server") -TimeoutSeconds 10
        Get-Process -Name "adb" -ErrorAction SilentlyContinue | ForEach-Object {
            try { Stop-Process -Id $_.Id -Force -ErrorAction Stop } catch { }
        }
        Start-Sleep -Seconds 1
        $retry = Invoke-Native -Exe $adb -Arguments @("start-server") -TimeoutSeconds $AdbTimeoutSeconds
        if ($retry.TimedOut) {
            Fail "adb start-server did not answer within $AdbTimeoutSeconds seconds. Close other Android tools and try again."
        }
        $check = Invoke-Native -Exe $adb -Arguments @("version") -TimeoutSeconds $AdbTimeoutSeconds
        if ($check.TimedOut -or $check.ExitCode -ne 0) {
            Fail ("adb still does not answer after a restart. " + (($retry.Output + $check.Output) -join " ").Trim())
        }
    }
    Write-Log "adb server is ready."
}

function Test-DeviceBooted([string]$serial) {
    $prop = Invoke-Native -Exe $adb -Arguments @("-s", $serial, "shell", "getprop", "sys.boot_completed") -TimeoutSeconds $AdbTimeoutSeconds
    if ($prop.TimedOut) {
        return $false
    }
    return (($prop.Output -join "").Trim() -eq "1")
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

    Write-Log "Android test setup"
    Write-Log "AVD: $Avd"
    Write-Log "APK: $ApkPath"
    Write-Log "Log: $logFile"

    Start-AdbServer

    # Reuse a healthy emulator for this AVD, clean up a stuck one.
    $serial = $null
    $startedEmulator = $false
    $existingIds = @(Get-AvdProcessIds)
    if ($existingIds.Count -gt 0) {
        Write-Log "Emulator processes for AVD $Avd already exist: $($existingIds -join ', '). Checking if they answer..."
        $graceUntil = (Get-Date).AddSeconds(15)
        do {
            $state = Get-AdbDevices 8
            if (-not $state.TimedOut) {
                foreach ($candidate in $state.ReadySerials) {
                    if (Test-DeviceBooted $candidate) {
                        $serial = $candidate
                        break
                    }
                }
            }
            if ($serial) { break }
            Start-Sleep -Seconds 1
        } while ((Get-Date) -lt $graceUntil)
        if ($serial) {
            Write-Log "Existing emulator $serial is booted. Reusing it."
        } else {
            Write-Log "Existing emulator is not responding on adb (stuck or crashed). Cleaning it up..."
            Stop-AvdProcesses "stale emulator from an earlier run"
            Start-AdbServer
        }
    }

    if (-not $serial) {
        Write-Log "Starting emulator for AVD $Avd ..."
        $emulatorArgs = @("-avd", $Avd, "-no-boot-anim", "-no-audio", "-gpu", "swiftshader", "-crash-report-mode", "disabled")
        if ($Headless) {
            $emulatorArgs += @("-no-window", "-no-snapshot-save")
        }
        Remove-Item -LiteralPath $emulatorOutLog, $emulatorErrLog -Force -ErrorAction SilentlyContinue
        $emulatorProcess = Start-Process -FilePath $emulator -ArgumentList (($emulatorArgs | ForEach-Object { Quote-Arg $_ }) -join " ") `
            -PassThru -RedirectStandardOutput $emulatorOutLog -RedirectStandardError $emulatorErrLog `
            -WindowStyle $(if ($Headless) { "Hidden" } else { "Minimized" })
        $startedEmulator = $true
        Write-Log "Emulator process started (PID $($emulatorProcess.Id)). The starter does not depend on window focus."
    }

    if (-not $serial) {
        Write-Log "Waiting for Android to finish booting (timeout $BootTimeoutSeconds s)..."
        $bootDeadline = (Get-Date).AddSeconds($BootTimeoutSeconds)
        $lastStatusLog = Get-Date
        $lastState = "no device yet"
        while (-not $serial -and (Get-Date) -lt $bootDeadline) {
            if ($startedEmulator) {
                if ($emulatorProcess.HasExited) {
                    Write-Log "Emulator process exited with code $($emulatorProcess.ExitCode) before boot finished."
                    Write-EmulatorLogTail
                    Fail "The emulator exited before Android finished booting (exit code $($emulatorProcess.ExitCode)). Check the AVD, the Android SDK and the hypervisor. See $emulatorOutLog."
                }
                if (@(Get-AvdProcessIds).Count -eq 0) {
                    Write-Log "Emulator processes are gone before boot finished."
                    Write-EmulatorLogTail
                    Fail "The emulator stopped before Android finished booting. See $emulatorOutLog."
                }
            }
            $state = Get-AdbDevices 8
            if ($state.TimedOut) {
                $lastState = "adb devices timed out"
                $null = Invoke-Native -Exe $adb -Arguments @("start-server") -TimeoutSeconds $AdbTimeoutSeconds
            } elseif ($state.AnySerials.Count -eq 0) {
                $lastState = "no device yet"
            } else {
                foreach ($candidate in $state.ReadySerials) {
                    if (Test-DeviceBooted $candidate) {
                        $serial = $candidate
                        break
                    }
                }
                if (-not $serial) {
                    $lastState = "device $($state.AnySerials -join ', ') online, boot not complete"
                }
            }
            if ($serial) { break }
            if (((Get-Date) - $lastStatusLog).TotalSeconds -ge 10) {
                $elapsed = [int]([TimeSpan]((Get-Date) - $bootDeadline.AddSeconds(-$BootTimeoutSeconds))).TotalSeconds
                Write-Log "Still booting... ${elapsed}s elapsed, $lastState"
                $lastStatusLog = Get-Date
            }
            Start-Sleep -Milliseconds 1000
        }
        if (-not $serial) {
            if ($startedEmulator) {
                Write-EmulatorLogTail
                Stop-AvdProcesses "boot timeout after $BootTimeoutSeconds s"
            }
            $hint = if ($Headless) {
                "Try without -Headless to see the emulator window."
            } else {
                "Check the emulator window and the emulator logs in $markerDir."
            }
            Fail "The emulator did not finish booting within $BootTimeoutSeconds seconds ($lastState). $hint"
        }
        Write-Log "Android boot finished on $serial."
    }

    $installed = Invoke-Native -Exe $adb -Arguments @("-s", $serial, "shell", "pm", "path", $packageName) -TimeoutSeconds 20
    $appInstalled = (-not $installed.TimedOut) -and [bool](($installed.Output -join "`n") -match '(?m)^package:')
    $markerPresent = Test-Path -LiteralPath $markerFile
    $install = $ForceInstall.IsPresent -or -not $markerPresent -or -not $appInstalled
    if ($install) {
        if ($ForceInstall.IsPresent) {
            Write-Log "Installing app (requested with -ForceInstall, timeout $InstallTimeoutSeconds s)..."
        } elseif (-not $appInstalled) {
            Write-Log "Installing app (app is not installed on this AVD, timeout $InstallTimeoutSeconds s)..."
        } else {
            Write-Log "Installing app (first time only, timeout $InstallTimeoutSeconds s)..."
        }
        $installResult = Invoke-Native -Exe $adb -Arguments @("-s", $serial, "install", "-r", $ApkPath) -TimeoutSeconds $InstallTimeoutSeconds
        if ($installResult.TimedOut) {
            Fail "adb install did not finish within $InstallTimeoutSeconds seconds. Check the emulator and try again."
        }
        $installText = ($installResult.Output -join [Environment]::NewLine)
        if ($installResult.ExitCode -ne 0 -or $installText -match '(?i)Failure') {
            Fail ("adb install failed with exit code $($installResult.ExitCode)." + [Environment]::NewLine + $installText)
        }
        $stamp = Get-Date -Format "yyyy-MM-dd HH:mm:ss"
        @(
            "installed=$stamp"
            "avd=$Avd"
            "device=$serial"
            "apk=$ApkPath"
        ) | Set-Content -LiteralPath $markerFile -Encoding ASCII
        Write-Log "Installed. Marker written to $markerFile"
    } else {
        Write-Log "App already installed; skipping install (marker found). Use -ForceInstall to install the APK again."
    }

    # Only the resumed activity is checked. The window focus is never required,
    # because the emulator window may stay in the background.
    function Test-AppResumed {
        $activity = Invoke-Native -Exe $adb -Arguments @("-s", $serial, "shell", "dumpsys", "activity", "activities") -TimeoutSeconds 15
        if ($activity.TimedOut) {
            return $false
        }
        $activityText = $activity.Output -join "`n"
        return [bool]($activityText -match '(?m)topResumedActivity=.*com\.crafthost\.android/\.MainActivity')
    }

    function Wait-AppResumed([int]$seconds) {
        $until = (Get-Date).AddSeconds($seconds)
        while ((Get-Date) -lt $until) {
            if (Test-AppResumed) {
                return $true
            }
            Start-Sleep -Milliseconds 500
        }
        return $false
    }

    Write-Log "Starting app..."
    $launchOutput = @()
    if (-not (Test-AppResumed)) {
        $attempts = 2
        $perAttempt = [Math]::Max(10, [int]($LaunchTimeoutSeconds / $attempts))
        for ($attempt = 0; $attempt -lt $attempts; $attempt++) {
            if ($attempt -gt 0) {
                # A stale task from an earlier boot can block the first launch.
                Write-Log "App not resumed yet; retrying after force-stop..."
                $null = Invoke-Native -Exe $adb -Arguments @("-s", $serial, "shell", "am", "force-stop", $packageName) -TimeoutSeconds 15
                Start-Sleep -Seconds 1
            }
            $launch = Invoke-Native -Exe $adb -Arguments @("-s", $serial, "shell", "am", "start", "-n", $activityName) -TimeoutSeconds 20
            $launchOutput = $launch.Output
            if ($launch.TimedOut) {
                Write-Log "am start timed out; trying again..."
                continue
            }
            $launchText = ($launch.Output -join "`n")
            if ($launch.ExitCode -ne 0 -or $launchText -match '(?i)Error|does not exist') {
                Fail ("Could not start $packageName." + [Environment]::NewLine + ($launch.Output -join [Environment]::NewLine))
            }
            if (Wait-AppResumed $perAttempt) {
                break
            }
        }
    }
    if (-not (Test-AppResumed)) {
        Fail ("Crafthost did not come to the front screen within $LaunchTimeoutSeconds seconds after launch." +
            [Environment]::NewLine + ($launchOutput -join [Environment]::NewLine))
    }

    Write-Log "App started."
    Write-Log "Emulator $serial is ready."
    if ($Headless) {
        Write-Log "Running headless (-no-window)."
    } else {
        Write-Log "The emulator window may be behind other windows. Click it to test the app; the starter does not need focus."
    }
} catch {
    Write-Log "ERROR: $($_.Exception.Message)"
    exit 1
}
exit 0
