# Crafthost UI mockup

A clickable mockup of the planned Crafthost look, modelled on OneClient: a dark
blue theme, one hero banner, and detailed tile tabs. It is plain HTML, CSS and
JavaScript. There is no build step and no npm package. The Rust app in this repo
is not changed.

## Open it on Windows

Double-click `index.html` in this folder. It opens in your default browser.

## Screens

| Screenshot | Opens at | What it shows |
| --- | --- | --- |
| `screens/01-servers.png` | `#/servers` | Server list with the one server, its status and the New server tile |
| `screens/02-server-console.png` | `#/server/console` | Server view: hero banner, overview, Console tab |
| `screens/03-players.png` | `#/server/players` | Online players, whitelist, refused joins, moderation commands |
| `screens/04-mods-plugins.png` | `#/server/mods` | Modrinth search, version/loader filters, installed plugins |
| `screens/05-files.png` | `#/server/files` | File browser with breadcrumb, toolbar and selectable rows |
| `screens/06-backups.png` | `#/server/backups` | Automatic backup policy and saved world archives |
| `screens/07-server-settings.png` | `#/server/settings` | Runtime, memory, Java path and origin, Pro mode, properties |
| `screens/08-test-join.png` | `#/server/join` | Address, status result, test client and version picker |
| `screens/09-app-settings.png` | `#/app-settings` | App settings and About: version, updates, terms, privacy, notes |
| `screens/10-new-server.png` | `#/new-server` | New server dialog: type, version, name, memory, tunnel |
| `screens/11-empty-state.png` | `#/empty` | The empty state when no server exists |
| `screens/12-server-settings-pro.png` | `#/server/settings` | Pro mode switched on, showing the manual fields |

Click a server in the left sidebar to open its view. The tile tabs switch the
server sections. "Crafthost settings" in the top bar opens the app settings.
"+ New server" opens the dialog. "Preview empty state" is at the bottom of the
sidebar.

## Real interactions in the mockup

- Tile tabs and sidebar links switch screens; Back and Forward work.
- The New server dialog opens and closes, and its tunnel options hide when
  "Invite friends" is cleared.
- Pro mode reveals its manual fields.
- File rows select and enable the toolbar.
- Typing in the Mods search box filters both the installed list and the search
  results.
- Console commands are echoed in the console, and the memory sliders update.
- Copy buttons copy their address.

Everything that would start a server, send a command, install a file or create a
server shows a short "Mockup only" note. No server is touched.

## What is layout only

Crafthost already has these features. The mockup changes where some of them
live and keeps the wording close to the app:

- The current app lists servers in the sidebar and has no separate server-list
  screen. The mockup adds that screen.
- Test join is a button in the server header that opens a window today. The
  mockup shows the same content as a tab.
- The "What's new" notes appear once after an update in a small window today.
  The mockup puts the same 0.2.2 notes in About.

No new menu or feature is shown. The hero image is generated for this mockup,
not copied from another game or site.

## Re-render the screenshots

The script uses the Playwright Chromium already installed on this PC:

```
python screenshots.py
```

It also checks tab switching, the mod filter, file selection, Pro mode and the
dialogs, and exits non-zero on a page error or horizontal overflow.
