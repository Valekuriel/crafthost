Crafthost 0.3.6 by Valekuriel

This is a normal update, not a mandatory one.

Linux icon
- The window now reports the app ID `crafthost`. GNOME, KDE and an X11 window
  manager use that name to match the window with `crafthost.desktop`, so the
  dock and the taskbar find the Crafthost icon instead of a generic placeholder.
- The `.deb`, the `.rpm` and the AppImage carry six icon sizes under the shared
  hicolor theme: 16, 32, 48, 64, 128 and 256 pixels.
- The `.deb` and `.rpm` refresh the icon cache and the desktop database after
  install and after removal. A fresh install shows the icon without a logout.
- The AppImage installs the same six sizes and a `crafthost.desktop` entry in
  the user's own data folder on first run. Its root icon and desktop file keep
  the `crafthost` name that `Icon=` expects.
- About draws the same amber rack mark as the title bar, so the window itself
  shows the app even before a desktop has cached the icon.

Linux updates
- The update check now runs at start on Linux, from the same feed as Windows,
  and writes one `INFO` line to `crafthost.log` in the app data folder. The line
  names the running version, the feed version, whether the feed is newer, and
  which package this install needs. A feed without the matching package logs
  that reason too.
- An AppImage update replaces the AppImage file and restarts Crafthost, as
  before. A `.deb` or `.rpm` update is downloaded, checked against its size and
  SHA-256, and handed to the system installer. Crafthost never runs `apt`,
  `dnf` or `zypper` as root.
- A package install now says plainly what happens next: finish the install in
  the package manager, then close and reopen Crafthost. The running window keeps
  the old version until then, and the servers keep running.
- When `xdg-open` finds no installer and exits with an error, Crafthost shows
  that error and the exact command to run. It no longer reports an installer
  that never opened.

Instance heartbeat
- The desktop app sends one anonymous heartbeat at start and then once a minute:
  a random install ID, the version and the operating system `windows` or
  `linux`. Nothing else is read or sent. The Crafthost website shows the live
  count from these heartbeats.
- The setting is on by default. Turning it off stops every request.
- A heartbeat failure is still silent in the window. The app keeps working
  offline.

Terminal UI
- The server view has a MOTD action. It shows the current MOTD as two lines, a
  preview underneath, one input line with a literal `\n` between the lines, the
  same `§` colour and format codes, and a warning from 59 visible characters.
  Enter saves and writes only the `motd` key; Esc cancels.
- Every hint stays on the last row. The alternate screen goes in and out, and a
  window smaller than 60x15 shows one short line instead of drawing outside the
  window.

Window
- The app owns its title bar: the Crafthost mark, the brand, the version and the
  window controls. The taskbar, Alt-Tab and the native window icon use the same
  mark.

Startup notes
- After an update, a short What's new window shows these notes once. The
  What's new link in About opens them again at any time.

Unchanged rules
- The app and its tests still listen on `127.0.0.1` and `::1` only. No listening
  socket is opened before a server starts, and LAN sharing needs a click.
- Starting the app or a server does not make Windows Firewall prompt.
- No new dependency was added.

Gates
- `cargo fmt --all --check`, `cargo clippy --all-targets -- -D warnings`,
  `cargo test` and the Linux workflow are green.

Publisher: Valekuriel. All texts are English.
