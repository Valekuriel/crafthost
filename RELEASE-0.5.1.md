# Crafthost 0.5.1

Crafthost 0.5.1 ist ein normales Update für Windows, Linux und Android. Die App zeigt Version 0.5.1 und der Android-versionCode ist 500190.

## Neue Server-Arten

- **SpongeVanilla:** Download über die offizielle Sponge-API, Java-Pflicht passend zur Minecraft-Version, EULA und `server.properties` wie bei den Java-Servern, Plugins in `plugins/`, Konsole, Log `logs/latest.log`, Start, Stopp und Neustart.
- **Pumpkin:** Eigene native Server-Binary ohne Java. Crafthost legt `pumpkin.toml` an, startet die Binary direkt, erkennt `Server is now running`, beendet sie sauber über `stop` in der Konsole und liest `logs/latest.log`. Plugins nutzen das `.wasm`-Format.

## 0.5.1

- **Discord-Webhooks:** Neue Alerts (Abstürze, Neustarts, fehlgeschlagene Aufgaben, Node-Änderungen, Server-Updates, hohe RAM- oder Disk-Nutzung) werden an den gespeicherten Discord-Webhook geschickt, solange Crafthost oder das Webpanel offen ist. Die Benachrichtigungskarte und das Webpanel haben „Save webhook“ und „Send test message“ mit klarer Fehlermeldung für ungültige URLs; Erwähnungen sind deaktiviert, fehlgeschlagene Sendungen landen im App-Log.
- **Ressourcen-Warnungen:** Die Desktop-App und das Webpanel melden in der App und per Discord-Webhook, wenn ein Server 85 % seines RAM- oder Disk-Limits erreicht, einmal pro Tag und Server.
- **Spieler-Spitzenwerte:** Bibliothekskarte, Spieler-Tab und Dashboard zeigen, wann die meisten Spieler online waren, mit Anzahl und lokalem Wochentag, Datum und Uhrzeit; auch lokale Server speichern ihre Spitzenwerte.
- **Größere Android-Updates:** Android-In-App-Updates akzeptieren APKs bis 160 MiB, Desktop-Pakete bleiben bei 64 MiB. Der Update-Dialog zeigt APK-Größe und Android-Limit; ein zu großes APK verweist auf die manuelle Installation von der Website.
- **Linux-Schlüsselbund:** Discord-Bot-Token und playit.gg-Secret nutzen unter Linux den freedesktop Secret Service (GNOME Keyring, KWallet). Ohne Schlüsselbund fällt Crafthost auf eine 0600-Datei zurück und zeigt einmal einen Hinweis.
- **Mod-Berechtigungsprüfung:** Vor dem Start liest das Webpanel die `fabric.mod.json` der aktivierten Mod-JARs und meldet reine Client-Mods (`environment: client`) unter „Start warnings“ mit dem Hinweis, sie aus `mods/` zu entfernen.
- **Discord-Bot-Einrichtung:** Die Discord-Bot-Karte hat ein sichtbares Token-Feld, ein Application-ID-Feld mit „Save application ID“ und eine Schritt-für-Schritt-Anleitung; Einladungslink, `/status`, Webhook-Test und Fehlermeldungen sind klarer. Die englische Guides-Seite enthält dieselbe Anleitung.

## Offene Punkte

- Der Linux-Schlüsselbund (Secret Service) und das AppImage sind in dieser Runde nicht auf einem echten Linux-System live getestet worden.
- Die Mod-Berechtigungsprüfung liest den lokalen Serverordner und ist für Remote-Nodes nicht separat geprüft.
- playit.gg ist nicht end-to-end mit einem externen Minecraft-Client geprüft; die UDP-Datenstrecke kam im Testnetz nicht zustande (siehe `docs/playit-verification.md`).
- Echte Discord-Rate-Limits und ein vollständiger Android-Emulator-Durchlauf mit der 0.5.1-Stable-APK stehen noch aus.
