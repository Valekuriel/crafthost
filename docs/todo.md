# Open TODO and FIXME items

Checked the Rust sources for 0.4.2: no `TODO` or `FIXME` markers are open.
Real work that cannot be finished in a small cleanup goes here with the file
and the reason.

## Done

- [x] `systemd-analyze verify` on real Linux. Covered by the `systemd-units`
  job in `.github/workflows/linux.yml` and
  `packaging/systemd/verify-units.sh`. Both templates are verified, missing
  `User=`/`Group=` accounts fail the check, and only the expected
  missing-binary lines for `/usr/local/bin/crafthost` and
  `/usr/local/bin/crafthost-panel` are filtered. Documented in
  `docs/linux-operations.md`.
- [x] Client-side modpacks and shaders are clearly marked in the Modrinth
  browser. Selecting one shows that it is not installed on this server and
  that every player must install it in their own client. Modpacks with a
  server part are recognized separately. Server-side modpack extraction
  (downloading and unpacking a whole `.mrpack` server pack) is still not
  available; the browser only installs single files.
