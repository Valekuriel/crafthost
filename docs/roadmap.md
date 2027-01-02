# Roadmap — planned work

Status: plans only. Nothing on this page is released, available in the current
build, or assigned to a release version unless it appears in the shipped
release history on the website or in `docs/changelog.md`.

The website `/roadmap/` and `GET /api/roadmap` use the same planned items as
this file. The deployed site currently shows the last published stable release
under "Here now"; the items below are not shipped.

## Coming next — Self-hosting package (planned, not released)

Concept and technical design: [self-hosting.md](self-hosting.md).
Implementation plans: [Stage 1 service mode](self-hosting-stage1.md),
[Stage 2 operator API](self-hosting-stage2.md).

1. **Service mode and operations** — Windows service and hardened systemd
   units, autostart, crash restart, atomic status file, rotating logs, graceful
   shutdown of all servers, and self-update with rollback in service mode.
2. **Operator API, customers, quotas and audit** — versioned API with scoped
   tokens and parity with desktop actions, operator and customer accounts,
   RAM/slot/disk quotas, permissions, tenant audit, and the friend web panel
   disabled for external operation.
3. **Policies, schedules and start queue** — stop after inactivity with clear
   conditions, 24/7 mode, auto-stop rules, API-managed schedules, concurrent
   running limits, and a capacity-aware start queue with node/CPU/RAM
   recommendations.

## Further out — Self-hosting package (planned, not released)

4. **DNS automation** — operator base domain, automatic customer subdomain
   with A and SRV records through a DNS API (Cloudflare first), customer-owned
   domains via CNAME or SRV with instructions and verification. No operator
   web panel from Crafthost; operators build their own site on the API.
5. **Tenant isolation and resource enforcement** — per-customer sandbox on
   Linux with filesystem, CPU, RAM, PID, disk and network limits. Required
   before offering public paid hosting to untrusted customers. Today servers
   start directly on the host without containers.
6. **Extension API and separate Extension Store** — extension permissions and
   hooks in the core; signing, store in app and website, GitHub device-code
   login, pull-request submission to a branch, bot checks and short review in a
   separate store service. Not part of the core.
7. **Later items** — Pterodactyl import helper, multi-node placement
   recommendations, panel database storage/backup, more DNS providers and
   operator reporting.

## Existing further-out ideas

These ideas were already listed before the self-hosting concept and remain on
the further-out list with no version or date: server import, scheduled tasks,
automatic backups, crash detection, server assistant, multi-user panel, node
move, Android as a node, second tunnel, world management, CLI, lighter app,
more languages, Crafthost Discord bot, stronger app security. The website list
is kept as-is until it is cleaned up separately. Nothing in this file claims a
version, date or availability.

## Rules for this roadmap

- Do not add a version number for work that has no release.
- Mark planned items as planned; never show them as available.
- A stage can ship and be used on its own.
- Public paid hosting requires the isolation stage first.
