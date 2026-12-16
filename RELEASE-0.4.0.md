Crafthost 0.4.0 by Valekuriel

This is a normal update, not a mandatory one.

Server library cards
- The desktop server library is back to two-column hero cards with a banner
  image, status badge, loader, version and port chips, a stats row and card
  actions. The warm dark grey and amber style is unchanged.
- The web panel Dashboard shows the same server cards, with a hero image,
  status, version, port and quick actions. On narrow screens the cards stack in
  one column.

Web panel feedback
- The web panel has a Feedback button in the top bar and in the phone
  navigation. It opens the same form as the desktop app: category (Bug, Idea or
  Praise), a 1-5 rating and a 10-2000 character message.
- The panel sends the form through a validated, rate-limited proxy to the
  Crafthost feedback endpoint. The signed-in account is not added to the
  message, and no server data or system details are sent.

Heartbeat and live counter
- On a clean desktop exit, Crafthost sends one best-effort heartbeat with
  `"stopped": true`. The site deletes that install's row at once, so the live
  count drops within seconds instead of waiting for the two-minute window.
- The heartbeat now reports how many Minecraft servers are in the Running state
  (0-50). The website counter adds up those running servers across fresh rows,
  so an open app with no running server adds zero. Old apps without the field
  count as zero. No server names, folders, ports or player data are sent.

Start chooser and Hub
- On launch, a start chooser asks for Desktop servers, Web panel or CLI. The
  last used mode is marked, and Don't ask again remembers the choice. Startup
  settings can turn the question on or off and change the remembered mode.
- The top-bar Hub button is always reachable, even with no server running. It
  switches between Desktop servers, Web panel, CLI, Settings and Accounts, and
  shows the panel status with Open again and Stop panel controls.
- Choosing Web panel starts the local panel when needed on a free loopback
  address, waits until it answers and opens the browser. The signed-in local
  account is signed in with a short-lived single-use token (60 seconds, stored
  only as a SHA-256 hash and recorded in the audit log). A signed-out desktop
  app opens the normal panel sign-in.

Panel accounts
- Owners and admins have an Accounts view in the web panel. It lists each local
  account with its role, creation time, last seen time, enabled state and
  whether a password is set, and explains what each role can do.
- Every signed-in user has a Your account view to see their own account, change
  their display name and change their password with the current password,
  strength hint, clear errors and a success message.
- The desktop Accounts hub entry opens the panel's accounts page and starts the
  panel if needed. If the panel cannot start, the built-in Users & access window
  opens instead.

Void Hosting partner card
- The Void Hosting card now shows on the landing screen, the server list and
  the per-server Dashboard. It uses the short Partner label, plan facts and a
  View plans button. The card makes no network call unless clicked.

Settings help lines
- Every settings screen now has a short muted help line under each option. It
  explains what the option does and what changes when it is on or off. This
  covers app settings, server runtime and properties, schedules, backups,
  sharing, audit, nodes, Java cleanup, MOTD and server icon.

Checks and limits
- `cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings`,
  `cargo test --lib`, `cargo test --test ui`, `cargo test --test cli` and
  `cargo test --test packaging` are green on Windows, and the Linux workflow
  runs the same checks, smoke-starts the Linux app and builds the three Linux
  packages.
- The site's `bun test` and Worker request-limit check are green.
- The tests are headless. They do not open a real browser, a real Minecraft
  client or a real remote node. The start chooser, Hub, panel auto-login,
  partner card and running-server counter still need one manual check in the
  release build.

Unchanged rules
- Version 0.4.0 follows 0.3.9 as a minor rollover, not 0.3.10. No new
  dependency was added.
- This release ships Windows and Linux desktop builds only. No Android app or
  APK is included.
- Crafthost and its tests still use loopback only. The web panel only listens
  on `127.0.0.1` when the owner starts it, and no listening socket is opened
  before a server starts.

Publisher: Valekuriel. All texts are English.
