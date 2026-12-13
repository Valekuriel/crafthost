Crafthost 0.3.1 by Valekuriel

This is a mandatory update. It fixes the Windows command line and adds the Server Assistant.

CLI and PATH fix
- The installed app now keeps a stable `crafthost.exe` next to the versioned release file, so Windows can find the `crafthost` command again.
- The app writes the user PATH without duplicates, without cutting it at 1024 characters and without removing other entries. It also removes the old build folder that earlier versions left behind.
- App settings reads the registry and runs `crafthost --version` through a fresh shell. It shows the result in English and offers Fix PATH when the check fails.
- Open CLI starts PowerShell or cmd with the app folder first on PATH, so the command works even before a new window sees the global change.

New: Server Assistant
- Quick setup creates a Paper server with the recommended values in one click.
- Guided setup walks through nine short steps: purpose, software, name and folder, port, memory, world, access, Pro Mode and review.
- Every step has a working default. The assistant recommends Paper for a normal server, a free port, memory for this machine and player count, and the Java version.
- Folder, name, port and memory checks run while typing. Java can be downloaded inside the flow with visible progress.
- The review page lists every choice with an Edit link. Create opens the server settings, ready to start.

Screenshots
- Quick and guided entry: https://crafthost-ra09ml.freebuff.site/wizard-start.png
- Review page: https://crafthost-ra09ml.freebuff.site/wizard-review.png

All texts are English. Publisher: Valekuriel.
