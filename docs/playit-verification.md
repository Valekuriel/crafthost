# playit.gg verification status (0.5.1-beta.2 Beta)

This page records what was verified for the playit.gg invite relay and what
still needs a real external test. It does not claim a successful end-to-end
connection where none was observed.

## What the official sources say

- playit.gg lists **Minecraft Java** as a free tunnel type and **TCP / TCP+UDP**
  custom tunnels as Premium. Minecraft Java clients connect over TCP; UDP is
  needed for Bedrock/Geyser, Simple Voice Chat or a custom UDP service.
  Sources: <https://playit.gg/minecraft>, <https://playit.gg/pricing>,
  <https://playit.gg/support/use-geyser-with-playit>.
- Every playit agent still needs its **UDP channel to the playit relay** for
  tunnel traffic, including a TCP Minecraft Java tunnel. The relay tells the
  agent about a new client over the control channel, and the agent and relay
  exchange tunnel data over the UDP data channel.
- playit.gg's support page recommends disabling IPv6 on some networks because
  it can improve latency and reliability:
  <https://playit.gg/support/how-to-lower-ping>.
- The IPv6 fallback bug is tracked upstream in
  <https://github.com/playit-cloud/playit-agent/issues/194>.

## What was verified here

Test machine: Windows, Wi-Fi (192.168.178.131), IPv4 default route present,
only link-local and ULA IPv6 addresses, no global IPv6 default route.

Verified:

- The playit account API works: agent registration, tunnel creation, tunnel
  list and address lookup.
- The playit agent starts and reaches the control server over IPv4. The
  control channel answers UDP pings to `69.9.185.1:5525`.
- Crafthost sends `POST https://api.playit.gg/agents/routing/set` with
  `disable_ip6: true` before it starts the agent when the host has no global
  IPv6 route. A following `/agents/routing/get` showed `disable_ip6: true` and
  an empty IPv6 target list.
- A public TCP connection to the assigned `*.joinmc.link` address was accepted
  by the playit relay, then closed immediately. The agent log had no
  `New TCP Client` line and kept reporting the UDP data channel auth/session
  loop instead of establishing the data channel.

Not verified:

- No external client reached a Minecraft server through the tunnel on this
  machine. The UDP data channel between the agent and the playit relay did not
  establish here. The cause cannot be separated between the local network/router
  and the upstream agent/routing bug from this machine alone.
- No second host or second network was available for this run. WSL and
  container runtimes are not installed on this machine.

## How to finish the external check

Use a host with a working global IPv4 route and, if possible, a wired Ethernet
connection. A second PC on another network is ideal.

1. Check the router and Windows firewall: the host needs outbound UDP to the
   playit relay. Control uses UDP port `5525`; the data channel uses the UDP
   relay port returned by playit (commonly `5511` or `5512`). Do not block
   `69.9.185.1` / `69.9.185.2` or the IPv4 relay addresses from
   `/agents/routing/get`.
2. In the playit.gg account settings, check the account is verified and set
   IPv6 to IPv4 only as a comparison test. Crafthost already requests
   `disable_ip6` through the API.
3. Start Crafthost with a temporary data folder and a test Minecraft Java
   server. Enable **Invite friends without port forwarding**, link playit.gg
   through the claim dialog, start the server and wait for the public
   `*.joinmc.link` address.
4. From a different network, connect a Minecraft Java client to that address
   (or run a TCP status ping). Success needs a `New TCP Client` line in
   `%APPDATA%\Crafthost\playit\agent.log`, a local connection to port `25565`
   and a Minecraft status answer through the public address.
5. If the control channel works but the public address still closes at once,
   capture the agent log and report it upstream with the playit-agent issue
   above. Keep `disable_ip6=true` in the report.

Until this external check passes, treat playit.gg remote reachability on this
Wi-Fi network as unconfirmed. This is an open point for the 0.5.1-beta.2 Beta release
and must not be described as a working end-to-end tunnel in release notes or
announcements. The local app flow (claim link, agent start, tunnel creation and
address display) is covered by tests.
