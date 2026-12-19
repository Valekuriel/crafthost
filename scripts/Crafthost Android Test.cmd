@echo off
setlocal
title Crafthost Android Test

set "SCRIPT=%~dp0android-emulator-test.ps1"
if not exist "%SCRIPT%" set "SCRIPT=C:\Users\Joris\Documents\Freebuff\crafthost\scripts\android-emulator-test.ps1"
if not exist "%SCRIPT%" (
  echo Could not find android-emulator-test.ps1.
  echo Expected it next to this file or in C:\Users\Joris\Documents\Freebuff\crafthost\scripts.
  echo Copy the newest script from the Crafthost repository and try again.
  echo.
  pause
  exit /b 1
)

powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%SCRIPT%" %*
set "RESULT=%ERRORLEVEL%"
echo.
if not "%RESULT%"=="0" echo The Android test setup failed. Read the message above.
pause
exit /b %RESULT%
