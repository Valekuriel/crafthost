Crafthost 0.3.8 by Valekuriel

This is a mandatory update. It moves Crafthost to the new site address:
https://crafthost.freebuff.site

What changed
- The update feed, the anonymous heartbeat and the feedback form now use the
  new site address.
- The old site address redirects to the new site, including
  `/updates.json`, so older installs still find the update.
- No other app feature changed in this release.

Checks and limits
- `cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings`,
  `cargo test --lib`, `cargo test --test ui`, `cargo test --test cli` and
  `cargo test --test packaging` are green on Windows, and the Linux workflow
  builds and tests the three Linux packages.
- All tests use loopback only. The tests cannot prove that the public site
  serves the new feed or that the old address redirects; those two checks were
  run live against both addresses.

Unchanged rules
- Version 0.3.8 follows 0.3.7 by one patch step. No new dependency was added.
- Crafthost still listens on loopback only and never starts the web panel on its
  own.

Publisher: Valekuriel. All texts are English.
