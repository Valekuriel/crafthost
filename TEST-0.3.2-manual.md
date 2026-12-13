# Crafthost 0.3.3 manual test

These checks need a real window or an interactive console. The coding agent did
not run them, because the user was using the computer. Run them when the desktop
is free. Every step is in English.

## 1. No arguments prints help

1. Open a new Command Prompt.
2. Run `crafthost` and press Enter.
3. Confirm that the short help appears and the command prompt returns at once.
4. Run `echo %errorlevel%` (cmd) or `echo $LASTEXITCODE` (PowerShell).
5. Confirm that the exit code is `0`.

Expected: the first line is `Crafthost - Minecraft server manager`. The help
lists `create`, `cli`, `tui`, `gui`, `open`, `--world`, `--pro-mode` and
`--accept-eula`.

## 2. Aliases

1. Run `crafthost --help`.
2. Confirm the list shows `tui, cli` and `gui, open`.
3. Run `crafthost cli`. Confirm the terminal interface opens, then press `q`.
4. Run `crafthost tui`. Confirm it opens the same interface, then press `q`.
5. Run `crafthost gui`. Confirm the desktop window opens with the title
   `Crafthost 0.3.3`.
6. Run `crafthost open`. Confirm the desktop window opens again.
7. Run `crafthost nonsense`. Confirm the error says
   `unknown command: nonsense` and the hint says `Run crafthost --help`.

## 3. Create from flags

Use a test name and a new folder. This downloads a server JAR and needs the
internet. Do not overwrite an existing server folder.

1. In a new Command Prompt, run:
   `crafthost create --name "Manual 0.3.3" --software paper --version latest --dir "%USERPROFILE%\Documents\Crafthost manual 0.3.3" --accept-eula`
2. Confirm the output names the folder, port, memory, Java version and these two
   next commands:
   - `crafthost list`
   - `crafthost start "Manual 0.3.3"`
3. Confirm that `eula.txt` in the new folder contains `eula=true`.
4. Confirm that `crafthost list` shows `Manual 0.3.3` with state `Offline`.
5. Run `crafthost start "Manual 0.3.3"`. Confirm it reaches `is online`, then run
   `crafthost stop "Manual 0.3.3"`.
6. Delete the test server in the desktop app when done. Keep the real servers.

## 4. Create guided defaults

1. Run `crafthost create` with no options.
2. Confirm each question shows a default in brackets:
   - name
   - software
   - Minecraft version
   - port
   - memory
   - server folder
   - world
   - Pro Mode
   - EULA
3. Press Enter for every question.
4. Confirm that the defaults are accepted and a server is created.
5. Confirm the last lines name `crafthost list` and `crafthost start "<name>"`.
6. Delete this test server in the desktop app when done.

Note: if `My Minecraft server` and its folder already exist, the default name
gets a number, so Enter still creates a new server.

## 5. Create errors

Run these in a new Command Prompt and confirm the exit code is not `0`.

1. `crafthost create --name "bad/name"` prints a name error with a hint.
2. `crafthost create --name Test --port 80` prints the port range error.
3. `crafthost create --name Test --software spigot` prints
   `unsupported software: spigot`.
4. `crafthost create --software paper` prints `create needs a server name`.
5. `crafthost create --name Test --ram 200G` prints the memory error.
6. `crafthost create --name Test --world "%USERPROFILE%\Documents"` on a folder
   with no world prints a clear world error.
7. `crafthost create --name Test --port <a port another program is using>` prints
   that the port is in use.

## 6. Terminal interface speed

1. Run `crafthost cli` in a new Command Prompt.
2. Press the Down and Up arrows quickly at least ten times.
3. Confirm the highlight follows every press with no visible delay.
4. Press Enter on a server and repeat with the action list.
5. Open `Live logs` and `Backups`. Confirm the screen opens and fills within a
   moment; it must not freeze the arrows.
6. Press `q` and confirm the normal prompt returns.

The headless timing test measured 246.6 ms before this change and 1.9 ms after
one key press to a repaint, with a frame build and paint of about 105 µs. Repeat
the visual check on the real console, because a terminal's own write speed is
not part of the headless number.

## 7. Carried over from 0.3.1

These were not completed because the desktop was in use.

1. Start the installed 0.3.3 app from the Start menu. Confirm the window title
   says `Crafthost 0.3.3`.
2. Open Settings or About. Confirm What's New shows the 0.3.3 notes: the PATH
   check fix and the clearer failure message.
3. Click `Open CLI`. Confirm a PowerShell window opens and runs `crafthost tui`.
   Press `q`; confirm the desktop app stays alive.
4. In a fresh Command Prompt, run `crafthost --version`. Confirm it prints
   `Crafthost 0.3.3`.
5. Run `crafthost list`. Confirm the real servers appear, including
   `My Minecraft server`.
6. Run `crafthost tui` in a fresh PowerShell. Confirm it opens and `q` returns to
   the PowerShell prompt.
7. Move the main window partly off screen and resize it to about 1020x640.
   Confirm `New server` and `Server Assistant` do not overlap and all buttons are
   reachable.

## 8. Update feed

1. Open `https://crafthost-ra09ml.freebuff.site/updates.json`.
2. Confirm `version` is `0.3.3`, `mandatory` is `true`, and the Windows and
   Linux sizes and SHA-256 values match the four release assets.
3. Open the site download page. Confirm it offers 0.3.3 for Windows, `.deb`,
   `.rpm` and the AppImage.

## 9. Fix PATH in the real window (0.3.3)

This is the only check that still needs a real window. Do not run it while the
user is playing.

1. Start the installed 0.3.3 app and open App Settings.
2. Find the `Command line` card. Click `Check again`.
3. Confirm the green line says:
   `On PATH. The check passed: Crafthost 0.3.3 answered through a new shell.`
4. Click `Fix PATH` if the card is not green. Confirm the repair finishes with
   the same green line, without the old `answered ""` error.
5. If it fails, confirm the error names all three facts:
   - the command `cmd.exe /D /C "crafthost --version"`
   - what came back, or the word `nothing`
   - the exit code
6. Open a new PowerShell and run `crafthost --version`. Confirm it prints
   `Crafthost 0.3.3`.
