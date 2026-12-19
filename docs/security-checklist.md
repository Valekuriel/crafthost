# Web panel security checklist

This checklist covers the local web panel (`crafthost-panel`) and the node
protocol. It is checked when authentication, accounts, API keys, file
operations or two-factor sign-in change.

- **Transport:** the panel listens on `127.0.0.1` only and uses TLS. HSTS is
  not required for loopback; the self-signed certificate is generated locally.
  Remote nodes accept only HTTPS with a matching pinned certificate fingerprint
  (`src/node/tls.rs`); release builds have no switch to disable pinning.
- **Passwords:** stored as Argon2id PHC strings. Password checks use the same
  verifier in the desktop app, CLI and web panel. Password changes require the
  current password (except the auto-created local owner before its first
  password). An owner/admin password reset sets a per-account forced-change
  flag: the Desktop app blocks the workspace with a change dialog and the web
  panel allows only `/api/session`, `/api/logout` and `/api/account` until the
  user chooses a new password. A normal own password change clears the flag.
- **Sessions:** random 256-bit tokens, stored only as SHA-256 hashes. Cookies
  are `HttpOnly`, `Secure`, `SameSite=Strict`, `Path=/`, and expire after
  12 hours. At most 16 sessions per account; oldest sessions are removed.
- **Session fixation:** sign-in and auto-login always create a new session
  token and CSRF token; any session cookie presented with the login request is
  revoked and rejected afterwards.
- **CSRF:** every state-changing route requires `X-CSRF-Token` matching the
  signed-in session. Requests with a missing or wrong token get `403`.
- **Brute force:** sign-in failures are limited per remote IP and per user
  name separately. After 5 failures the pair waits 30 seconds (`429` with
  `Retry-After`); each further failure after the wait doubles the delay
  (60s, 120s, ...) up to 15 minutes. A successful sign-in clears both keys.
  Two-factor codes use the same limiter. Feedback has a separate hourly limit.
  Unknown users, passwordless accounts, disabled accounts and wrong passwords
  return the same generic sign-in error.
- **Disabled accounts:** cannot sign in (Desktop, CLI or web), cannot use
  existing sessions, auto login tokens or API keys, and cannot act on running
  servers. Disabling clears Desktop, CLI and web sessions, auto-login tokens
  and pending two-factor setup while keeping servers and shares. The last
  enabled owner cannot disable itself.
- **Two-factor sign-in:** optional TOTP (SHA-1, six digits, 30 seconds, one
  step of clock skew). Secrets are stored in the panel document and never sent
  back after setup; setup shows a locally generated inline SVG QR code plus
  the secret and `otpauth://` URI as text. Confirming
  setup returns eight single-use recovery codes once; only their SHA-256 hashes
  are stored, and a successful recovery-code login consumes that hash. Enabling
  needs the password plus a valid code; turning it off needs the password plus
  a valid code and clears all recovery codes.
- **API keys:** read-only (`GET` only), random `ck_` tokens stored as SHA-256
  hashes. Shown once on creation; optional expiry is enforced on every request
  and expired keys are rejected. `POST` with a key gets `403`. Keys follow the
  account's role/shares, belong to one account, are limited to 20 per account
  and can be revoked at any time with immediate effect. Creating and revoking
  keys writes audit entries.
- **Permissions:** account administration and audit access need Owner or
  Admin. Server actions reuse the same permission checks as the desktop app.
  The last enabled owner cannot be disabled.
- **Path traversal:** every file and folder operation in the panel service,
  node RPC (`FileList`, `FileRead`, `FileWrite`, `FileDownload`, `FileUpload`,
  `CreateFolder`, `RenameEntry`, `DeleteFile`, `InstallFile`) and backup/provision
  path resolves against the canonical server folder, rejects absolute paths,
  drive letters, `..` and symlinks that point outside. Audit export uses fixed
  file names in the app data folder; no user path is accepted.
- **Size limits:** panel request body 2 MiB (sign-in 16 KiB), headers 16 KiB,
  target 4 KiB, at most 100 headers, 64 concurrent connections; editor text
  1 MiB and uploads 64 MiB (512 KiB chunks). Node HTTP body 4 MiB. Oversized
  requests, uploads and editor writes return `413` in the panel and the node;
  headers over the limit return `431` in the panel.
- **Response headers:** `Cache-Control: no-store`, `X-Content-Type-Options:
  nosniff`, `X-Frame-Options: DENY`, `Referrer-Policy: no-referrer` and a
  strict Content-Security-Policy (`default-src 'self'`, no inline script).
- **Secrets in logs and audit:** passwords, password hashes, TOTP secrets,
  session tokens, node tokens, raw API keys and plaintext recovery codes are
  never written to logs, error responses or the audit log. Audit details record only the action and target
  label. On Unix `node_token`, session files, `config.json` and `audit.jsonl`
  are written with mode `0600`.
- **Error messages:** sign-in failures for unknown users, wrong passwords,
  passwordless accounts and disabled accounts return the same generic message.
  Other routes return short English messages without stack traces or file
  contents.
- **Audit storage and retention:** the desktop and web audit views load the
  newest 500 entries and filter by user, action type and time range; their
  export contains exactly the filtered entries (CSV, JSON, and JSONL in the
  web panel). `audit.jsonl` keeps the complete history next to the panel
  document, including after legacy migration; an explicit retention setting
  (0 = keep all) is the only automatic pruning.
