Crafthost 0.3.0 by Valekuriel

This is a mandatory update.

Fixes:
- The Windows firewall prompt now shows Crafthost as the app name.
- One amber icon is used in the exe, the window and the title bar.
- Text no longer shows missing-character boxes.
- Buttons, sidebar rows and tabs react from every edge.
- PlayIt email verification is a quiet hint and no longer blocks the tunnel.
- The invite-friends tick survives a server restart and an app restart.
- The Classic colour scheme is available in App settings.

CLI:
- The installed app adds its folder to PATH. `crafthost list` and `crafthost tui` work in a newly opened PowerShell.
- Open CLI opens a terminal with the CLI menu. The CLI has an Open desktop entry.
- A portable copy with `portable.txt` next to the exe stays out of PATH on purpose.
- App settings shows the PATH state and has a Fix PATH button.

If the mandatory download fails, Crafthost shows the error and a retry. You can continue for the current session only; the next start requires the update again.
