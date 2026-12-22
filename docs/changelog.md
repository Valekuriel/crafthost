# Changelog

Release notes for the next Crafthost build, containing only the changes since
0.4.4. Publisher: Valekuriel.

## Next release (0.4.5, unreleased)

Crafthost 0.4.5 by Valekuriel. This is a normal update, not a mandatory one.

- Web panel player lists now reach a running server as live console commands:
  whitelist adds and removals use `whitelist add`/`whitelist remove` in online
  mode, offline-mode whitelist edits write the offline UUID and send
  `whitelist reload`, and operator and ban changes use `op`/`deop`,
  `ban`/`pardon` and `ban-ip`/`pardon-ip`.
- Saving server settings in the web panel now applies the `white-list` toggle
  to a running server with `whitelist on`/`whitelist off`, and writes
  `server.properties` after the server's own rewrite so the saved MOTD, player
  limit and other values stay after stop.
- Backups created from the web panel while a server is running now pause
  autosaving with `save-off`, flush the world with `save-all flush`, wait for
  the flush, and resume saves with `save-on`; the archive contains the world
  folders like the desktop app.
- Backups skip Minecraft's locked `session.lock` file, so Windows can archive
  a running world without a file-lock error.
