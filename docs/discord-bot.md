# Discord bot as a downloadable content package

Status: started on 1 January 2027. The content package now carries an optional
`data/discord_bot.json` manifest and refuses any field named `token`,
`bot_token` or `discord_token`. The app does not read or run the bot yet.

## Goal

A small Crafthost Discord bot that shows server status and the public invite
address in a Discord server. The bot ships as data in the signed content
package, so command names, texts and feature flags can change without a new app
build. Code that talks to Discord stays in the app. The content package is
signed with ES256 and verified by the app like the other content files.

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
planned connection is an outbound Gateway WebSocket with only the `GUILDS`
intent, so the user needs no open port. The exact intent bit must be checked
against the Gateway docs when the connection is implemented.

## Package file

`data/discord_bot.json` in `crafthost-site/content/`:

```json
{
  "schema": 1,
  "name": "Crafthost",
  "description": "Shows Crafthost server status in Discord.",
  "commands": [
    { "name": "status", "description": "Show the server status and player count." },
    { "name": "address", "description": "Show the public server address." }
  ],
  "features": { "status_message": true, "webhook_events": false }
}
```

The file is optional: older packages and older apps keep working. The package
builder `scripts/build-content-package.mjs` rejects token fields, so a token
can never be published through the content channel.

## Token storage

The bot token never goes into the content package, the site, logs or crash
text. Each platform uses its secret store:

- Windows: DPAPI for the current user, like the existing playit secret.
- Linux: a 0600 file owned by the user, matching the existing playit secret.
  Switching to the freedesktop Secret Service needs a new dependency and is
  still open.
- Android: an app-private file protected with a key from the Android Keystore
  (AES-GCM). This still needs the JNI bridge; until then no bot setup is
  offered on Android.

Only a masked hint (for example `Bot ••••abcd`) is shown in the UI. The user
can replace or remove the token at any time; replacing it resets the Discord
connection.

## Handoff to nodes

A paired node receives the token only when the owner selects that node in the
bot settings. The transfer uses the existing authenticated node tunnel with
pinned TLS certificate. The token is not written into node config files on the
main computer, not shown in node logs and stored on the node with that node's
platform secret store. The node acknowledges receipt without echoing the
token. Deleting the token removes it from the main computer and sends a delete
command to connected nodes.

## Next steps

1. App side: parse `data/discord_bot.json` from the content package with
   validation and an "unknown schema is ignored" rule.
2. Settings section: enter, replace and remove the token; show connection state
   and the bot invite link.
3. Discord client: outbound Gateway WebSocket, identify with the token, handle
   slash commands `/status` and `/address`, respect rate limit headers.
4. Localized command registration and status message from server data.
5. Node handoff for the bot token with tests for wrong or missing secrets.
