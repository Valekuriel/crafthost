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
