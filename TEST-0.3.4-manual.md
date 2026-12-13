# Crafthost 0.3.4 manual test

These checks need a real window. The coding agent did not run them, because the
user is at the computer. Run them when the desktop is free. Every step is in
English.

## 1. Dashboard values

1. Start the installed 0.3.4 app and select a server.
2. Open the new `Dashboard` tab. Confirm it is a separate tab from `Console`.
3. Confirm the server row shows CPU in percent, RAM in MB and as a percent of
   the server's own memory limit, and the folder size in MB and GB.
4. Start the server if it is stopped. Wait 30 seconds.
5. Confirm CPU and RAM change about every second. Confirm the peak line and its
   time sit next to each current value.
6. Stop the server. Confirm CPU and RAM show `-`, the folder size stays visible,
   and the peaks stay in place.
7. Close and reopen the app. Confirm the peaks start empty again. They are kept
   in memory only.

## 2. A slow sample does not freeze the app

1. Pick a server with a very large folder (many GB or many files).
2. Open `Dashboard` and move to another tab, then back.
3. Confirm the window never stops responding while the folder is measured.
4. If a sample misses its limit, confirm the value reads `n/a` and not an old
   number or `0`.

## 3. Installed shows every category

1. Select a Paper server and open `Mods & Plugins`.
2. Click `Installed`. Confirm it shows plugins, data packs and resource packs in
   one list, with no category question.
3. Confirm every row shows its category and its real folder (`plugins`,
   `world/datapacks`, `resourcepacks`).
4. Select a Fabric server and click `Installed`. Confirm its mods and resource
   packs appear with their folders.
5. Confirm browsing starts on the server's own category when the tab opens.

## 4. Runtime line

1. Select `My Minecraft server`.
2. Look at the runtime chip in the title bar. Confirm it shows `1 runtime` for
   one server, not `2` or `3`.
3. Click the chip. Confirm the panel lists the server's own Java 25 and the
   shared download cache. Only the server's build is counted in the title bar.
4. Confirm `Used by My Minecraft server` appears on the server-folder runtime.

## 5. No firewall prompt from Crafthost

1. Make sure no Crafthost window is open. Open the installed 0.3.4 app.
2. Confirm Windows does not show a firewall prompt for Crafthost while the app
   starts or while the server list loads.
3. Start a server. Confirm Windows does not show a firewall prompt for
   Crafthost. A prompt for the Java server can appear only after the app's own
   firewall explanation and Start click, never before.
4. Open `Mods & Plugins`, select required packs and click `Serve required pack`.
   Confirm the panel shows the network-sharing checkbox with the warning text,
   and that the link starts with `http://127.0.0.1:` while the box is off.
5. Tick `Let players on this network download this pack`. Confirm the Windows
   prompt appears only now, with the explanation still on screen.
6. Untick the box and confirm the link returns to `127.0.0.1`.
7. Confirm no prompt ever names a temporary helper program. Port checks must
   read the TCP table, not start another executable.

## 6. Update feed

1. Open `https://crafthost-ra09ml.freebuff.site/updates.json`.
2. Confirm `version` is `0.3.4`, `mandatory` is `false`, and the Windows and
   Linux sizes and SHA-256 values match the four release assets.
3. Open the site download page. Confirm it offers 0.3.4 for Windows, `.deb`,
   `.rpm` and the AppImage.
