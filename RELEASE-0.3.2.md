Crafthost 0.3.2 by Valekuriel

This is a normal update, not a mandatory one.

Command line create
- `crafthost create` now makes a real server. Use flags for the name, software,
  Minecraft version, port, memory, folder, world, Pro Mode and EULA.
- Without flags it asks the same short questions as the Server Assistant. Every
  question has a default in brackets, so Enter is always enough.
- The first free port from 25565, the recommended memory, name and folder checks
  and the Java version come from the same module as the Server Assistant. There
  is no second copy of those rules.
- A world can be new or imported from a folder or .zip. The original world is
  only read.
- The output names the folder, port, memory and Java version, then shows
  `crafthost list` and `crafthost start "<name>"`. Invalid input gives a clear
  error and a non-zero exit code.

Command handling and help
- `crafthost` with no arguments now prints the short help and exits 0.
- `crafthost cli` is an alias for `crafthost tui`. The `tui` command still works.
- `crafthost gui` opens the desktop app, just like `crafthost open`.
- `--help` lists every command and both aliases.
- Unknown commands keep the clear error and hint.

Terminal interface speed
- A key press is handled at once and the next frame is painted before any poll.
  The old loop could wait up to 360 ms; the new path measured 1.9 ms from key to
  repaint in the headless test, with a frame build and paint of about 105 µs.
- Only rows that changed are written. The whole screen is no longer cleared on
  every frame.
- Ports, logs and backups load on a background thread. The input and draw paths
  no longer read files.
- Runtime and job polling runs at most four times a second, outside the input
  and draw paths.

Publisher: Valekuriel. All texts are English.
