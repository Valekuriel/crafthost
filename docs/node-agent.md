# Run a second computer as a Crafthost node

This page explains how to run `crafthost node` on a second computer (Windows
or Linux) or on an Android phone in the Crafthost app and attach it to a
panel. The node opens **no local port**. It connects out to the panel over
HTTPS and sends a heartbeat every 30 seconds.

## How the connection works

- The node sends only outbound HTTPS requests to the panel. No inbound port is
  opened on the node, no firewall rule is added, and Windows Firewall does not
  ask about a new listener.
- The panel keeps its normal loopback listener (`127.0.0.1:8443` for
  `crafthost-panel`). It does not open a public port either.
- From another computer, use an HTTPS address that reaches the panel, for
  example a TLS reverse proxy (Caddy or nginx, see
  [linux-operations.md](linux-operations.md#reverse-proxy-for-the-panel)) or a
  tunnel you already run. The agent accepts `https://` addresses with a valid
  certificate.
- Plain `http://` is accepted only for loopback (`127.0.0.1`, `localhost`,
  `[::1]`) during local tests.
- On the same computer, `https://127.0.0.1:8443` works without a public CA:
  the agent pins the panel's own certificate from `panel_tls_cert.der` in the
  data folder. Start the panel once before the agent so that file exists.
- The node address and port in the Nodes dialog are only a label for the
  machine. The agent does not listen on that address or port.

## 1. Create the node in the panel

### Pairing code (recommended)

1. Open Crafthost on the main computer and sign in as an owner or admin.
2. Open **Settings > Nodes > Open Nodes > Pair a node** and click
   **Create pairing code**. A short code such as `ABCD-EFGH` appears with a
   10-minute countdown and a progress bar. **New code** replaces it at once.
   In the web panel, open **Nodes > Pair a node**. The panel runs the same
   pairing gateway while the code is shown, shows the remaining time and
   stops the gateway when the code is used, expires or the box is closed.
3. On the device that becomes the node, open **Connect as node**: in the
   Android app, the desktop app under **Settings > Node** (or the Hub entry
   **Connect as node**), or the web panel under **Nodes > Connect as node**.
   Enter the code and a device name, then click **Connect**.

The node finds the main computer on the local network (UDP discovery on port
38413, plus the emulator host alias `10.0.2.2`), redeems the code over pinned
TLS on the pairing gateway and saves `node_agent.json` plus the node token.
The desktop app and the web panel start the outbound agent right away; the
node appears in the node list with name, platform and load. In the web panel,
**Nodes > Connect as node** also offers **Set up by hand** and **Stop node
agent**, and a paired panel resumes the agent at its next start. The code works once, expires after 10
minutes, and a wrong, used or expired code shows a clear message. While a code
is active the main computer listens on HTTPS port 38413 on `127.0.0.1` and its
LAN address; the node still opens **no** port and only connects outbound. The
gateway stops when Crafthost closes.

### Manual token setup (Advanced)

1. Open Crafthost on the panel computer and sign in as an owner or admin.
2. Open **Settings > Nodes > Open Nodes** and expand **Advanced**.
3. In **Add node by token**, enter a name such as `Android phone` and the
   node's address with port, for example `192.168.1.20:38412`. This is only a
   label; no port is opened.
4. Click **Add with token** and then **Copy token**. The token is shown once;
   the panel stores only its SHA-256 hash.

## 2. Connect the node (recommended: in the app)

On the device that becomes the node, open **Connect as node** (Android app, or
desktop **Settings > Node**), expand **Set up by hand**, enter the main
computer address and paste the node token, then click **Connect with token**.

- Same computer as the panel: address `https://127.0.0.1:8443`.
- In the web panel: **Nodes > Connect as node > Set up by hand**.
- Another computer: the panel's reachable `https://` address (TLS reverse
  proxy or tunnel). Remote HTTPS uses the system trust store.
- No port is opened on the node and no firewall rule is added.

The app saves `node_agent.json` and the node token in the data folder, starts
the outbound agent right away and resumes it at the next app start.

## Move a server to another node

1. Stop the server. A running server cannot be moved.
2. Open the server's **Settings > Node** card in the desktop app, or the
   **Settings > Node** section in the web panel, and choose **Move server**.
3. Pick the target node and a new or empty folder on that node. Crafthost
   copies every file except `session.lock` in chunks, checks the folder and
   keeps files above the 64 MiB transfer limit out with a clear message.
4. Start the server on the new node when the move finishes. Java is picked
   automatically there. The old folder and the backups stay on the old node,
   and an audit entry records the move.

On a phone, the node still only connects out; the panel does the copy between
the two nodes.

## Test with two real computers (manual checklist)

The automated test `tests/lan_node.rs` starts a panel and a node with separate
data folders on one computer and uses the computer's real LAN address, not
loopback. It covers server setup, enrollment, Start, Stop, console, files and a
server move. The items below still need a second physical computer.

1. Put both computers on the same local network and install the same Crafthost
   version on both. Use a new test server folder, not your normal server.
2. On the main computer, sign in as owner or admin and open **Settings > Nodes
   > Open Nodes > Pair a node > Create pairing code**. On the second computer,
   open **Settings > Node** (or the Hub entry **Connect as node**), enter the
   code and a device name, and click **Connect**. Allow Crafthost on the main
   computer for private networks if Windows Firewall asks. The node opens no
   port.
3. Check that the node appears online in the main computer's node list. If the
   two computers are on different subnets or a VPN blocks UDP discovery on port
   38413, use the manual token setup and an HTTPS address that reaches the main
   computer (see the reverse proxy section in
   [linux-operations.md](linux-operations.md#reverse-proxy-for-the-panel)).
4. Create a test server on the main computer (for example Paper 1.21.4 in a
   new folder). Start it, watch the Live console, send `say hello`, stop it, and
   read and change a small file in the Files tab.
5. With the server stopped, open the server's **Settings > Node** card, choose
   **Move server**, pick the second computer and a new or empty absolute
   folder there (for example `C:\CrafthostTest\moved` or
   `/home/you/crafthost-moved`). Start the server on the node afterwards and
   check the console, stop it, and read the moved file again.
6. Check on the second computer that the moved folder exists, Java was picked
   or downloaded there, and the old folder and backups stayed on the first
   computer. Optionally move the server back to a new empty local folder.
7. Stop the node agent and remove the test node entry and test folders when the
   run is finished.

Only this real run checks two separate operating systems and disks, real LAN
firewall and UDP discovery behavior, Java setup on the second computer, a real
phone as node, and an internet-facing HTTPS reverse proxy or tunnel.

## 3. Or start the agent from a terminal

One command is enough:

```sh
crafthost node --panel https://panel.example.org --token PASTE_NODE_TOKEN_HERE
```

`--token` is saved to `node_token` in the data folder, so later starts only
need:

```sh
crafthost node --panel https://panel.example.org
```

On the same computer as the panel use `--panel https://127.0.0.1:8443`.
Instead of `--token` you can set `CRAFTHOST_NODE_TOKEN` or put the token into
the token file (`~/.local/share/crafthost/node_token` on Linux,
`%APPDATA%\Crafthost
ode_token` on Windows) and pass `--token-file <path>`
for another location.

Useful options:

- `--panel <url>`: panel base URL. Default: `https://127.0.0.1:8443`.
- `--name <name>`: label sent at registration when the record name is empty.
  By default the node identity name is used.
- `--token`, `--token-file`: see above. Precedence is argument, then
  `CRAFTHOST_NODE_TOKEN`, then the token file.
- Omit `--token` and `--token-file` to use the default `node_token` file in the
  data folder.

Expected console output:

```text
Using node token from the token file /home/me/.local/share/crafthost/node_token.
Crafthost node agent (My PC) starting.
Panel: https://panel.example.org
Heartbeat: every 30s, offline after 90s. No local port is opened.
Registered with the panel as My PC (node-0123456789ab).
Heartbeat sent: 2 server(s), CPU 7%, memory 1.2 GiB / 16.0 GiB.
```

The token itself is never printed. The first heartbeat is sent at once, then
every 30 seconds with the local server list (names from this computer's
Crafthost store) and the measured CPU and RAM of the node machine.

Stop the agent with `Ctrl+C`. A clean stop sends an offline request at once,
so the panel shows the node offline without waiting for the 90-second timeout.
A node that stops without a clean stop turns offline after 90 seconds without
a heartbeat.

## 4. Check it in the views

- Desktop: **Settings > Nodes > Open Nodes** reloads every 5 seconds while
  open. The **Node overview** lists this computer and every remote node with
  status, server count, CPU, RAM, disk usage and last answer time. Click a
  node name to show its servers with status. Windows and Linux use a table;
  Android and narrow phone screens use cards. Offline or disabled nodes show
  `n/a` instead of old load values. A real loopback test with a second node on
  another port is `cargo test --test node_overview_live -- --ignored`.
- Web panel: the **Nodes** table shows status, last response, server count,
  agent version, CPU, memory and free disk. Click **Refresh** to load the
  latest heartbeat. `offline` is shown after a clean stop or after the timeout.

In the web panel, the Nodes table also offers **Disable**, **Enable** and
**Reconnect** for remote nodes. Disable keeps the node record and stops using
the node until it is enabled again; Reconnect probes the node at once instead
of waiting for the next health check. The local node keeps these actions
disabled with a reason.

## 5. Rotate a token

1. In the desktop Nodes dialog, click **Rotate token** on the remote node.
2. Copy the new token with **Copy token**. It is shown once.
3. On the node, run `crafthost node --panel <panel URL> --token <new token>`
   once (saves the token), open **Set up by hand** in the app and connect
   again, or update the token file or environment.
4. Restart the agent on the node if it runs from a terminal.

The old token stops working at once. An agent that still uses it gets HTTP 401
with a clear console message and keeps retrying with backoff; the panel keeps
the node offline until the new token registers.

## 6. Error messages and recovery

The agent never stops on a send error. It retries with exponential backoff from
1 second up to 5 minutes, and prints a clear English line on the console:

- **Wrong panel address** (for example `http://192.168.1.5:8443`): startup
  fails before any request with `The panel address ... is not allowed. Use
  https://host:port, or loopback http://127.0.0.1:port...`. Fix `--panel` and
  start again.
- **Expired or rotated token**: `Registration rejected` or `Heartbeat rejected`
  with the panel message and `The node token is expired or rotated; copy the
  current token from the panel and restart this node. Retrying in ...`. Rotate
  the token, update the token file, restart the agent.
- **Disabled node**: `... refused: This node is disabled. Enable this node in
  the panel, then wait for the next retry.` Enable the node in the panel (or
  add a new one), and the retry succeeds.
- **Panel briefly away**: `Registration failed: ... Could not reach the panel
  ... Retrying in 1s.` then `2s`, `4s`, ... up to 5 minutes. When the panel is
  back, the agent prints `Panel connection restored.` and continues. No restart
  is needed.
- **Node restart**: each start registers again with the same token and sends a
  heartbeat. The panel shows online again after registration. No duplicate
  node is created.
- **Loopback HTTPS certificate missing** on the same computer: start the local
  panel once so it creates `panel_tls_cert.der`, or use the panel's HTTPS proxy
  address.

## systemd on Linux

Use `packaging/systemd/crafthost-node.service`. Set `CRAFTHOST_PANEL_URL` to
the panel's HTTPS address and place the token in
`/var/lib/crafthost/node_token` with owner `crafthost` and mode `0600`:

```sh
sudo install -o crafthost -g crafthost -m 0600 /dev/null /var/lib/crafthost/node_token
sudo editor /var/lib/crafthost/node_token
sudo systemctl daemon-reload
sudo systemctl enable --now crafthost-node.service
journalctl -u crafthost-node.service -f
```

## Pairing code without an open port (CLI)

`crafthost node pair` creates a one-time 8-character code (or pairing link)
from the command line. Enter it on the main computer under **Nodes > Advanced >
Add remote node > Pairing code**; the older direction also works with **Pair a
node** in the desktop app when the code is shown on the panel. The code is
valid for 10 minutes and works once; no port is opened on the node. Start the
outbound agent on the node afterwards:

```sh
crafthost node pair
crafthost node --panel https://panel.example.org
```

The code is valid for 10 minutes and works once. On the same computer use the
panel URL shown by the desktop app, or `https://127.0.0.1:8443` when the panel
service runs there. If no panel service is listening, the agent prints a clear
message and keeps retrying instead of showing a raw socket error.

## Legacy listener mode

`crafthost node serve` is the old HTTPS enrollment and remote-control listener.
It is the only mode that opens a node port and may trigger a firewall prompt on
Windows. The pairing-code workflow and the heartbeat agent described on this
page do not need it.
