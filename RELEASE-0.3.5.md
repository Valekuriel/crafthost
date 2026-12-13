Crafthost 0.3.5 by Valekuriel

This is a normal feature update, not a mandatory one.

MOTD editor
- Server settings has a new Server list card below the runtime and properties
  sections and above Pro mode. It edits the selected server's own
  server.properties.
- The editor takes two lines and previews them the way Minecraft's server list
  draws them: a dark entry, the two lines in their colours, the player count and
  the connection bars.
- Buttons insert `§` plus `0`-`9`, `a`-`f`, `k`-`o` and `r` at the caret. Four
  ready-made examples fill the editor: Amber, Two lines, Formats and Plain.
- Each line counts its visible characters. Formatting codes are free. A line
  over the game's 59-character limit shows a warning that names the line and
  its count.
- Save MOTD writes only the `motd` key and keeps every other key and comment.
  Newlines are stored as `\n` escapes, so the properties file stays one key per
  line.
- A running server reads the new MOTD after a restart. `/reload` does not
  reread server.properties; the card says this next to the editor and the save
  confirmation says it too.

Server icon
- Choose a PNG, JPEG or WebP image. Crafthost crops the largest centre square,
  scales it to 64×64 and shows that preview before anything is written.
- Save icon writes `server-icon.png` as a fresh PNG through a temporary file
  and a rename, so a failed write cannot leave a half-written icon.
- An existing icon is shown with the server settings. Remove icon deletes it.
- Other formats are refused with a message that names the accepted three.
  Source files over 25 MB are refused too.
- The icon is always re-encoded as a square 64×64 PNG, whatever the source size
  or shape. A running server shows it after its next restart.

Unchanged rules
- Crafthost and its tests still listen on `127.0.0.1` and `::1` only. No
  listening socket is opened before a server starts, and LAN sharing still
  needs a deliberate click.
- Starting the app or a server does not make Windows Firewall prompt for
  Crafthost.
- The new cards use the existing flat amber theme. No new dependency was
  added; the image work uses the `image` crate that was already present for
  project icons, and the file picker uses the existing `rfd`.

Gates
- `cargo test`, `cargo clippy --all-targets -- -D warnings`,
  `cargo fmt --all --check` and the Linux workflow are green.

Publisher: Valekuriel. All texts are English.
