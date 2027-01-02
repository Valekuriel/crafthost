# Discord bot as a downloadable content package

Status: implemented on 1 January 2027 for 0.5.1-beta.2 Beta. The signed content
package carries an optional `data/discord_bot.json` manifest and refuses any
field named `token`, `bot_token` or `discord_token`. The app reads the manifest
from the verified package and falls back to the built-in command list when the
package has no manifest yet. A real Discord server with a real bot token has
not been part of the tests; the Gateway and HTTP API were exercised against
local fake servers with a fake token.

## Goal

A small Crafthost Discord bot that shows server status and the public invite
address in a Discord server and can start or stop servers. The bot ships as
data in the signed content package, so command names, texts and feature flags
can change without a new app build. Code that talks to Discord stays in the
app. The content package is signed with ES256 and verified by the app like the
other content files.

## Official sources checked

- Bot tokens are passwords and must never be shared or committed:
  <https://docs.discord.com/developers/quick-start/getting-started>
- Bot authentication and permissions:
  <https://docs.discord.com/developers/platform/oauth2-and-permissions> and
  <https://docs.discord.com/developers/reference> (`Authorization: Bot TOKEN`)
- Bots can use a Gateway WebSocket (outbound) or an HTTP interactions
  endpoint: <https://docs.discord.com/developers/platform/bots>
- Gateway intents; avoid privileged intents:
  <https://docs.discord.com/developers/events/gateway> and
  <https://docs.discord.com/developers/gateway/you-might-not-need-a-privileged-intent>
- Rate limits are read from response headers, not hard coded:
  <https://docs.discord.com/developers/topics/rate-limits>

A status/address bot does not need message content, members or presences. The
connection is an outbound Gateway WebSocket with only the `GUILDS` intent
(bit 0, value 1), so the user needs no open port. Discord documents
`GUILDS` as not privileged. The Gateway client uses `op 2` IDENTIFY, `op 1`
HEARTBEAT, `op 6` RESUME when Discord sends `op 7` RECONNECT or `op 9`
INVALID_SESSION with resume allowed, and reconnects with exponential backoff.
It ignores `op 11` heartbeat ACKs and answers `op 1` requests. Slash commands
are registered once per connection with `PUT /applications/{id}/commands`.
Interaction replies go to `POST /interactions/{id}/{token}/callback`. HTTP 429
answers use `retry_after` or the rate-limit headers and retry after the wait.
Error texts never include the token.

## Package file

`data/discord_bot.json` in `crafthost-site/content/`:

```json
{
  "schema": 1,
  "name": "Crafthost",
  "description": "Shows Crafthost server status in Discord.",
  "commands": [
    { "name": "status", "description": "Show the server status and player count." },
    { "name": "address", "description": "Show the public server address." },
    { "name": "start", "description": "Start a Minecraft server." },
    { "name": "stop", "description": "Stop a Minecraft server." }
  ],
  "features": { "status_message": true, "webhook_events": false }
}
```

The file is optional: older packages and older apps keep working. An unknown
`schema` is ignored. Token fields are rejected by the app parser and by the
package builder `scripts/build-content-package.mjs`, so a token can never be
published through the content channel. Command names are restricted to
lowercase Discord slash-command names (1–32 characters, `a-z`, `0-9`, `-`).
The optional `application_id` is used for the invite link
(`https://discord.com/oauth2/authorize?client_id=...&scope=bot%20applications.commands&permissions=2048`).
The app shows the invite button only with a valid 1–25 digit id. Without an id
or with an empty id the button stays hidden and the card explains why. The
package builder validates the same field and still rejects token fields.

## Commands and permissions

- `/status [server]` — shows each server's status, player count and public
  invite address when active.
- `/address [server]` — shows each server's active public invite address.
- `/start [server]` — starts a stopped server.
- `/stop [server]` — stops a running server.

`server` is optional and matches a server name or id case-insensitively. With
several servers and no option, `/status` and `/address` show all of them and
`/start` and `/stop` ask for a server name. Only Discord users with
`MANAGE_GUILD` (bit 5) or `ADMINISTRATOR` (bit 3) may start or stop a server;
other users get an ephemeral refusal. Answers are ephemeral (type 4) so server
details are not posted publicly. Commands work on this computer and on a
paired node that runs the bot.

## Token storage

The bot token never goes into the content package, the site, logs or crash
text. Each platform uses its secret store:

- Windows: DPAPI for the current user (`secrets/discord_token.dpapi`).
- Linux: the freedesktop Secret Service keyring (GNOME Keyring, KWallet or
  another provider) through `secret-service`, with item key `discord-token`.
  If no Secret Service is available, Crafthost falls back to an owner-only 0600
  file (`secrets/discord_token`) and shows one notice that explains the
  fallback. An old fallback file moves into the keyring once the service works.
- Android: `SecretVault.java` encrypts the token with an AES-GCM key from the
  Android Keystore and stores the ciphertext in app-private SharedPreferences.
  The JNI bridges `discord_token_save/load/clear` connect Rust to it.

Only a masked hint (for example `Bot ••••abcd`) is shown in the UI and the
input box uses password mode. The token is never shown again after saving.
The user can replace or remove the token at any time; replacing it resets the
Discord connection. The token is not part of `config.json`.

## Handoff to nodes

A paired node receives the token only when the owner selects that node in the
bot settings. The transfer uses the existing authenticated node tunnel with
pinned TLS certificate (`WireOperation::DiscordBotConfigure`). The token is
not written into node config files on the main computer, not shown in node
logs and stored on the node with that node's platform secret store. The node
acknowledges receipt without echoing the token and then starts its own bot
worker for the servers routed to that node; status and player counts come from
that node's runtime. One bot runs per instance or per node. Switching the
target or removing the token sends `token: None` to the node, which stops the
worker and clears the node's stored token.

## UI

Crafthost settings → Discord bot shows the commands from the content package
(or the built-in fallback), the target (This computer or a paired node), a
visible Discord bot token label, the masked token state, Save/Replace, Remove,
an Application ID field with Save application ID, Open Discord Developer
Portal, the invite button when an application id is saved or the manifest has
one, the Gateway status (Offline, Connecting, Online as username, Reconnecting,
Error), and a step-by-step setup guide in English. Without an application id
the button is absent and a short English line explains how to enter the ID or
use an invite link from the Developer Portal. The status updates through the
normal frame loop; bot actions use the same permission and server checks as
UI clicks. The portal app Crafthost Test supplied the real Application ID
`1588898321450410036` in the site content manifest on 2 January 2027. On the
same day the real token was saved in a scratch data folder, the Gateway came
online as Crafthost Test, all four slash commands were registered on Discord,
and the bot posted a test message in the server Server von Lakainuga.

## Tests

- `cargo test --lib secret_store` — keyring round trip without a file, the
  private-file fallback with its 0600 mode and user notice, and the automatic
  move of an old fallback file into the keyring once it is available.
  `cargo test --lib discord` covers package parsing and token-field rejection,
  command parsing and permission check, token hint and vault round trip,
  status labels. `cargo test --test ui -- secret_fallback_notice` checks the
  one-time notice and its dismissal.
- `cargo test --test discord_gateway` — local fake Gateway and REST API:
  IDENTIFY with only `GUILDS`, READY, command registration, `/status` reply,
  reconnect with RESUME, refused `/start` without permission, stop reply, and
  a headless app flow that saves a fake token, connects, answers commands and
  removes the token again. No test uses a real token or contacts Discord.
- `cargo test --test ui -- discord_bot_settings` — renders the settings card
  with saved token, online status and English labels, clicks the invite button
  with a test application id and checks the exact link and scopes, and checks
  that the button disappears with the explanation when the id is missing. The
  two states are kept as snapshots `47-discord-bot-invite` and
  `48-discord-bot-no-invite`.
- `docs/android-emulator-test.md` records the two headless Android runs with
  a signed test package with and without `application_id`, fake tokens and the
  emulator offline so no real Discord request leaves the device.
- Node agent test covers the authenticated `DiscordBotConfigure` clear call
  over pinned TLS.

## Live results and remaining open item (0.5.1-beta.2 Beta)

Tested live on 2 January 2027 with the real bot `Crafthost Test` in the
Discord server `Server von Lakainuga`:

- **Gateway and slash commands:** A real token reached `Online as Crafthost
  Test`, registered the four slash commands and posted a test message in the
  channel. In `#Allgemein`, `/status` answered `Test server: Offline`,
  `/address` answered `Test server: no public invite address is active. Turn
  on the invite tunnel in Crafthost.`, and `/status server:NichtVorhanden`
  answered `No server named "NichtVorhanden" was found in Crafthost.` All
  three replies appeared in the channel.
- **Real webhook and deployment:** A test webhook `Crafthost E2E Test
  Webhook` was created through the channel settings, its URL passed the
  Crafthost validation and the test message posted `Test - Crafthost test
  notification` in the channel. The test webhook was deleted again. The real
  Application ID `1588898321450410036` is live in the production site content
  package.

Still open: real Discord rate limits were not exercised live; the
handlers are covered by the fake Gateway tests.
