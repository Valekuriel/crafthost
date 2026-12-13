Crafthost 0.3.4 by Valekuriel

This is a normal feature update, not a mandatory one.

Dashboard
- New Dashboard tab. It shows one row for every server, apart from the live
  console.
- Each row shows the current CPU use in percent, the current RAM use in MB and
  as a percent of the server's own memory limit, and the server folder size in
  MB and GB.
- Next to each current value is the peak since the app started, with the local
  time it happened. Peaks stay in memory and are not written to disk.
- A stopped server shows dashes for CPU and RAM. Its folder size stays visible.
  The list does not move when one server stops.
- Sampling runs on background workers at most once a second. CPU and RAM have a
  three-second limit, and the folder size is measured at most every 30 seconds.
  A sample that misses its limit shows `n/a`; the app never waits on a server or
  a huge folder.

Mods & Plugins
- Installed lists every category at once: mods, plugins, data packs and
  resource packs. Each row names the real folder the file landed in.
- Browsing starts on the server's own content type (Plugins for Paper and
  Spigot, Mods for Fabric and Forge, Data Packs for Vanilla). No category choice
  is needed before the installed list appears.

Runtime line
- The top-bar runtime count showed every runtime folder. One server with its
  own Java copy and a shared download cache could look like three runtimes.
- It now counts the runtime build each server really uses once. Different builds
  are still counted separately.

Network access
- The built-in resource-pack host now binds `127.0.0.1` by default. Starting
  Crafthost, starting a server and running the tests do not make Windows
  Firewall ask for network access for Crafthost.
- Serving a required pack to other players is a checkbox in the serve panel,
  with the firewall warning beside it. Turning it on is the only action that can
  make Windows show a prompt for Crafthost, and it happens after that click.
- The earlier prompt with a helper name is gone too: port checks read the
  Windows TCP table instead of starting a temporary program.

Gates
- `cargo test`, `cargo clippy --all-targets -- -D warnings`,
  `cargo fmt --all --check` and the Linux workflow are green.

Publisher: Valekuriel. All texts are English.
