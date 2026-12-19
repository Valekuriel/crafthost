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

The emulator window starts minimized, so it does not take focus while Joris
works. Use -Headless to run without a window, for example on a build machine.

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
    [int]$BootTimeoutSeconds = 240
)

$ErrorActionPreference = "Stop"
$packageName = "com.crafthost.android"
$activityName = "$packageName/.MainActivity"
$repoRoot = Split-Path -Parent $PSScriptRoot
if ([string]::IsNullOrWhiteSpace($ApkPath)) {
    $ApkPath = Join-Path $repoRoot "dist\crafthost-latest-android.apk"
}

function Fail([string]$message) {
    throw $message
}

# Runs a console tool and captures stdout and stderr without letting Windows
# PowerShell 5.1 treat a harmless stderr warning (for example "Activity not
# started" on a second app start) as a fatal NativeCommandError.
function Invoke-Native([string]$exe, [string[]]$arguments) {
    $previous = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    try {
        $output = @(& $exe @arguments 2>&1 | ForEach-Object { "$_" })
        $code = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $previous
    }
    [pscustomobject]@{
        Output = $output
        ExitCode = $code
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

$avdList = Invoke-Native $emulator @("-list-avds")
if ($avdList.ExitCode -ne 0) {
    Fail "Could not read the Android virtual devices from $emulator."
}
$avds = @($avdList.Output | ForEach-Object { $_.Trim() } | Where-Object { $_ })
if ($avds -notcontains $Avd) {
    $known = if ($avds.Count -gt 0) { $avds -join ", " } else { "none" }
    Fail "The AVD '$Avd' does not exist. Known AVDs: $known."
}

$accel = Invoke-Native $emulator @("-accel-check")
if ($accel.ExitCode -ne 0) {
    $detail = ($accel.Output -join " ").Trim()
    Fail ("The Android emulator cannot start: hardware acceleration is not available. " +
        "Enable Windows Hypervisor Platform or install AEHD in Android Studio Device Manager. " +
        "Emulator check: $detail")
}

Write-Host "Android test setup"
Write-Host "AVD: $Avd"
Write-Host "APK: $ApkPath"
Write-Host ""

$markerDir = Join-Path $env:LOCALAPPDATA "Crafthost\android-emulator-test"
$markerFile = Join-Path $markerDir "installed.marker"

$adbOutLog = Join-Path $env:TEMP "crafthost-adb-start.out.log"
$adbErrLog = Join-Path $env:TEMP "crafthost-adb-start.err.log"
Remove-Item -LiteralPath $adbOutLog, $adbErrLog -Force -ErrorAction SilentlyContinue
$adbStart = Start-Process -FilePath $adb -ArgumentList "start-server" -WindowStyle Hidden -PassThru -RedirectStandardOutput $adbOutLog -RedirectStandardError $adbErrLog
$null = $adbStart.Handle
$adbStart.WaitForExit()
if ($adbStart.ExitCode -ne 0) {
    $adbError = @()
    foreach ($log in @($adbErrLog, $adbOutLog)) {
        if (Test-Path -LiteralPath $log) {
            $adbError += @(Get-Content -LiteralPath $log -ErrorAction SilentlyContinue)
        }
    }
    Fail ("adb start-server failed with exit code $($adbStart.ExitCode). " + ($adbError -join " ").Trim())
}

function Get-EmulatorSerial {
    $result = Invoke-Native $adb @("devices")
    foreach ($line in $result.Output) {
        if ($line -match '^(emulator-\d+)\s+') {
            if ($line -match '^(emulator-\d+)\s+device$') {
                return $Matches[1]
            }
        }
    }
    return $null
}

function Has-EmulatorProcess {
    $result = Invoke-Native $adb @("devices")
    return [bool]($result.Output | Where-Object { $_ -match '^emulator-\d+\s+' })
}

function Initialize-WindowHelper {
    if ("CrafthostWindow" -as [type]) {
        return
    }
    Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
using System.Text;
public static class CrafthostWindow {
    private delegate bool EnumWindowsProc(IntPtr hWnd, IntPtr lParam);
    [DllImport("user32.dll")] private static extern bool EnumWindows(EnumWindowsProc callback, IntPtr lParam);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] private static extern int GetWindowText(IntPtr hWnd, StringBuilder text, int count);
    [DllImport("user32.dll")] private static extern bool ShowWindow(IntPtr hWnd, int command);
    public static IntPtr Find(string titlePrefix) {
        IntPtr found = IntPtr.Zero;
        EnumWindows((window, state) => {
            var text = new StringBuilder(256);
            GetWindowText(window, text, text.Capacity);
            if (text.ToString().StartsWith(titlePrefix, StringComparison.Ordinal)) {
                found = window;
                return false;
            }
            return true;
        }, IntPtr.Zero);
        return found;
    }
    public static bool Hide(IntPtr window) {
        return ShowWindow(window, 0);
    }
    public static bool ShowNoActivate(IntPtr window) {
        return ShowWindow(window, 4);
    }
}
"@
}

function Show-EmulatorWindowNoFocus {
    $deadline = (Get-Date).AddSeconds(15)
    do {
        $handle = [CrafthostWindow]::Find("Android Emulator")
        if ($handle -ne [IntPtr]::Zero) {
            [CrafthostWindow]::ShowNoActivate($handle) | Out-Null
            return $true
        }
        Start-Sleep -Milliseconds 500
    } while ((Get-Date) -lt $deadline)
    return $false
}

$startedEmulator = $false
$serial = Get-EmulatorSerial
if ($serial) {
    Write-Host "An Android emulator is already running."
    $emulatorProcess = $null
} elseif (Has-EmulatorProcess) {
    Write-Host "An Android emulator is already starting. Waiting for it..."
    $emulatorProcess = $null
} else {
    Write-Host "Starting emulator..."
    $emulatorArgs = @("-avd", $Avd, "-no-boot-anim", "-no-audio")
    if ($Headless) {
        $emulatorArgs += @("-no-window", "-no-snapshot-save")
    }
    $startedEmulator = $true
    $logOut = Join-Path $env:TEMP "crafthost-android-emulator.out.log"
    $logErr = Join-Path $env:TEMP "crafthost-android-emulator.err.log"
    Remove-Item -LiteralPath $logOut, $logErr -Force -ErrorAction SilentlyContinue
    $startParams = @{
        FilePath = $emulator
        ArgumentList = $emulatorArgs
        PassThru = $true
        RedirectStandardOutput = $logOut
        RedirectStandardError = $logErr
    }
    if (-not $Headless) {
        # Hide the launcher console; the Qt window is hidden by the boot loop
        # below as soon as it appears, then shown again without activation.
        $startParams.WindowStyle = "Hidden"
    }
    $emulatorProcess = Start-Process @startParams
}

Write-Host "Waiting for Android to finish booting..."
$windowHidden = $Headless -or -not $startedEmulator
if ($startedEmulator -and -not $Headless) {
    Initialize-WindowHelper
}
$deadline = (Get-Date).AddSeconds($BootTimeoutSeconds)
$nextAdbCheck = Get-Date
$booted = $false
while ((Get-Date) -lt $deadline) {
    # Hide the emulator window as soon as it appears so it cannot take focus.
    # The window is shown again without activation after the app has started.
    if (-not $windowHidden) {
        $handle = [CrafthostWindow]::Find("Android Emulator")
        if ($handle -ne [IntPtr]::Zero) {
            [CrafthostWindow]::Hide($handle) | Out-Null
            $windowHidden = $true
            continue
        }
    }
    if ($emulatorProcess -and $emulatorProcess.HasExited) {
        $detail = @()
        foreach ($log in @($logErr, $logOut)) {
            if ($log -and (Test-Path -LiteralPath $log)) {
                $tail = @(Get-Content -LiteralPath $log -Tail 12 -ErrorAction SilentlyContinue)
                if ($tail.Count -gt 0) {
                    $detail += $tail
                }
            }
        }
        $detailText = ($detail -join [Environment]::NewLine).Trim()
        $message = "The emulator exited before Android finished booting (exit code $($emulatorProcess.ExitCode)). " +
            "Check the AVD, the Android SDK and the hypervisor."
        if ($detailText) {
            $message += [Environment]::NewLine + $detailText
        }
        Fail $message
    }
    if ((Get-Date) -lt $nextAdbCheck) {
        Start-Sleep -Milliseconds 50
        continue
    }
    $nextAdbCheck = (Get-Date).AddMilliseconds(700)
    $devices = Invoke-Native $adb @("devices")
    foreach ($line in $devices.Output) {
        if ($line -match '^(emulator-\d+)\s+device$') {
            $candidate = $Matches[1]
            $prop = Invoke-Native $adb @("-s", $candidate, "shell", "getprop", "sys.boot_completed")
            if (($prop.Output -join "").Trim() -eq "1") {
                $serial = $candidate
                $booted = $true
                break
            }
        }
    }
    if ($booted) {
        break
    }
}
if (-not $booted -or -not $serial) {
    $hint = if ($Headless) {
        "Try without -Headless to see the emulator window."
    } else {
        "Look at the emulator window for an error message."
    }
    Fail "The emulator did not finish booting within $BootTimeoutSeconds seconds. $hint"
}

$installed = Invoke-Native $adb @("-s", $serial, "shell", "pm", "path", $packageName)
$appInstalled = [bool](($installed.Output -join "`n") -match '(?m)^package:')
$markerPresent = Test-Path -LiteralPath $markerFile
$install = $ForceInstall.IsPresent -or -not $markerPresent -or -not $appInstalled
if ($install) {
    if ($ForceInstall.IsPresent) {
        Write-Host "Installing app (requested with -ForceInstall)..."
    } else {
        Write-Host "Installing app (first time only)..."
    }
    $installResult = Invoke-Native $adb @("-s", $serial, "install", "-r", $ApkPath)
    $installText = ($installResult.Output -join [Environment]::NewLine)
    if ($installResult.ExitCode -ne 0 -or $installText -match '(?i)Failure') {
        Fail ("adb install failed with exit code $($installResult.ExitCode)." + [Environment]::NewLine + $installText)
    }
    New-Item -ItemType Directory -Force -Path $markerDir | Out-Null
    $stamp = Get-Date -Format "yyyy-MM-dd HH:mm:ss"
    @(
        "installed=$stamp"
        "avd=$Avd"
        "device=$serial"
        "apk=$ApkPath"
    ) | Set-Content -LiteralPath $markerFile -Encoding ASCII
    Write-Host "Installed. Marker written to $markerFile"
} else {
    Write-Host "App already installed; skipping install (marker found)."
    Write-Host "Use -ForceInstall to install the APK again."
}

function Test-AppResumed {
    $activity = Invoke-Native $adb @("-s", $serial, "shell", "dumpsys", "activity", "activities")
    $activityText = $activity.Output -join "`n"
    if ($activityText -notmatch '(?m)topResumedActivity=.*com\.crafthost\.android/\.MainActivity') {
        return $false
    }
    $window = Invoke-Native $adb @("-s", $serial, "shell", "dumpsys", "window")
    $windowText = $window.Output -join "`n"
    return [bool]($windowText -match '(?m)mCurrentFocus=Window\{.*com\.crafthost\.android')
}

function Wait-AppResumed([int]$seconds) {
    $until = (Get-Date).AddSeconds($seconds)
    while ((Get-Date) -lt $until) {
        if (Test-AppResumed) {
            return $true
        }
        Start-Sleep -Milliseconds 400
    }
    return $false
}

Write-Host "Starting app..."
$launchOutput = @()
if (-not (Test-AppResumed)) {
    for ($attempt = 0; $attempt -lt 2; $attempt++) {
        if ($attempt -gt 0) {
            # A stale task from an earlier boot can block the first launch.
            Invoke-Native $adb @("-s", $serial, "shell", "am", "force-stop", $packageName) | Out-Null
            Start-Sleep -Seconds 1
        }
        $launch = Invoke-Native $adb @("-s", $serial, "shell", "am", "start", "-n", $activityName)
        $launchOutput = $launch.Output
        $launchText = ($launch.Output -join "`n")
        if ($launch.ExitCode -ne 0 -or $launchText -match '(?i)Error|does not exist') {
            Fail ("Could not start $packageName." + [Environment]::NewLine + ($launch.Output -join [Environment]::NewLine))
        }
        if (Wait-AppResumed 10) {
            break
        }
    }
}
if (-not (Test-AppResumed)) {
    Fail ("Crafthost did not come to the front screen after launch." + [Environment]::NewLine + ($launchOutput -join [Environment]::NewLine))
}

Write-Host "App started."
Write-Host "Emulator $serial is ready."
if ($Headless) {
    Write-Host "Running headless (-no-window)."
} elseif ($startedEmulator) {
    if (Show-EmulatorWindowNoFocus) {
        Write-Host "The emulator window is ready. It did not take focus; click it to test the app."
    } else {
        Write-Host "The emulator is running, but its window could not be shown automatically. Open it from the taskbar."
    }
} else {
    Write-Host "Use the running emulator window to test the app."
}
