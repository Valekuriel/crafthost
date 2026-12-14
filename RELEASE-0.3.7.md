Crafthost 0.3.7 by Valekuriel

This is a normal update, not a mandatory one.

Live server list
- A server created with `crafthost create` in another terminal now appears in
  the open desktop window within a second, without a restart. The desktop
  watches `config.json` in the app data folder and adds the entry the CLI wrote.
- The same watch removes a server that was deleted outside the window, and
  clears the selection if that server was selected.
- The watch runs on a small background thread and wakes the window only when the
  file really changed. An idle window does not poll or repaint.
- No server name, folder or setting from the running session is overwritten by
  the refresh. Only the server list and its schedules come from the file.

Terminal UI keys
- Up and Down now move the selection in GNOME Terminal, xterm and SSH sessions.
  The parser accepts both cursor encodings: `ESC [ A`/`ESC [ B` (normal mode)
  and `ESC O A`/`ESC O B` (application cursor mode, used by tmux and some SSH
  terminals). Before, the second form was discarded.
- Enter still opens the selected server and starts or stops it from the server
  screen. q quits and Esc goes back one screen, or leaves the menu from the main
  screen.
- New tests feed the exact Linux byte sequences for Up, Down and Enter, and
  separate tests cover q and Esc.

New server from the window
- The form no longer suggests a name and folder that an existing server already
  uses. After the first "My Minecraft server", the next one is offered as
  "My Minecraft server 2" in its own folder, so Create works without editing
  anything. This also covers a server that the CLI created first and the window
  has just picked up.
- Folder comparison follows the platform: Windows is case-insensitive, Linux is
  case-sensitive, so two differently cased Linux folders are no longer treated
  as the same server folder.
- A creation that cannot proceed still shows a plain message in the dialog and
  now also writes the reason to `crafthost.log` at INFO level, so a window
  started from the dock leaves a trace.

Checks and limits
- `cargo fmt --all --check`, `cargo clippy --all-targets -- -D warnings`,
  `cargo test --lib`, `cargo test --test ui`, `cargo test --test cli` and
  `cargo test --test packaging` are green on Windows, and the Linux workflow is
  green.
- The tests are headless. They feed the real key bytes and write the config the
  way the CLI does, but they cannot open a GNOME Terminal, an xterm window or a
  real SSH session. Those three terminals still need one manual check on an
  Ubuntu desktop.

Unchanged rules
- The app and its tests still listen on `127.0.0.1` and `::1` only. No listening
  socket is opened before a server starts.
- No new dependency was added.

Publisher: Valekuriel. All texts are English.
