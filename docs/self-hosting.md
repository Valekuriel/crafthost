# Self-hosting package — concept

Status: concept and proposal only. Nothing in this document is implemented,
released, versioned or available today. The core Crafthost app stays free for
friends and small private servers. This document describes an optional
"Self-hosting" add-on for operators who run servers for other people.

No release version is assigned to any stage below. Stage numbers are planning
order only.

## 1. Goal and audience

The add-on turns Crafthost from a desktop server manager into background
software for small hosting operators. The target operator is a person or a very
small team that:

- runs one or a few machines for friends, a community or paying customers;
- moves from Pterodactyl and wants more control over policies that Pterodactyl
  exposes only through panels, eggs, schedules or custom code;
- wants to keep its own website, billing and support instead of learning or
  depending on another full panel;
- needs a stable API for starts, stops, files, backups, limits and domains.

The add-on polishes existing core parts (service operation, accounts, audit,
nodes, web panel) and adds an operator layer on top. It does not remove or
restrict features from the free core for friend hosting.

Out of scope for this document: pricing, licence terms for the add-on, a hosted
Crafthost service, a billing system and a customer-facing panel built by us.

## 2. Running as a service

### Current state

Today Crafthost is primarily a desktop app. It has a CLI, a separate local
`crafthost-panel` binary and a node agent. Linux systemd unit templates exist
in `packaging/systemd/` (`crafthost-panel.service` and
`crafthost-node.service`). The web panel binds loopback only and is meant for
the local machine or a reverse proxy.

### Target state

The add-on installs a long-running service mode for the panel and node on one
host. No logged-in desktop session is needed.

**Windows service**

- Register the panel/daemon as a Windows service (SCM). The service runs the
  same core library, not the egui window.
- Run under a dedicated local service account with write access only to the
  data folder and the server root. Do not run as the interactive user.
- Autostart at boot; restart after crash with backoff (for example 5 s, 15 s,
  60 s, then every 5 minutes). Restart only the daemon; running game servers
  are separate processes and are reconciled on restart (reattach to a live
  process, mark a dead one Stopped).
- Clean shutdown on service stop or system shutdown: stop accepting new API
  work, send `stop` to every managed server, wait a bounded grace period
  (configurable, default 30 s), then terminate remaining server processes and
  record the reason in the audit log. Never leave a half-written backup or
  restore.

**Linux systemd**

- Ship `crafthost.service` and `crafthost-node.service` templates with
  `Restart=on-failure`, `RestartSec`, `TimeoutStopSec`, `KillMode=mixed` and
  `ProtectSystem=strict` plus explicit `ReadWritePaths=`.
- Use one service account and private folders (`UMask=0077`, data folder
  `0700`). The node agent keeps connecting outbound; it opens no public port.
- `systemctl stop` must trigger the same graceful stop path as the Windows
  service.

**Status file**

A machine-readable status file (for example `status.json` in the data folder)
is written atomically, with a timestamp, daemon version, node id, listen
address, last error and counts (configured servers, running, queued, stopping,
failed). It helps external monitoring and is not a control interface; all
control goes through the API.

**Logs**

- The daemon logs structured lines to stdout/journald on Linux and to a
  rotating file plus Windows Event Log on Windows.
- The log folder rotates by size and age (for example 10 MiB, 7 files).
- Secrets, tokens, passwords, TOTP secrets, webhook URLs and full file contents
  never appear in logs. Existing redaction rules stay in force.
- Per-server stdout/stderr stays in the server folder as today and is also
  reachable through the API.

**Self-update in service mode**

- Download the signed/verified release package, check SHA-256 and signature,
  stage it next to the installed version.
- A small updater helper (not part of the running server process tree) stops
  the service, replaces the binary, restarts it and watches the first start.
- If the new version fails to write its status file or exits within a startup
  window, the helper restores the previous binary and restarts it. The failure
  is logged and shown in the API.
- Updates can be manual, on a schedule or by API; a maintenance window and
  "do not restart while servers are starting/restoring" rule apply. Running
  game servers are gracefully stopped before a daemon update unless the
  operator explicitly allows a restart later.
- Service mode must never ask for UAC or a desktop prompt. If the service
  account lacks permission to replace the binary, the API returns a clear
  error with the install path.

## 3. Customers and limits

- **Operator account:** the first account is the operator/root account. It
  owns the service, nodes, global limits, API tokens, domains and settings.
- **Customer accounts:** operator creates customer accounts. A customer can own
  servers and sub-accounts under its own tenant boundary. Customers never see
  other tenants' servers, files, backups, audit entries or nodes.
- **Quotas per customer and per server:** RAM (MiB), player slots, disk (MiB
  or GiB), CPU weight or cores, number of servers and number of simultaneous
  running servers. Limits can be lower at server level than at customer level;
  the lower value wins.
- **Enforcement:** quotas are checked before create, start, switch, backup
  restore and upload. RAM/CPU limits are passed to the runtime and measured;
  disk is measured from the server folder or enforced by filesystem quota
  where available. Exceeding a limit refuses the action with a clear error
  instead of silently starting or deleting data.
- **Roles and permissions:** operator, customer owner, customer user (view or
  control shares as today). Customers cannot manage nodes, service settings or
  other customers. Operator actions on a customer server are written to both
  the operator audit and the customer audit.
- **Audit:** append-only, tenant-filtered views with export. Every API token
  use that changes state, quota change, login, server action, file write and
  policy change is recorded. Audit records include actor, tenant, action,
  target, timestamp and result, never secrets.
- **Current base to reuse:** local accounts, Argon2id passwords, TOTP, server
  shares, read-only API keys, node token hashes and `audit.jsonl` already
  exist. The add-on extends these; it does not build a second account system.

## 4. API as the core

The add-on is API-first. The operator's own website, billing and support tools
use the API. We do not build an operator web panel.

### Coverage and authentication

- Versioned JSON REST API (for example `/api/v1/...`) plus an event stream for
  console output and state changes (server-sent events or WebSocket). Every
  action in the desktop app must be available through the API with the same
  validation: create/import/modpack servers, start, stop, restart, kill,
  console command and log stream, players, files, settings, backups and
  restore, software/version switch, mods/plugins, schedules, nodes and
  diagnostics.
- Reuse the existing `PanelService`, `Node` trait and remote node protocol
  behind a thin HTTP layer. The desktop app and API must call the same service
  functions so permission checks cannot drift.
- Token types: operator tokens and customer tokens, with scopes (for example
  `servers:read`, `servers:control`, `files:write`, `backups:restore`,
  `domains:manage`), tenant binding, optional expiry and revocation. Tokens
  are shown once and stored as hashes. Existing read-only `ck_` keys continue
  to work for read access.
- Idempotency keys for state-changing requests, audit logging, rate limits and
  consistent JSON errors with machine-readable codes.
- Remote nodes keep their pinned TLS transport and outbound heartbeat. The
  API front must proxy node actions without weakening path checks or node
  authentication.

### Extra controls beyond Pterodactyl

These policies are part of the add-on and configurable per customer, server
or server group:

- **Stop after inactivity:** stop a server after a chosen time with zero
  players. Conditions are explicit: no players, no console input, no active
  backup/restore/install/transfer job and not marked 24/7. Activity resets the
  timer.
- **24/7 mode:** a server marked 24/7 is never stopped by inactivity, empty
  time or automatic capacity shutdown. Only explicit stop, crash policy,
  quota or operator action stops it.
- **Auto-stop rules:** empty for N minutes; stop after a crash loop (for
  example three crashes in 15 minutes); stop when a disk or memory threshold
  is reached; stop at an end time. Every automatic stop records its trigger in
  the audit log and server state.
- **Schedules:** timed restarts, backups, console commands, start/stop windows
  and time zones. Schedules already exist in the core; the add-on adds API
  management and operator-level policies.
- **Limits:** maximum concurrent running servers globally, per node and per
  customer, CPU cores/weight, RAM ceiling, disk quota, player slots and start
  rate limits.
- **Start queue and recommendation:** when capacity is tight, start requests
  enter a FIFO or priority queue. The scheduler checks free RAM and CPU on the
  target node, existing reservations and hard limits, then admits or queues.
  The API returns a recommendation (best node, expected wait, why queued).
  24/7 servers count against reservations; stopping a server frees its slot
  for the next queued start. The queue is visible through the API and records
  why an entry is waiting.

### Web panel policy

When the self-hosting add-on is active for external operation, the built-in
friend web panel (the local browser UI on port 8443) is disabled for external
use. The operator and customers use the API and the operator's own site. The
desktop app can remain as a local operator tool on the host, but it is not a
customer interface. The API exposes a policy flag that reports this state, and
the panel listener must actually refuse requests, not only hide the menu.

## 5. Domains

Domain automation is optional and belongs to the operator layer.

- **Operator domain:** the operator connects a base domain (for example
  `mc.example.com`) and a DNS provider token. The first provider is Cloudflare;
  the adapter design allows more providers later. Tokens need only DNS edit
  permission for that zone and are stored in the platform secret store, never
  returned by the API.
- **Automatic customer subdomain:** when a customer server is created or a
  hostname is requested, the API creates `<name>.<base>` with an A/AAAA record
  to the node's public address and, for Java on a non-default port, an SRV
  record `_minecraft._tcp.<name>.<base>` pointing to the hostname with the
  service port. Records are idempotent, use a low TTL, and are removed or
  marked offline when the server or hostname is deleted. DNS errors are
  reported without exposing the token.
- **Customer's own domain:** optional. The operator API returns a ready-to-send
  instruction sheet. For Java the customer can add a CNAME from a subdomain
  (for example `play.customer.example` → `alpha.mc.example.com`) or an SRV
  record `_minecraft._tcp.play.customer.example` with the service port and
  target `alpha.mc.example.com`; for a default port a plain A record to the
  node address also works. Apex domains cannot use CNAME, so SRV or an A
  record plus port is the practical choice there. Bedrock does not use SRV
  records; Bedrock players enter the hostname and UDP port separately.
  Verification checks that DNS resolves to the expected target before the
  hostname is marked active.
- **No operator web panel:** we provide API endpoints and DNS automation, not
  a hosting website. Operators build their own ordering, billing and support
  front end and call the API.

## 6. Extension Store (separate from the core)

The Extension Store is a separate product. It is not bundled into core
Crafthost and is not required for the self-hosting package.

- **Extension API:** documented hooks and events for extensions to add
  commands, API endpoints, notifications, panel widgets or policies. A
  manifest declares permissions, compatible Crafthost versions and entry
  points. Extensions run with explicit permissions, not silently as root.
- **Signing:** each published extension version is signed (for example ES256,
  matching the existing signed content approach). Clients verify the
  signature and checksum before install or update. Revocation list for bad
  releases.
- **Store in app and website:** browse, search, install, update and remove.
  Store listings show publisher, version, permissions and compatibility.
- **Publisher login:** GitHub login with OAuth device code. No Crafthost
  account is needed for publishing.
- **Submission flow:** the publisher opens a pull request against a dedicated
  branch in the Crafthost repository. A bot runs checks (manifest schema,
  signature, checksum, permission review rules, malware/static checks,
  duplicate names, compatibility). A short human review follows. Merge into the
  branch publishes the entry; the stable store index is built from reviewed
  entries only, not directly from arbitrary branches.
- **Boundaries:** the store code lives in its own repository/service. Core
  Crafthost only gets a minimal extension host if and when the extension API
  ships. Store accounts, moderation tools and GitHub tokens never enter the
  core.

## 7. Isolation — the honest gap

Today Crafthost starts Minecraft servers directly on the host. There is no
container, no per-server OS user and no sandbox. A server process:

- runs as the same OS user as Crafthost;
- can read and write every file that user can reach, including other servers,
  panel data, backups and tokens, if a malicious jar or plugin chooses to;
- can spawn child processes, open ports and consume CPU or disk until the OS
  stops it;
- can be a malicious mod, plugin or server jar even when the customer is
  friendly.

That is acceptable for friends and a private server where everyone trusts
everyone. It is **not acceptable for paying strangers**. Before public
customer hosting, the add-on needs at least:

- one OS user or container per customer/server with filesystem permissions
  that deny access to other tenants, the data folder and secrets;
- cgroup/container limits for RAM, CPU, PIDs and disk quota, and network
  isolation or at least port allocation control;
- read-only runtime base and no host mounts; a writable server folder only;
- Linux as the supported isolation host (namespaces, cgroups v2, rootless
  containers/Podman or similar). Windows services and Android are not a
  sufficient sandbox for untrusted customers. A Windows host can run the
  service for trusted users, but public paid hosting should require the Linux
  isolation stage;
- process and network audit, crash/abuse handling and a clear operator policy
  for illegal content and attacks.

The concept does not pretend that the current launcher is isolated. Stage 5
below is a hard gate for public paid hosting.

## 8. Stages

Each stage is independently testable and independently usable. No version
numbers are assigned. Stages 1–3 are proposed for "Coming next"; stages 4–6
and later items are "Further out".

### Stage 1 — Service mode and operations

Deliver Windows service and hardened systemd templates, status file, rotating
logs, graceful shutdown, crash restart and self-update with rollback.

Testable: install as service, reboot, kill daemon, stop service with running
servers, update to a good and a broken build, inspect status/logs. Usable today:
a single operator can run Crafthost on a headless or dedicated machine without
opening the desktop.

### Stage 2 — Operator API, customers, quotas and audit

Deliver versioned API with scoped tokens and full desktop parity, operator and
customer tenants, RAM/slot/disk quotas, permissions, tenant audit, and disable
the friend web panel for external operation.

Testable: API parity matrix against desktop actions, two tenants cannot see
each other, quota refusal cases, token revocation, audit completeness, panel
listener refusal. Usable: operator can onboard a few known customers with its
own front end or scripts.

### Stage 3 — Policies, schedules and start queue

Deliver inactivity stop, 24/7 flag, auto-stop rules, schedules via API,
concurrent-running limits and the capacity-aware start queue with
recommendations.

Testable: fake players/console activity, idle timer, crash loop, queue order,
capacity accounting, 24/7 exemption, node full and node back. Usable: small
operator can run mixed 24/7 and on-demand servers without overcommitting a
machine.

### Stage 4 — DNS automation

Deliver Cloudflare adapter, automatic customer subdomains with A/SRV records,
cleanup and the customer-domain instruction/verification API.

Testable: mocked DNS API and real Cloudflare test zone, duplicate/idempotent
requests, deletion cleanup, customer CNAME/SRV guide and resolution checks.
Usable: operator can hand out hostnames through its own site.

### Stage 5 — Tenant isolation and resource enforcement

Deliver Linux per-tenant sandbox (container or OS user per server), CPU/RAM/PID
and disk enforcement, restricted mounts/network, and a security checklist.

Testable: escape attempts from a server process, cross-tenant file reads,
fork/CPU/disk stress, port binding, restore/backup inside sandbox. Usable:
public paid hosting for untrusted customers, subject to operator policy.

### Stage 6 — Extension API and separate store

Deliver extension API and permissions in core, then the separate store service:
signing, store UI on app/website, GitHub device login, PR branch submission,
bot checks and review.

Testable: sample extension install/update/revoke, bad signature refused,
permission scope checks, publisher login and bot rejection cases. Usable:
publishers can submit reviewed extensions while core stays lean.

### Later (Further out)

Pterodactyl import helper for panel/daemon data, multi-node placement
recommendations, panel database storage migration (SQLite) and panel database
backup/restore, richer operator reporting, additional DNS providers and
billing hooks for operators who want them. No dates and no promise.

## 9. Open decisions before build

- Add-on packaging and licence; no price is decided here.
- Which Windows service host/library to use and whether Windows is supported
  only for trusted private hosts (recommended) or for public customers
  (blocked until a real Windows sandbox exists).
- Container runtime choice for Stage 5 and how files/backups move in and out.
- DNS provider priority after Cloudflare and token permission model.
- Whether the existing local web panel is compiled out or refused at runtime
  when the add-on is active.
- How the API version and extension API stay compatible with panel/node
  protocol versions.
- Migration scope from Pterodactyl and what can be imported safely.
