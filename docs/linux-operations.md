# Linux operation: panel, node, reverse proxy, upgrade and rollback

This page covers running the web panel and the node agent as systemd services,
putting the panel behind a TLS reverse proxy, and upgrading or rolling back
safely. It contains templates and examples only; nothing here is installed or
run automatically.

## Files and versions

- `crafthost-panel`: the separate web panel binary. It serves the panel on
  `127.0.0.1` only.
- `crafthost`: the desktop/CLI binary. The node service runs it as
  `crafthost node`; there is no separate node executable in this release. The
  agent opens no local port; see [node-agent.md](node-agent.md).
- `packaging/systemd/crafthost-panel.service` and
  `packaging/systemd/crafthost-node.service`: unit templates in the repository.

Panel and node must come from the same Crafthost release. Check both before and
after an upgrade:

```sh
crafthost-panel --version
crafthost --version
```

The node protocol and the panel data format are versioned. Running a panel and
a node from different releases is not supported.

## systemd service setup

Create one system user and the writable folders. Use the same user only on
hosts where the services share data; a separate node host needs the same
minimal setup there.

```sh
sudo useradd --system --home /var/lib/crafthost --shell /usr/sbin/nologin crafthost
sudo install -d -o crafthost -g crafthost -m 0700 /var/lib/crafthost
sudo install -d -o crafthost -g crafthost -m 0750 /srv/crafthost
sudo install -o root -g root -m 0755 crafthost-panel /usr/local/bin/crafthost-panel
sudo install -o root -g root -m 0755 crafthost /usr/local/bin/crafthost
sudo install -o root -g root -m 0644 packaging/systemd/crafthost-panel.service /etc/systemd/system/crafthost-panel.service
sudo install -o root -g root -m 0644 packaging/systemd/crafthost-node.service /etc/systemd/system/crafthost-node.service
```

Adjust the paths in the unit files if your binaries, data or server folders are
different. Keep write access limited to the data folder and the Minecraft
server folders. Both units use `ProtectSystem=strict`; a path outside
`ReadWritePaths=` is read-only for the service.

The templates default to:

- Panel: `CRAFTHOST_PANEL_PORT=8443`, binary binds `127.0.0.1:8443`.
- Node: `CRAFTHOST_PANEL_URL=https://panel.example.invalid`; the agent opens
  no listening port and connects out to that HTTPS URL.

Change the values only through the unit environment, for example with a
drop-in file:

```sh
sudo systemctl edit crafthost-node.service
```

```ini
[Service]
Environment=CRAFTHOST_PANEL_URL=https://panel.example.org
```

The panel binary always binds loopback; only its port and data folder are
configurable. The node agent needs no bind address or port. It reads the node
token from `/var/lib/crafthost/node_token` (owner `crafthost`, mode `0600`) by
default when the unit passes `--token-file`. Put the token there from the
Nodes dialog before the first start:

```sh
sudo install -o crafthost -g crafthost -m 0600 /dev/null /var/lib/crafthost/node_token
sudo editor /var/lib/crafthost/node_token
```

The old HTTPS listener remains available as `crafthost node serve --bind <ip>
--port <port>` for the legacy pairing/TLS flow. It opens a port and is not
used by the token agent template.

Enable and start the services:

```sh
sudo systemctl daemon-reload
sudo systemd-analyze verify /etc/systemd/system/crafthost-panel.service
sudo systemd-analyze verify /etc/systemd/system/crafthost-node.service
sudo systemctl enable --now crafthost-node.service
sudo systemctl enable --now crafthost-panel.service
```

## Check the unit templates locally

From the repository root, run:

```sh
bash packaging/systemd/verify-units.sh
```

The script runs `systemd-analyze verify` on both templates. It works without
systemd as PID 1; `verify` reads the unit files offline. The script also checks
that every `User=` and `Group=` target exists on the host, because
`systemd-analyze verify` does not fail when an account is missing. Use the
`crafthost` service account from the setup above, or create it on the test
machine.

The script accepts only the two expected `Command /usr/local/bin/... is not
executable: No such file or directory` lines when the binaries are not
installed at the template paths. It also ignores diagnostics for units that the
host OS installs under `/usr/lib/systemd/system/` or `/lib/systemd/system/`,
because dependencies can pull those units into the check. Any other output for
the Crafthost templates fails the check, including unknown directives, wrong
section names, missing dependencies and invalid values.

The `systemd-units` job in `.github/workflows/linux.yml` runs the same script on
`ubuntu-latest`. It creates the `crafthost` group and user on the disposable
runner and filters only the missing-binary lines for `/usr/local/bin/crafthost`
and `/usr/local/bin/crafthost-panel`. The job does not start the services, test
the firewall, check file permissions or run the binaries. Use the
`systemctl status` and `journalctl` steps below on the real host for that.

Then check the state and logs:

```sh
systemctl status crafthost-panel.service
systemctl status crafthost-node.service
journalctl -u crafthost-panel.service -f
journalctl -u crafthost-node.service -f
```

### Token heartbeat node (recommended)

Create the node in the desktop **Nodes** dialog with **Add node by token**, copy
the token, and put it in `/var/lib/crafthost/node_token` as shown above. Start
`crafthost-node.service`. The agent registers with the HTTPS panel URL, sends a
heartbeat every 30 seconds and reports offline on a clean stop. It opens no
local port. Full steps and console messages: [node-agent.md](node-agent.md).

### Pairing code without an open port

Run `crafthost node pair` on the node machine, enter the printed code under
**Nodes > Pairing code** in the desktop app, then start the outbound agent:

```sh
crafthost node pair
crafthost node --panel https://panel.example.invalid:8443
```

`crafthost node pair` stores the derived token in `node_token`, prints an
8-character code and a pairing link, and opens no socket. The code is valid for
10 minutes and works once. The node connects outbound to the panel; no port has
to be open on the node and no `node serve` listener is needed. On the same
computer use the panel URL from the desktop app, or `https://127.0.0.1:8443`
when the panel service runs there.

### Legacy listener

`crafthost node serve --bind 127.0.0.1 --port 38412` is the old HTTPS enrollment
and remote-control listener. It opens a port and may trigger a firewall prompt;
the token agent and pairing-code flow do not need it.

The shared panel data folder is `/var/lib/crafthost` in the template. It
contains `config.json` (accounts, servers, shares, nodes, sessions, keys and
audit metadata), generated TLS identities and tokens, and process state.
Permissions are private to the `crafthost` user (`UMask=0077`, data folder mode
`0700`).

If you change a unit file, run `systemctl daemon-reload` again before restarting
the service.

## Reverse proxy for the panel

The panel is not safe to publish directly. The panel itself does not provide
public TLS: it only serves loopback HTTPS with a local self-signed certificate
and accepts only loopback host names. Terminate public TLS at Caddy or nginx, and
let only that proxy reach `127.0.0.1:8443`.

The proxy must rewrite the upstream `Host` and `Origin` headers to the loopback
authority. The panel rejects public host names and public origins as a
DNS-rebinding protection. Replace `panel.example.invalid` with your own domain
and certificate paths; no real domain, token or key belongs in this repository.

### Caddy

```caddyfile
panel.example.invalid {
    reverse_proxy https://127.0.0.1:8443 {
        header_up Host 127.0.0.1:8443
        header_up Origin https://127.0.0.1:8443
        transport http {
            tls_insecure_skip_verify
        }
    }
}
```

`tls_insecure_skip_verify` is required because the panel's loopback certificate
is self-signed. Caddy obtains and renews the public certificate for your real
domain.

### nginx

```nginx
server {
    listen 443 ssl;
    server_name panel.example.invalid;

    ssl_certificate /etc/letsencrypt/live/panel.example.invalid/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/panel.example.invalid/privkey.pem;

    location / {
        proxy_pass https://127.0.0.1:8443;
        proxy_ssl_verify off;
        proxy_set_header Host 127.0.0.1:8443;
        proxy_set_header Origin https://127.0.0.1:8443;
    }
}
```

`proxy_ssl_verify off` is only for the loopback connection to the panel's
self-signed certificate. Keep the public listener on HTTPS and do not forward
plain HTTP from the internet.

## Upgrade

1. Read the release notes and back up the current state. Keep the old binaries
   and the data folder together:

   ```sh
   sudo systemctl stop crafthost-panel.service
   sudo systemctl stop crafthost-node.service
   sudo mkdir -p /var/backups/crafthost
   sudo cp -a /var/lib/crafthost /var/backups/crafthost/data-$(date +%Y%m%d-%H%M%S)
   sudo cp -a /usr/local/bin/crafthost /var/backups/crafthost/crafthost.old
   sudo cp -a /usr/local/bin/crafthost-panel /var/backups/crafthost/crafthost-panel.old
   ```

   Stop Minecraft servers from the panel first if they should save and shut
   down cleanly. When the node service stops, systemd stops the Java processes
   it started. Their folders, worlds, plugins, backups and configuration stay
   unchanged in the server folders (for example `/srv/crafthost/...`). A node
   restart does not delete or move a server. After the node starts again, the
   servers are shown as stopped and must be started again.

2. Replace both binaries with files from the same release. Use a temporary file
   and a rename, so a service never sees a half-written executable:

   ```sh
   sudo install -o root -g root -m 0755 crafthost.new /usr/local/bin/crafthost.new
   sudo install -o root -g root -m 0755 crafthost-panel.new /usr/local/bin/crafthost-panel.new
   sudo mv /usr/local/bin/crafthost.new /usr/local/bin/crafthost
   sudo mv /usr/local/bin/crafthost-panel.new /usr/local/bin/crafthost-panel
   ```

   If the new release changes the unit files, install them as well and run
   `sudo systemctl daemon-reload`.

3. Start the node first, then the panel:

   ```sh
   sudo systemctl start crafthost-node.service
   sudo systemctl start crafthost-panel.service
   sudo systemctl status crafthost-node.service crafthost-panel.service
   journalctl -u crafthost-node.service -n 100 --no-pager
   journalctl -u crafthost-panel.service -n 100 --no-pager
   ```

4. Open the panel through the reverse proxy and check the version display,
   accounts, servers and the audit log. Start the Minecraft servers again.

### Data format migration

The panel reads `config.json` and migrates older documents on the first start
of the new version. The migration is atomic: the new document is written to a
temporary file and renamed into place. `audit.jsonl` keeps the full audit
history. Back up the data folder before the first start of a new release, and
do not edit `schema_version` by hand.

## Rollback

Roll back both binaries and the data folder together. A newer document with a
higher `schema_version` is rejected by an older binary, so a binary-only
rollback can fail with a "written by a newer Crafthost" error.

1. Stop the panel and the node:

   ```sh
   sudo systemctl stop crafthost-panel.service
   sudo systemctl stop crafthost-node.service
   ```

2. Restore the previous binaries and the pre-upgrade data folder. Copy the
   current data folder aside first if you want to keep audit entries written
   after the upgrade.

   ```sh
   sudo cp -a /var/lib/crafthost /var/backups/crafthost/data-before-rollback-$(date +%Y%m%d-%H%M%S)
   sudo rm -rf /var/lib/crafthost
   sudo cp -a /var/backups/crafthost/data-<timestamp> /var/lib/crafthost
   sudo cp -a /var/backups/crafthost/crafthost.old /usr/local/bin/crafthost
   sudo cp -a /var/backups/crafthost/crafthost-panel.old /usr/local/bin/crafthost-panel
   ```

3. Start the node, then the panel, and check the logs and versions again:

   ```sh
   sudo systemctl start crafthost-node.service
   sudo systemctl start crafthost-panel.service
   crafthost --version
   crafthost-panel --version
   journalctl -u crafthost-node.service -n 100 --no-pager
   journalctl -u crafthost-panel.service -n 100 --no-pager
   ```

Servers stay in their folders during rollback too. If a server process is
still running outside the service, stop it before starting the same server
again to avoid two processes using the same world.
