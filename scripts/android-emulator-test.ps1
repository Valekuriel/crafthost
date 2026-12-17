#Requires -Version 5.1
<#
.SYNOPSIS
Starts the Android test emulator and installs the latest Crafthost APK only once.

.DESCRIPTION
On the first run (no marker file) the script starts the AVD, waits until Android
is booted, installs dist\crafthost-latest-android.apk with "adb install -r" and
writes a marker file under %LOCALAPPDATA%\Crafthost\android-emulator-test.

On later runs it only starts the emulator and waits for boot. It never
reinstalls the APK, so in-app updates can be tested. Use -ForceInstall to
install the APK again on purpose.

.PARAMETER ForceInstall
Install the APK again even when the marker file exists.

.PARAMETER ApkPath
APK to install. Defaults to dist\crafthost-latest-android.apk next to the repo.
#>
[CmdletBinding()]
param(
    [string]$Avd = "Medium_Phone_API_37.0",
    [string]$Sdk = "C:\Users\Joris\AppData\Local\Android\Sdk",
    [string]$ApkPath = "",
    [switch]$ForceInstall,
    [int]$BootTimeoutSeconds = 240
)

$ErrorActionPreference = "Stop"
$repoRoot = Split-Path -Parent $PSScriptRoot
if ([string]::IsNullOrWhiteSpace($ApkPath)) {
    $ApkPath = Join-Path $repoRoot "dist\crafthost-latest-android.apk"
}

$adb = Join-Path $Sdk "platform-tools\adb.exe"
$emulator = Join-Path $Sdk "emulator\emulator.exe"
if (-not (Test-Path -LiteralPath $adb)) {
    throw "adb was not found at $adb. Pass -Sdk with your Android SDK folder."
}
if (-not (Test-Path -LiteralPath $emulator)) {
    throw "The Android emulator was not found at $emulator. Pass -Sdk with your Android SDK folder."
}

$markerDir = Join-Path $env:LOCALAPPDATA "Crafthost\android-emulator-test"
$markerFile = Join-Path $markerDir "installed.marker"

Write-Host "Android SDK: $Sdk"
& $adb start-server | Out-Null

$devices = & $adb devices
$emulatorRunning = $devices | Select-String -Pattern '^emulator-\d+\s+' -Quiet
if (-not $emulatorRunning) {
    Write-Host "Starting emulator $Avd ..."
    Start-Process -FilePath $emulator -ArgumentList @("-avd", $Avd) | Out-Null
} else {
    Write-Host "An Android emulator is already running."
}

Write-Host "Waiting for the emulator to finish booting ..."
& $adb wait-for-device | Out-Null
$deadline = (Get-Date).AddSeconds($BootTimeoutSeconds)
$booted = $false
while ((Get-Date) -lt $deadline) {
    $state = (& $adb get-state 2>$null)
    if ($state -and $state.Trim() -eq "device") {
        $prop = (& $adb shell getprop sys.boot_completed 2>$null)
        if ($prop -and $prop.Trim() -eq "1") {
            $booted = $true
            break
        }
    }
    Start-Sleep -Seconds 2
}
if (-not $booted) {
    throw "The emulator did not finish booting within $BootTimeoutSeconds seconds."
}

$serial = $null
foreach ($line in (& $adb devices)) {
    if ($line -match '^(emulator-\d+)\s+device$') {
        $serial = $Matches[1]
        break
    }
}
if (-not $serial) {
    throw "No booted emulator device was found in adb devices."
}

$install = $ForceInstall.IsPresent -or -not (Test-Path -LiteralPath $markerFile)
if ($install) {
    if (-not (Test-Path -LiteralPath $ApkPath)) {
        throw "APK not found at $ApkPath. Build or copy the APK first."
    }
    Write-Host "Installing $ApkPath on $serial ..."
    & $adb -s $serial install -r $ApkPath
    if ($LASTEXITCODE -ne 0) {
        throw "adb install failed with exit code $LASTEXITCODE."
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
    Write-Host "Marker found at $markerFile; APK install skipped so in-app updates can be tested."
    Write-Host "Use -ForceInstall to install the APK again."
}

Write-Host "Emulator $serial is ready."
