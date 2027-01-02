# Self-hosting Stage 2 — operator API, customers, quotas, audit and web panel off (implementation plan)

Status: planning document only. Not implemented, no release version assigned.
This stage builds on Stage 1 service mode (status file, service wrapper and
clean shutdown). It adds the operator layer and is usable with the operator's
own website or scripts; it does not add DNS automation or tenant isolation.

## 1. Goals

- A versioned API that exposes every action the desktop app can do.
- Operator account, customer accounts and tenant boundaries.
- Per-customer and per-server quotas (RAM, slots, disk, CPU, server counts).
- An append-only, tenant-filtered audit log.
- The built-in friends web panel is disabled when external operation is
  enabled. Operators use the API from their own site; no Crafthost hosting
  panel is added.

Existing building blocks to reuse: `PanelService` and `PanelWeb` in
`src/panel_service.rs` / `src/panel_web.rs`, `PanelData` in `src/panel.rs`,
`Role`/`ServerRole`/`ShareLevel` in `src/users.rs`, `audit.rs`,
`src/limits.rs`, read-only `ck_` API keys, TOTP and `secret_store.rs`.

## 2. API surface

Base: `/api/v1` on the panel listener (loopback by default, behind the
operator's own TLS reverse proxy). JSON only. All state-changing calls require
a bearer token except token creation with an operator password; browser cookie
auth is not accepted for `/api/v1`. Responses use stable error codes
(`quota_exceeded`, `forbidden`, `not_found`, `conflict`, `invalid`,
`rate_limited`) and never return secrets.

### Operator and customer management

| Method | Path | Main fields / purpose |
| --- | --- | --- |
| `POST` | `/api/v1/auth/tokens` | `name`, `scopes`, `expires_at`, optional `customer_id`; returns plaintext token once |
| `GET` | `/api/v1/auth/tokens` | list own/operator token ids, scopes, last use (no secret) |
| `DELETE` | `/api/v1/auth/tokens/{id}` | revoke token immediately |
| `GET` | `/api/v1/operator/status` | service version, state, counts, capacity summary, external mode flag |
| `GET` | `/api/v1/customers` | operator only; list tenants with quota usage |
| `POST` | `/api/v1/customers` | `name`, `slug`, `quota`; creates customer tenant |
| `GET` | `/api/v1/customers/{id}` | tenant details, quota and usage |
| `PATCH` | `/api/v1/customers/{id}` | `name`, `disabled`, `quota` |
| `DELETE` | `/api/v1/customers/{id}` | only when no servers remain or with explicit `force` rule |
| `GET/PUT` | `/api/v1/customers/{id}/quota` | RAM, slots, disk, CPU, server/running limits |
| `GET/POST` | `/api/v1/customers/{id}/accounts` | customer accounts (`username`, `password`, role) |
| `PATCH/DELETE` | `/api/v1/customers/{id}/accounts/{account_id}` | disable, rename, reset password, remove |
| `GET` | `/api/v1/nodes` | operator only; node health and allocated totals |

### Server and resource API (desktop parity)

| Method | Path | Main fields / purpose |
| --- | --- | --- |
| `GET` | `/api/v1/servers` | customer-filtered list with state, limits, node |
| `POST` | `/api/v1/servers` | same fields as create/provision: `name`, `software`, `version`, `memory_mb`, `slots`, `port`, `disk_mb`, `owner`, `node_id`, `accept_eula`, `install_java` |
| `GET/PATCH/DELETE` | `/api/v1/servers/{id}` | read/update metadata or delete (audited) |
| `POST` | `/api/v1/servers/{id}/start` | start; may return `202` with queue/position or `409` quota |
| `POST` | `/api/v1/servers/{id}/stop` | graceful stop |
| `POST` | `/api/v1/servers/{id}/restart` | restart |
| `POST` | `/api/v1/servers/{id}/kill` | force kill (operator/customer owner scope) |
| `GET/POST` | `/api/v1/servers/{id}/console` | read log tail / send command; event stream for live lines |
| `GET/PUT/DELETE` | `/api/v1/servers/{id}/settings` | startup, MOTD, memory, slots, properties |
| `GET` | `/api/v1/servers/{id}/files` | list files/folders under server root |
| `GET/PUT/DELETE` | `/api/v1/servers/{id}/files/{path}` | read/write/delete with size limits and path traversal checks |
| `POST` | `/api/v1/servers/{id}/files/upload` | streaming upload with quota check |
| `GET/POST` | `/api/v1/servers/{id}/backups` | list/create backup |
| `POST` | `/api/v1/servers/{id}/backups/{backup}/restore` | restore (requires stopped/server safety check) |
| `DELETE` | `/api/v1/servers/{id}/backups/{backup}` | delete backup |
| `GET/POST/PUT` | `/api/v1/servers/{id}/schedules` | backup/restart/command schedules (API-managed) |
| `POST` | `/api/v1/servers/{id}/content` | install mod/plugin/modpack/resource pack |
| `GET` | `/api/v1/servers/{id}/players` | online players and test join info |
| `POST` | `/api/v1/servers/{id}/switch` | software/version switch |
| `GET/POST/PUT/DELETE` | `/api/v1/servers/{id}/shares` | customer sub-user shares with `view`/`control` |
| `GET` | `/api/v1/servers/{id}/usage` | RAM, disk, CPU, slots usage vs quota |
| `GET` | `/api/v1/servers/{id}/audit` | tenant-filtered server audit |

All list endpoints accept `limit`, `cursor`/offset and filters; mutations accept
an `Idempotency-Key` header. Streaming console uses server-sent events
(`text/event-stream`) with a bounded buffer and reconnect cursor. Every route
calls the same `PanelService` methods that the web panel/desktop use; do not
duplicate permission or file-path logic.

## 3. Accounts, tenants and permission model

Extend the existing single-tenant account store rather than replacing it:

- `operator` (root/owner): manages service, nodes, customers, global settings,
  all tokens and all audit. Can act on any customer server; actions appear in
  both operator and customer audit views.
- `customer`: a tenant record `{ id, name, slug, disabled, quota, created_at }`.
  A customer account has `customer_id`, `role` (`owner` or `member`), and
  cannot see other tenants, nodes, operator settings or other tenants' tokens.
- Keep existing per-server roles: `Viewer` (read/console view), `Operator`
  (start/stop/commands), `Admin` (files/settings/backups/shares), `Owner`
  (transfer/delete). Existing share roles continue to work inside a tenant.
- Token scopes: `servers:read`, `servers:control`, `files:read`,
  `files:write`, `backups:read`, `backups:write`, `schedules:write`,
  `content:write`, `customers:manage`, `nodes:manage`, `audit:read`,
  `domains:manage` (reserved for Stage 4). A customer token is always bound to
  its `customer_id`; it cannot obtain operator scopes. Operator tokens are
  explicitly marked `operator: true` and audited on use.
- Tokens are 256-bit random values, returned once, stored as SHA-256 hash with
  id, owner, tenant, scopes, expiry, last-used time and revoked timestamp.
  Revocation and customer disable take effect on the next request. Keep legacy
  `ck_` read-only keys working for read-only server endpoints.
- Passwords stay Argon2id; TOTP remains optional for operator accounts. API
  sessions do not use browser cookies.

## 4. Quotas and limits

Quota object (fields on customer and optional lower override on server):

```json
{
  "memory_mb": 8192,
  "slots": 40,
  "disk_mb": 20480,
  "cpu_cores": 4.0,
  "max_servers": 4,
  "max_running_servers": 2
}
```

- Effective limit = lower of customer quota and server override; validation
  reuses `src/limits.rs` rules (sane ranges, warnings for overcommit).
- Enforcement points: create server, start server (RAM, slots, max_running,
  CPU and node capacity), file write/upload/extract, backup create/restore,
  content/install and restore operations. Refuse with `409 quota_exceeded` and
  a machine-readable `field`, `limit`, `current`; never silently start or
  truncate.
- Disk usage is measured from the server folder before writes; a per-node
  filesystem quota is a later hardening step (Stage 5). CPU is a reservation
  and runtime hint, not a hard cgroup limit in this stage.
- Customer `max_running_servers` is the sum of running servers across that
  customer. Node global limits are exposed and enforced with the Stage 3 start
  queue; Stage 2 refuses a start when no capacity remains and records why.

## 5. Audit

- Extend `audit::action` with customer/token/quota/external-mode actions
  (`customer_create`, `customer_update`, `customer_delete`, `quota_change`,
  `token_create`, `token_revoke`, `api_request`, `panel_external_enable`,
  `panel_external_disable`).
- Every audit entry: `id`, `at`, `actor` (account id + username), `tenant`
  (`operator` or customer id), `action`, `target`, `result`, `ip`/request id
  when from API, optional safe details. No passwords, tokens, cookies or file
  content.
- Storage: existing `audit.jsonl` remains append-only; add tenant index/filter
  functions and cursor pagination. Operator can export all or one tenant;
  customer export is limited to its tenant. Retention remains operator
  controlled and changing retention is audited.
- `GET /api/v1/audit` for operator, `GET /api/v1/servers/{id}/audit` for
  tenant scope. Login/token failures are logged without secrets.

## 6. Disabling the friends web panel safely

Add `self_hosting.external_mode` to the panel config (default `false`):

- When `true`, the panel service must **not start the browser web panel
  listener at all**. The startup path checks the flag before `TcpListener::bind`
  and before TLS setup; there is no HTTP handler reachable on the old port.
  Even if a handler is invoked in tests, `/`, `/access`, static panel assets
  and legacy cookie `/api/*` routes answer `503` or `403` with a short "web
  panel disabled; use the API" message. Node protocol endpoints stay
  available only through the separate node path/token.
- The `/api/v1` API listener remains separately configurable on loopback
  behind the operator's reverse proxy. It does not serve panel HTML/CSS/JS.
- Enable/disable only through local operator action (`service` config or
  authenticated operator endpoint), requires explicit confirmation, writes an
  audit entry, clears existing browser web sessions and access tokens, and
  closes the current listener immediately after the response is delivered.
- The desktop app opened locally on the host stays an operator tool, but its
  embedded/local panel feature must not expose the friend web panel while
  external mode is on. Show the state in `service status` and `/api/v1/operator/status`.
- Guarantee no regressions for friends hosting: with the flag off, the current
  web panel behaves as before. Include tests for both states.

## 7. Files and modules (planned)

- `src/api/` new: `mod.rs` (server/router), `auth.rs` (token parse/scopes),
  `operator.rs`, `customers.rs`, `servers.rs`, `files.rs`, `backups.rs`,
  `audit.rs`, `errors.rs`, `idempotency.rs`, `stream.rs`.
- `src/self_hosting.rs` new: external-mode config, tenant policy and feature
  flag check.
- `src/panel.rs` / `src/users.rs`: tenant field and roles; `src/audit.rs`:
  new actions and filters; `src/panel_service.rs`: quota checks and customer
  methods; `src/panel_web.rs`: external-mode guard and shared handler reuse;
  `src/bin/crafthost-panel.rs` / `src/service/`: start API listener only when
  external mode is on, panel listener only when off.
- Tests: new `src/api/tests.rs`, quota and tenant tests, external-mode route
  tests, audit tenant isolation tests, token scope matrix.

## 8. Tests

- Tenant isolation: customer A cannot list/read/start/backup/files/console/
  audit of customer B; malformed or guessed ids return 404/403, not data.
- Scope matrix: every endpoint × token scope × role (operator, customer
  owner, customer member, viewer/operator/admin server share). Refused cases
  must fail closed. Legacy `ck_` read keys stay read-only.
- Quotas: each limit boundary (under, equal, over), lower server override,
  create/start/upload/restore refusal with `quota_exceeded`, disk measurement,
  customer disable revoking access immediately.
- Audit: every mutation writes exactly one entry with right tenant/actor and no
  secret; filter/export do not leak across tenants; retention change audited.
- External mode: with flag on, panel port is not bound and every legacy HTML/
  cookie route returns disabled; `/api/v1` works; enabling/disabling clears
  web sessions and writes audit; with flag off all existing 83-site/panel
  tests still pass.
- API parity: a table mapping every desktop/panel action to an `/api/v1`
  route, with at least one integration test per group (servers, files,
  backups, schedules, content, nodes, customers).
- Idempotency and rate limiting: duplicate key returns same result; token
  revocation takes effect; failed auth attempts are rate limited and audited
  without secrets.
