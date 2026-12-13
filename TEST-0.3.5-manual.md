# Crafthost 0.3.5 manual test

These checks need a real window. The coding agent did not run them, because the
user is at the computer. Run them when the desktop is free. Every step is in
English.

Use a test server whose `server.properties` you can change. Stop it before the
first check unless the step says otherwise.

## 1. MOTD editor and preview

1. Start the installed 0.3.5 app and select a test server.
2. Open `Settings` and scroll past `Runtime` and `Server properties`. Confirm a
   `Server list` card sits below them and above `Pro mode`.
3. Confirm the card shows `MOTD` on the left and `Minecraft server list preview`
   on the right.
4. Type `§6Welcome to §fMy Server` on the first line. Confirm the preview shows
   `Welcome to` in gold and `My Server` in white, on a dark entry with `0/20` and
   the connection bars.
5. Press Enter and type a second line, for example `§7A quiet place`.
6. Confirm the preview shows both lines, in order, with their colours. Confirm
   the line counter under the field shows each line's visible character count.
7. Put the caret at the end of the second line and click `§e`. Confirm `§e`
   appears at the caret and the line's count does not change. The code button
   keeps the caret position, so click at the end of the line again before
   typing.
8. Click `§o`, click back in the editor at the end of the line and type a word.
   Click `§n`, click back and type another. Confirm the preview shows the italic
   and underline. The game's bold face is approximated in the preview by extra
   width; the button still inserts `§l`.
9. Click `Two lines`. Confirm the editor and the preview both show the
   ready-made two-line example.
10. Click `Formats` and `Plain`. Confirm each example fills the editor and the
    preview at once.

## 2. Line limit warning

1. Put more than 59 visible characters on the first line, for example hold a
   letter key. Confirm a warning appears above the card's footer, names line 1
   and gives the real count.
2. Confirm colour codes do not push the count over the limit. A line with
   `§6` plus 59 letters must not warn.
3. Shorten the line. Confirm the warning disappears.

## 3. Save and reload behaviour

1. With the server stopped, click `Save MOTD`.
2. Open the server folder and check `server.properties`. Confirm the `motd` key
   contains both lines with `\n` between them, stays on one physical line, and
   every other key and comment is unchanged.
3. Start the server. Open the Minecraft multiplayer list. Confirm the entry
   shows the two lines exactly like the preview.
4. Change the MOTD in Crafthost and click `Save MOTD` while the server runs.
   Confirm the card says the change shows after a restart.
5. Run `/reload` in the server console. Confirm the server list does not change.
   This is expected: `/reload` does not reread server.properties.
6. Restart the server. Confirm the new MOTD appears.

## 4. Server icon

1. In `Settings`, look at the icon area on the right of the `Server list` card.
   If the server has no icon, it shows `No server icon yet`.
2. Click `Choose image...` and pick a wide PNG or JPEG, not square.
3. Confirm a square 64×64 preview appears. Confirm nothing is written to the
   server folder before `Save icon` is clicked.
4. Click `Cancel`. Confirm the old state returns and no new file appears.
5. Pick the image again and click `Save icon`. Confirm `server-icon.png` exists
   in the server folder and is 64×64.
6. Start or restart the server, then refresh the multiplayer list. Confirm the
   icon appears.
7. Pick a `.gif` or `.bmp` file. Confirm Crafthost refuses it with a message
   that names PNG, JPEG and WebP, and that the existing icon stays unchanged.
8. Click `Remove icon`. Confirm `server-icon.png` is deleted and the card shows
   `No server icon yet`.
9. Start or restart the server. Confirm the multiplayer list no longer shows
   the icon.

## 5. Safety rules unchanged

1. Make sure no Crafthost window is open. Start the installed 0.3.5 app.
   Confirm Windows does not show a firewall prompt for Crafthost while it
   starts or loads the server list.
2. Start a server. Confirm no prompt names Crafthost. A prompt for Java can
   appear only after the app's own firewall explanation and Start click.
3. Open the MOTD editor and icon picker. Confirm no window is forced on top and
   the mouse and keyboard stay free.
4. Confirm every screenshot taken during this test is of Crafthost's own window.

## 6. Startup changelog after an update

The notes come from the version stored in Crafthost's own `config.json`. To
simulate an update, close the app and change that value. The file is
`%APPDATA%\Crafthost\config.json` on Windows and
`~/.local/share/crafthost/config.json` on Linux.

1. Close Crafthost. Open `config.json` and set `"last_version": "0.3.4"`. Keep
   the other values as they are. Save the file.
2. Start Crafthost. Confirm a panel named `What's new` appears inside the
   Crafthost window, not as a second window. It shows `Crafthost 0.3.5`, a small
   `updated` chip, the notes for 0.3.5 in English, and a `Close` button.
3. With the panel open, click `Crafthost settings` in the top bar. Confirm the
   settings window opens, so the panel does not block the app.
4. Click `Close` in the panel. Close Crafthost and start it again without
   editing the file. Confirm the panel does not appear this time.
5. Open `Crafthost settings` and click the small `What's new` link at the top.
   Confirm the same notes open again. Close the panel.
6. Fresh install check: close Crafthost, set `"last_version": ""`, and start
   the app. Confirm no notes panel appears. If the Terms window opens instead,
   accept it first and confirm that no notes panel follows.
7. Waiting check: start a test server. While it shows `Starting`, open
   `Crafthost settings` and click `What's new` at the top. Confirm no panel
   appears yet. Wait until the server shows `Online`. Confirm the panel appears
   then.
8. Focus check: set `"last_version": "0.3.4"` again and start Crafthost. Switch
   to another app, for example a text editor, before the panel draws. Confirm
   Crafthost stays behind the editor, the mouse does not move, no second window
   opens, and no Windows Firewall prompt appears.

## 7. Update feed

1. Open `https://crafthost-ra09ml.freebuff.site/updates.json`.
2. Confirm `version` is `0.3.5`, `mandatory` is `false`, and the Windows and
   Linux sizes and SHA-256 values match the four release assets.
3. Open the site download page. Confirm it offers 0.3.5 for Windows, `.deb`,
   `.rpm` and the AppImage.

## 8. Window chrome and app icon

1. Start Crafthost. Confirm the top is one flat row: the small amber rack mark
   on the left, `CRAFTHOST` in amber, the subtitle at a wide window, and the
   app's own minimise, maximise and close buttons on the right. There is no
   second, native title bar.
2. Drag the row to move the window. Confirm the window follows the pointer.
3. Drag the window to the top edge of the screen. Confirm Windows maximises it,
   or press `Win+Up`. Press `Win+Down` to restore.
4. Press `Win+Left`. Confirm the window snaps to the left half. Press `Win+Right`
   and confirm it snaps to the right half.
5. Drag the bottom-right corner. Confirm the window resizes and the window
   buttons stay at the right edge. Confirm the window cannot become smaller
   than 1020×640.
6. Double-click the row. Confirm it maximises. Double-click again to restore.
7. Look at the taskbar and Alt-Tab. Confirm the amber rack icon. Open File
   Explorer, find `Crafthost.exe`, and switch between small, medium, large and
   extra-large icons. Confirm the mark stays sharp at each size and the 16px
   icon does not look stretched.
8. Open `Crafthost settings` and scroll to `About Crafthost`. Confirm it shows
   `Version 0.3.5` and `Publisher: Valekuriel`, and nothing else.
9. Confirm Crafthost stays behind other apps unless you click it. Confirm no
   Windows Firewall prompt appears when the app starts.

## 9. Terminal interface at small sizes

1. Open Windows PowerShell. Run `crafthost tui`.
2. Resize the window to about 80 columns by 9 rows. Confirm the screen shows
   only `Window too small. Need at least 60x15.` and no list, footer or other
   text. Nothing may overlap.
3. Press `q`. Confirm the PowerShell prompt is alone on a clean line. There
   must be no `CRAFTHOST terminal`, no key hints and no frame left above it.
4. Make the window at least 60 columns wide and 15 rows tall, for example
   80x24. Confirm the header, the server list and `Open desktop`. The key
   hints must be on the last row, not after the list.
5. Resize the window while the list is open. Confirm the key hints move to the
   new last row and no frame row is drawn below or beside it.
6. Select the server and press `Enter`. Confirm the open-server view uses the
   last row for its hints. Move down to `Back` and confirm the selected row
   stays visible on a short window.
7. Open `Live logs` and `Backups`. Confirm each screen keeps its hints on the
   last row. Press `q`.
8. Confirm the PowerShell prompt is again alone and clean, with nothing of the
   terminal interface above it.
