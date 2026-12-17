# Web panel security checklist

This checklist covers the local web panel (`crafthost-panel`). It is checked
when authentication, accounts, API keys or two-factor sign-in change.

- **Transport:** the panel listens on `127.0.0.1` only and uses TLS. HSTS is
  not required for loopback; the self-signed certificate is generated locally.
- **Passwords:** stored as Argon2id PHC strings. Password checks use the same
  verifier in the desktop app, CLI and web panel. Password changes require the
  current password (except the auto-created local owner before its first
  password).
- **Sessions:** random 256-bit tokens, stored only as SHA-256 hashes. Cookies
  are `HttpOnly`, `Secure`, `SameSite=Strict`, `Path=/`, and expire after
  12 hours. At most 16 sessions per account; oldest sessions are removed.
- **Session fixation:** sign-in always creates a new token and CSRF token; an
  existing session cookie is not reused.
- **CSRF:** every state-changing route requires `X-CSRF-Token` matching the
  signed-in session. Requests with a missing or wrong token get `403`.
- **Brute force:** sign-in failures are limited per remote IP and user name
  (5 failures per 5 minutes, then `429` with `Retry-After`). Two-factor codes
  use the same limiter. Feedback has a separate hourly limit.
- **Disabled accounts:** cannot sign in, cannot use existing sessions, auto
  login tokens or API keys. Disabling ends sessions, removes pending desktop
  sign-in links and removes pending two-factor setup.
- **Two-factor sign-in:** optional TOTP (SHA-1, six digits, 30 seconds, one
  step of clock skew). Secrets are stored in the panel document and never sent
  back after setup. Enabling needs the password plus a valid code; turning it
  off needs the password plus a valid code.
- **API keys:** read-only (`GET` only), random `ck_` tokens stored as SHA-256
  hashes. Shown once on creation. `POST` with a key gets `403`. Keys belong to
  one account, are limited to 20 per account and can be revoked at any time.
- **Permissions:** account administration and audit access need Owner or
  Admin. Server actions reuse the same permission checks as the desktop app.
  The last enabled owner cannot be disabled.
- **Path traversal:** file routes resolve paths under the server folder and
  reject absolute paths, `..`, drive letters and symlink escapes. Audit export
  uses fixed file names in the app data folder; no user path is accepted.
- **Size limits:** request body 2 MiB (sign-in 16 KiB), headers 16 KiB, target
  4 KiB, at most 100 headers, 64 concurrent connections.
- **Response headers:** `Cache-Control: no-store`, `X-Content-Type-Options:
  nosniff`, `X-Frame-Options: DENY`, `Referrer-Policy: no-referrer` and a
  strict Content-Security-Policy (`default-src 'self'`, no inline script).
- **Secrets in logs and audit:** passwords, TOTP secrets, session tokens and
  raw API keys are never written to the audit log. Audit details record only
  the action and target label.
- **Error messages:** sign-in failures for unknown users, wrong passwords and
  disabled accounts return the same generic message. Other routes return
  short English messages without stack traces or file contents.
