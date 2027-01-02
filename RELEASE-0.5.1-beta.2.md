# Crafthost 0.5.1-beta.2

Crafthost 0.5.1-beta.2 ist die zweite Beta-Vorabversion für Windows, Linux und Android. Die App zeigt Version 0.5.1-beta.2 und der Android-versionCode ist 500102. Stable bleibt auf 0.5.0.

## 0.5.1 (Beta 2)

- **Discord-Bot als Inhaltspaket:** Der Discord-Bot kommt als optionales `data/discord_bot.json` im signierten Inhaltspaket. Die App liest Befehle und Funktionen aus dem Paket und fällt ohne Manifest auf die eingebaute Liste zurück. Ein Paket mit Token-Feldern (`token`, `bot_token`, `discord_token`) wird abgelehnt; Bot-Tokens gehören nicht ins Paket, in die Konfiguration oder in Logs.
- **Einladungslink mit `application_id`:** Das Manifest kann eine optionale `application_id` enthalten. Mit gültiger 1–25-stelliger ID zeigt die App einen Einladen-Knopf für `https://discord.com/oauth2/authorize?client_id=…&scope=bot%20applications.commands&permissions=2048`; ohne ID bleibt der Knopf aus und die App erklärt, warum.
- **Token-Speicher je Plattform:** Windows speichert den Discord-Token DPAPI-geschützt, Linux in einer 0600-Datei nur für den Besitzer, Android mit AES-GCM über den Android Keystore. Die Oberfläche zeigt nur einen maskierten Hinweis; Ersetzen und Entfernen sind möglich. Auf gepaarte Nodes wird der Token nur bei Auswahl übertragen und dort im Plattform-Speicher abgelegt.
- **Pinggy nur noch Android:** Pinggy ist der Android-Tunnel mit eingebettetem SSH-Client; Windows und Linux bieten Pinggy nicht mehr an.
- **playit.gg als Desktop-Standard:** Windows und Linux nutzen playit.gg als Standard-Tunnel; ältere Pinggy-Einstellungen werden beim Laden migriert.
- **Claim-Link:** Die App zeigt den playit.gg-Claim-Link (`https://playit.gg/claim/<code>`), öffnet ihn im Browser, pollt den Setup-Status, tauscht die Freigabe gegen den Agent-Schlüssel und kopiert den Link auf Wunsch.
- **IPv4-Routing-Fix:** Hat der Rechner keine globale IPv6-Route, setzt Crafthost vor dem Agent-Start `POST /agents/routing/set` mit `disable_ip6: true`, damit der Agent die IPv4-Route nutzt.
- **Inhaltspakete für alle Kanäle:** Die App lädt und prüft Inhaltspakete je Update-Kanal (Stable, Beta und Dev); die Website stellt Standardpakete für Beta und Dev bereit, Stable-Pakete können im Admin hochgeladen und aktiviert werden.

Offene Punkte (Stand dieser Vorbereitung, nicht als getestet behandeln):
- Ein echter Discord-Server mit echtem Bot-Token, echten Slash-Befehlen und echten Rate-Limits ist nicht getestet; Gateway und REST-API liefen nur gegen lokale Fake-Server mit Fake-Token.
- Das veröffentlichte Inhaltspaket hat noch keine echte `application_id`; bis dahin bleibt der Einladen-Knopf aus.
- playit.gg ist nicht end-to-end geprüft: Die UDP-Datenstrecke zwischen Agent und Relay kam auf dem Test-Rechner nicht zustande; ein externer Client hat noch keinen Minecraft-Server durch den Tunnel erreicht (Details: `docs/playit-verification.md`).
- Linux nutzt weiterhin die 0600-Datei; der Wechsel auf den freedesktop Secret Service ist offen.

Version bleibt in der Beta, bis 0.5.1 als Stable erscheint.
