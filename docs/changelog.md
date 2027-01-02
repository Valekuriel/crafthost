# Changelog

Release notes for Crafthost 0.5.1, followed by earlier releases.
Publisher: Valekuriel.

## 0.5.1

- **New server types:** SpongeVanilla downloads the official runnable server JAR from the Sponge API, requires Java for its Minecraft version, uses the EULA, `server.properties`, `plugins/` and `logs/latest.log`, and works with the normal console, start, stop and restart path. Pumpkin runs as its own native server binary without Java; Crafthost generates `pumpkin.toml`, launches the binary directly, detects `Server is now running`, stops it through console input and reads `logs/latest.log`. Its plugins use the `.wasm` format instead of Bukkit/Sponge JAR plugins.
- **Discord webhooks:** New alerts are posted to the saved Discord webhook while Crafthost or the web panel is open. The notifications card and web panel have Save webhook and Send test message with clear invalid-URL errors; mentions are disabled and failed sends go to the app log. E-mail remains a prepared switch.
- **Resource alerts:** The desktop app and web panel record in-app and Discord notifications when RAM or disk use reaches 85% of a server limit, once per day per server.
- **Player peaks:** Library server cards, the Players tab and the Dashboard show the count and local weekday, date and time of the highest player number. Local servers record peaks too. The signed `player_peaks_history` flag is promoted to stable for 0.5.1.
- **Larger Android updates:** Android in-app updates accept APKs up to 160 MiB, desktop packages keep 64 MiB. The update dialog shows APK size and Android limit; oversized APKs point to a manual install from the site.
- **Linux keyring:** The Discord bot token and playit.gg secret use the freedesktop Secret Service keyring, with an owner-only 0600 fallback and a one-time notice.
- **Mod permission check:** Before start, the web panel reads `fabric.mod.json` from enabled mod jars and lists client-only mods under Start warnings with a hint to remove them.
- **Discord bot setup guide:** Token field, Application ID with Save application ID, invite link, `/status`, webhook test and clearer errors; the English Guides page and the content package carry the same guide and real Application ID.

Live check on 2 January 2027: Pumpkin 0.3.1+26.4.1-26.70 and SpongeVanilla 1.21.10-17.0.1 were created, started, logged and stopped through the CLI on Windows; the Pumpkin binary was also tested directly. The real Discord Test bot connected, registered commands and answered `/status`, `/address` and an unknown server; a real webhook posted a test message and was deleted. Open points (not tested live in this round): Linux Secret Service keyring and AppImage, mod permission check on remote nodes, playit.gg external reachability, real Discord rate limits, and a full Android emulator run with the 0.5.1 APK.

## 0.5.1-beta.2 (Beta)

- **Player peaks at the player numbers:** The library server card, the Players tab and the Dashboard PLAYERS value now show when the most players were online, with the count and the local weekday, date and time (for example `5 / Sa 27.12. 20:14`). Local servers record their peaks too, not only remote nodes. The all-time high keeps its timestamp in `player-peaks.json` across restarts, and later lower readings never replace it. The feature stays behind the signed Beta feature flag `player_peaks_history`.
- **Android in-app updates for larger APKs:** The Android APK download limit is now 160 MiB instead of the shared 64 MiB, while desktop packages keep the 64 MiB limit. The update dialog shows the APK size and the Android limit before the download, and an oversized APK points to a manual install from the Crafthost site without blocking desktop updates. The older beta APK is 64.7 MB and had been rejected by the release 0.5.0 update check with `the limit is 64.0 MB`. The new limit applies to builds from 0.5.1-beta.2 on; the already released 0.5.0 APK still carries the old limit.
- **Linux keyring for saved passwords:** On Linux the Discord bot token and the playit.gg account secret now use the freedesktop Secret Service keyring (for example GNOME Keyring or KWallet) instead of an owner-only 0600 file. When no Secret Service is available, Crafthost falls back to the 0600 file and shows the user one clear notice about the fallback; a later start does not repeat it. An existing fallback file moves into the keyring automatically once the service is available. Windows DPAPI and the Android Keystore vault are unchanged.
- **Discord webhooks:** When a Discord webhook is switched on in notifications, new alerts (server crashes, restarts, failed tasks, node changes, server updates and high RAM or disk use) are posted to that webhook while Crafthost or the web panel is open. The webhook field is always visible while setting it up, and the notifications card and web panel have a Save webhook button and a Send test message button with a clear error for an invalid URL. Mentions are disabled so server or task names cannot ping a channel, and failed sends are written to the app log without stopping the in-app notification. E-mail remains a prepared switch and is not sent yet.
- **Resource alerts:** The desktop app and the web panel record an in-app and Discord notification when a server reaches 85% of its RAM limit or its disk limit, once per day per server. The notification card and web panel list resource warnings with the other alerts.
- **Mod permission check:** Before a server starts, the web panel reads the `fabric.mod.json` metadata of the enabled mod jars in `mods/` and flags client-only mods (`environment: client`) under Start warnings with a clear message to remove them. Server mods, jars without Fabric metadata, broken jars and disabled files are skipped; the check reads the local server folder and never blocks a start.
- **Discord bot setup guide:** The Discord bot card in Settings now has a visible Discord bot token label, an Application ID field with Save application ID and a full step-by-step setup guide (Developer Portal, token, Application ID, intents, invite link, `/status`, webhook test, common errors). The invite button uses the saved Application ID and falls back to the content package ID. Gateway and HTTP errors now name 401 Unauthorized, the GUILDS intent and the intents to turn off. The English Guides page has the same guide, and the site content manifest carries the real Application ID of the Discord Developer Portal app Crafthost Test.

Live check on 2 January 2027: the real Crafthost Test bot connected (Gateway status `Online as Crafthost Test`), registered the four slash commands and posted a test message in a real Discord server. Also live in the channel: `/status` answered `Test server: Offline`, `/address` answered `Test server: no public invite address is active. Turn on the invite tunnel in Crafthost.`, and `/status server:NichtVorhanden` answered `No server named "NichtVorhanden" was found in Crafthost.` A test webhook created in the channel posted `Test - Crafthost test notification` with the Crafthost test message and was deleted again. Open points (not tested): real rate limits and playit.gg remote reachability end to end. The real `application_id` is in the deployed site content package. See the 0.5.1-beta.2 notes and `docs/`.

## 0.5.1-beta.2 (Beta) – earlier beta 2 build

- **Discord bot as a content package:** The Discord bot ships as an optional `data/discord_bot.json` manifest in the signed content package. The app reads commands and features from the verified package and falls back to the built-in list when the package has no manifest. Packages with token fields (`token`, `bot_token`, `discord_token`) are rejected; bot tokens never go into the package, `config.json` or logs.
- **Invite link with `application_id`:** The manifest can carry an optional `application_id`. With a valid 1–25 digit id the app shows an Invite button for `https://discord.com/oauth2/authorize?client_id=…&scope=bot%20applications.commands&permissions=2048`. Without an id the button is hidden and the card explains why.
- **Token storage per platform:** Windows stores the Discord token with DPAPI for the current user, Linux in an owner-only 0600 file, and Android encrypts it with AES-GCM using a key from the Android Keystore. The UI only shows a masked hint and can replace or remove the token. A paired node receives the token only when selected and stores it in that node's platform secret store.
- **Pinggy only on Android:** Pinggy is the Android tunnel with the embedded SSH client; Windows and Linux no longer offer it.
- **playit.gg as the desktop default:** Windows and Linux use playit.gg as the default tunnel; older Pinggy settings are migrated when the config loads.
- **Claim link:** The app shows the playit.gg claim link (`https://playit.gg/claim/<code>`), opens it in the browser, polls the setup status, exchanges the approval for the agent secret and offers a Copy claim link button.
- **IPv4 routing fix:** When the host has no global IPv6 route, Crafthost sends `POST /agents/routing/set` with `disable_ip6: true` before the agent starts so the agent uses the IPv4 route.
- **Content packages for all channels:** The app loads and verifies content packages per update channel (Stable, Beta and Dev). The website seeds default packages for Beta and Dev; a Stable package can be uploaded and activated in the admin panel.

Open points (not tested, do not treat as shipped promises):

- A real Discord server with a real bot token, real slash commands and real rate limits has not been tested; the Gateway and REST API ran only against local fake servers with a fake token.
- The published content package has no real `application_id` yet, so the Invite button stays hidden until the manifest carries the real bot id.
- playit.gg is not verified end-to-end: the UDP data channel between the agent and the relay did not establish on the test machine, and no external Minecraft client has reached a server through the tunnel yet. See `docs/playit-verification.md`.
- Linux still uses the 0600 file; switching to the freedesktop Secret Service is open.

## 0.5.1-beta.1 (Beta)

- **Player-Spitzen mit Datum und Uhrzeit:** Das Dashboard und der Verlauf speichern jetzt echte Spieler-Spitzen pro Zeitfenster. Für jeden Server gibt es einen Allzeit-Rekord mit Zeitstempel, 15-Minuten-Fenster für die letzten 24 Stunden und Tagesfenster für die letzten 30 Tage. Spätere niedrigere Messwerte überschreiben eine Spitze nicht mehr; angezeigt werden Spitzenwert plus lokaler Wochentag, Datum und Uhrzeit, zum Beispiel `12 / Sa 27.12. 20:14`. Alte `player-peaks.json`-Dateien werden beim Laden migriert. Die Datei bleibt begrenzt, weil ältere Fenster zusammengefasst und nach 30 Tagen entfernt werden. Die Funktion bleibt hinter dem signierten Flag `player_peaks_history`.
- **Dashboard-Zeitstempel:** Die Dashboard-Spitzen zeigen jetzt Datum und Uhrzeit statt nur der Uhrzeit, damit der Zeitpunkt einer Spitze eindeutig ist.
- **Feature-Flags:** Signierte Feature-Flags vom Crafthost-Server schalten Beta-Funktionen frei; ohne gültige Signatur bleiben sie aus, und eine gültige Antwort wird für den Offline-Betrieb zwischengespeichert.
- **Inhaltspakete mit ES256:** Inhalte wie Themes, Anleitungen, Übersetzungen, Loader-Listen und Flag-Definitionen kommen als signiertes Inhaltspaket mit ES256-Signatur. Das Admin-Panel kann Pakete hochladen, prüfen und pro Kanal aktivieren.
- **Pinggy-Tunnel:** Pinggy läuft auf Windows, Linux und Android über einen eingebetteten SSH-Client ohne System-`ssh` und ohne Konto. Android bietet nur Pinggy an; die öffentliche Adresse beantwortet einen echten Minecraft-Status-Ping.
- **Play-Protect-Doku:** `docs/android-play-protect.md` erklärt die Play-Protect-Warnung wegen targetSdk 28, den Ablauf über den Dateimanager mit „More details“ und „Install anyway“ sowie die Grenzen auf Emulatoren.
- **Website-Roadmap:** `/roadmap/` trennt jetzt klar zwischen „Here now“ für das aktuelle Release und „Coming next“ für geplante Arbeit. Beide kommen aus `/api/roadmap`; nichts ist erfunden.


## 0.5.0

- **Feinschliff für Handy und klare Kanten:** Auf schmalen Handy-Bildschirmen stehen die Aktionsknöpfe in der installierten Mods-Liste direkt unter dem Eintrag statt weit darunter, und der Test-join-Tab stapelt seine beiden Karten einspaltig, damit Adresse, Client-Auswahl und Knöpfe nicht seitlich abgeschnitten werden. Der MOTD-/Icon-Editor der Servereinstellungen wechselt auf dem Handy ebenfalls auf eine Spalte. Beim Umbenennen erscheint das neue Namensfeld auf dem Handy oben im Tab und bleibt über der Tastatur sichtbar; war die installierte Liste vorher nach unten gescrollt, springt sie beim Öffnen des Panels wieder zum oberen Rand, damit das Feld nicht abgeschnitten wird. Die Aktionsknöpfe der installierten Mods-Liste (Disable/Enable, Update, Delete, Confirm delete, Cancel, Rename) haben auf dem Handy größere Touch-Flächen. Headless auf dem Android-Emulator mit Fingertouch geprüft: Mrpack-Import mit vier Mods und Override, Dateien per `run-as` bestätigt, Mods einzeln deaktiviert und wieder aktiviert, auf einen langen Namen umbenannt und mit Bestätigung entfernt, Server bis `Done` gestartet und gestoppt; das Umbenennen mit offener Tastatur, Listen-Scrollen und das Schließen von Dialogen und Fehlerbannern lief ebenfalls per Touch. Sehr lange Mod- und Servernamen werden in Suche, installierter Liste, Dashboard und Test-join-Kopfzeile gekürzt statt über den Rand zu laufen (der volle Name erscheint beim Darüberfahren); ein fehlgeschlagener Mod-Detailabruf zeigt jetzt „Retry details“, und ein abgebrochener Java-Download meldet klar, dass keine Runtime zurückblieb und „Retry download“ neu startet.
- **Ein-Klick-Einrichtung für Mod-Loader:** Beim Anlegen eines Servers und im Dialog „Switch server software“ in den Servereinstellungen stehen Vanilla, Paper, Fabric, Quilt, Forge und NeoForge zur Wahl. Die passenden Loader-Builds kommen aus den offiziellen Quellen (Fabric Meta, Quilt Meta, Forge-Maven, NeoForge-Maven), Paper-Builds aus Fill; wo eine Quelle keine gepflegte Versionsliste hat, wird die neueste stabile Build aus den offiziellen Metadaten gewählt. Der Wechsel-Dialog bietet nur Minecraft-Versionen an, für die die gewählte Software offiziell Builds veröffentlicht.
- **Java automatisch mitinstallieren:** Fehlt beim Anlegen oder Wechseln eines Quilt-, Forge- oder NeoForge-Servers die passende Java-Runtime, lädt Crafthost sie einmal in den gemeinsamen Cache und führt den Installer danach automatisch aus; ein Klick reicht. Legacy-Forge und alte BuildTools bekommen genau Java 8, moderne Loader die benötigte Version oder neuer. Startdatei, Launcher-JAR und Startargumente werden automatisch gesetzt, ohne manuelles Kopieren von JARs.
- **Klarere Fehler mit nächstem Schritt:** Fehlende Loader-Builds nennen eine Alternative oder eine andere Minecraft-Version; Netzwerkfehler, kaputte Downloads und fehlgeschlagene Installer sagen, dass Verbindung/Firewall und Speicherplatz zu prüfen sind und ein neuer Versuch hilft. Der Wechsel-Dialog zeigt einen Ladefehler der Versionsliste mit „Retry“, und Java-zu-alt/zu-neu wird über die exakte Java-8-Regel für Legacy-Forge/BuildTools abgefangen.
- **Mods und Plugins direkt in der App:** Die Modrinth-Suche filtert weiter nach Server-Software, Loader und Minecraft-Version und lädt Dateien nach `mods/` bzw. `plugins/`. Die installierte Liste erkennt vorhandene Builds, zeigt „Update available“ und bietet jetzt einen direkten „Update“-Knopf mit erneutem Backup und Hash-geschütztem Austausch; im Webpanel steht derselbe Update-Knopf in der installierten Liste. Entfernen bleibt mit Bestätigung möglich. Ist die Modrinth-API nicht erreichbar, erscheint eine kuratierte integrierte Liste passend zu Software, Loader und Suchtext mit klarem Hinweis und „Retry Modrinth“-Knopf, statt einer leeren Fehlerseite; auf schmalen Handy-Bildschirmen bricht der Hinweis um und „Retry Modrinth“ steht darunter statt rechts abgeschnitten zu werden.
- **Modpack-Import:** Im Dialog „New Minecraft server“ liest „Import modpack (.mrpack)“ eine Modrinth-Packdatei, erkennt Loader (Fabric, Quilt, Forge, NeoForge oder Vanilla), Minecraft-Version, Loader-Build und die Zahl der Server-/Client-Dateien und füllt Server-Software, Version und Name passend vor. „Create server“ richtet den Loader ein und installiert danach die Pack-Dateien in den Serverordner: Mods/Plugins werden heruntergeladen und per SHA-1 geprüft, `overrides/` und `server-overrides/` angewendet, Client-only-Dateien übersprungen. Vor dem ersten Schreiben entsteht ein Sicherheitsbackup; vorhandene Mod- oder Plugin-Dateien mit gleichem Namen werden vorher aufgelistet und stoppen den Import ohne Änderung. Fehlende, widersprüchliche oder unbekannte Loader-Angaben nennen den Grund. Ein falsch gewählter Import lässt sich im Dialog mit „Remove modpack import“ wieder entfernen, ohne den Dialog zu schließen.
- **Mods/Plugins auf Remote-Nodes:** Der Tab „Mods & Plugins“ eines Servers auf einem anderen Node durchsucht Modrinth und listet die installierten Mods und Plugins auf Windows, Linux und Android direkt in der App. Installieren, Aktualisieren, Deaktivieren/Aktivieren, Umbenennen und Entfernen laufen über den Node, solange er erreichbar ist; die App legt dabei keine Serverdateien auf dem lokalen Rechner an. Im Desktop bleibt der Knopf zum Webpanel (`/?server=<id>&tab=mods`) zusätzlich sichtbar. Ein Headless-UI-Test prüft Liste, Deaktivieren, Umbenennen und Entfernen über einen Test-Node.
- **Direktes Umbenennen in der Mods-Liste:** Jeder Eintrag in der installierten Liste der Mods und Plugins hat jetzt einen eigenen „Rename“-Knopf, auch auf Remote-Nodes. Der Knopf öffnet ein Eingabefeld mit dem aktuellen Dateinamen und den Schaltflächen „Confirm rename“ und „Cancel rename“; Enter bestätigt, Escape bricht ab, und ungültige Namen (leer, Pfadbestandteile, kein `.jar`) oder ein bereits vorhandener Name zeigen eine klare Meldung direkt im Eintrag. Nach dem Bestätigen wird die Datei im Serverordner umbenannt, der Installations- Eintrag samt Dateiname aktualisiert und der Vorgang im Audit-Log festgehalten; bei deaktivierten Mods bleibt die Endung `.disabled` erhalten, und die Liste zeigt sofort den neuen Namen. Auf Windows, Linux und Android getestet, lokal und über einen Remote-Node.
- **Android-Pfade für Mods/Plugins und Downloads:** Mods und Plugins landen auch auf Android im richtigen Unterordner des App-eigenen Serverordners (`mods/` bzw. `plugins/`), Scannen, Deaktivieren, Entfernen, Backup und Update nutzen denselben sicheren Pfad wie am Desktop. Downloads von Mods/Plugins und Modpacks schreiben in den App-Temp-Ordner statt in ein nicht beschreibbares `/tmp`; der Android-Dateiauswähler akzeptiert `.mrpack`-Dateien unabhängig vom gemeldeten MIME-Typ und legt die ausgewählte Datei im App-Ordner `picks/` ab. Mod-Downloads, Modpack-Downloads und das Mrpack-Staging nutzen auf Android den App-Temp-Ordner `tmp/` statt `/tmp`. „Open on Modrinth“ und die Playit-Links öffnen auf Android den Systembrowser statt eines Desktop-Aufrufs. „Open folder“-Knöpfe (Server-Kopf, Einstellungen, Backups) erscheinen auf Android nicht mehr, weil der App-Ordner für keinen Dateimanager erreichbar ist; die App verweist dort auf den Files-Tab, und `reveal_dir` ruft auf Android kein `xdg-open` mehr auf. Headless auf dem Android-Emulator geprüft: der Dateiauswähler nahm ein `.mrpack` an und zeigte die Vorschau, „Create server“ legte den Fabric-Server an, installierte Java 25, die Pack-Mods und startete den Server bis „Online“; die Mods/Plugins-Liste zeigte die Modrinth-Suche und alle fünf installierten Pack-Mods aus `mods/`, und „Open on Modrinth“ öffnete die Projektseite im Systembrowser. Forge- und NeoForge-Installer bekommen jetzt einen eigenen `-Djava.io.tmpdir` im Staging-Ordner, weil Android kein beschreibbares `/tmp` hat; der NeoForge-Installer scheiterte dort vorher mit `AccessDeniedException: /tmp/...`. Ebenso auf dem Emulator: Quilt 26.4.1 mit dem offiziellen Installer und der geteilten Java-25-Runtime angelegt und bis „Online“ gestartet, Lithium per Modrinth nach `mods/` und LuckPerms nach `plugins/` (Paper 26.3) installiert, jeweils in der installierten Liste sichtbar, und LuckPerms deaktiviert (Datei `.disabled`, „not loaded“) und wieder aktiviert; NeoForge 26.4 (Build 26.4.1-beta) und Forge 26.4.1 (Build 68.0.2) mit dem offiziellen Installer angelegt, bis „Done“ gestartet und sauber gestoppt (ein harmloser Netty-kqueue-Hinweis erscheint im Startlog). Im Offline-Modus zeigte der Mods/Plugins-Tab die kuratierte Liste mit umgebrochenem Hinweis und sichtbarem „Retry Modrinth“-Knopf. Fortschritt und Herkunft der Java-Runtime nennen auf Android den Android-OpenJDK-Build statt Adoptium/Temurin, und der Download-Hinweis führt zur Android-OpenJDK-Seite.
- **BuildTools, Android-Log und schmale Handys:** Der Spigot-/Bukkit-Dialog bietet die automatische Java-Installation auch dann an, wenn noch keine Runtime gefunden wurde, und wartet bis zu 60 Minuten auf BuildTools. Schlägt BuildTools fehl, nennt die Meldung jetzt die letzte echte Fehlerzeile statt eines Stacktrace-Frames und speichert das vollständige BuildTools-Log. Auf Android entfernt der Log-Parser ANSI-/OSC-Sequenzen sauber und blendet die harmlosen OSHI-Hinweise zu udev und JNA aus; echte Fehler und echte Plugin-Warnungen bleiben sichtbar. Auf schmalen Handy-Bildschirmen stehen Servername und Chips in getrennten Zeilen, die Konsolen-Knöpfe und der kurze Eingabehinweis passen in die Breite, und die Quick-Befehle bleiben über der Navigationsleiste sichtbar. Im Dialog „New Minecraft server“ steht der Modpack-Hinweis auf schmalen Handys unter dem Knopf, damit der Dialog nicht seitlich über den Bildschirm hinausragt. Der Mods/Plugins-Tab nutzt auf Handys statt der drei Desktop-Spalten eine volle Breite: Kategorien und „Installed“ stehen in einer umbrochenen Zeile, die Filter in einem eingeklappten „Filters“-Bereich, und Suchfeld, Ergebnisliste sowie die Knöpfe der installierten Einträge passen ohne Überlappung in die Bildschirmbreite.
- **Automatische Themes und Bernstein-Oberfläche:** Pride Month (Juni), Halloween (31. Oktober), Ostern (Karfreitag bis Ostermontag), Valentinstag (14. Februar) und April Fools' Day (1. April) schalten sich automatisch nach lokalem Datum; jede dieser Theme-Optionen lässt sich einzeln abwählen, und Amber oder Classic ersetzen sie mit gespeicherter Auswahl. Nur das Winter-Theme (24.12. bis 05.01.) ist fest erzwungen und nicht abwählbar. Die Einstellungen nennen das gerade automatisch aktive Theme mit seinem Zeitraum und erklären, warum es gilt (z. B. „April Fools' Day is active on 1 April.“ oder „Winter is active from 24 December to 5 January.“). Die Theme-Auswahl bleibt auch während der festen Winterzeit erreichbar: Winter wird angezeigt, das gespeicherte Farbschema und die Schalter der übrigen Themes lassen sich aber schon für danach setzen. Jede Theme-Zeile zeigt ihren Zeitraum auch ohne Hover, damit die Auswahl auf Handys lesbar ist. Tests decken jeden Zeitraum und die Randtage ab (23./24.12., 5./6.1., 31.5./1.6., 31.3./1.4./2.4.). Die Bernstein-Oberfläche nutzt exakt die dunklen Flächen `#1c1b19` und `#232120` mit Akzent `#d9a441`; Webpanel-Standardwerte sind angeglichen.
- **Server-Dashboard:** Der Dashboard-Tab zeigt pro Server eine eigene Karte mit Live-CPU, RAM, Datenträger, Spielerzahl und Laufzeit, dazu die Spitzenwerte seit dem App-Start (CPU, RAM, Datenträger, Spielerzahl mit Uhrzeit) und einen kleinen Verlauf der letzten zwei Minuten für CPU und RAM (in Prozent des Serverlimits). Auf Remote-Nodes holt die App dieselben Werte über `ServerUsage` vom Node; ältere Nodes ohne die neuen Felder zeigen `n/a` statt falscher Zahlen. Ist ein Server aus oder kommen keine Werte, bleibt die Karte ruhig und schreibt klar „No live data“ (Offline bzw. wartet auf den Server), während Ordnergröße und gespeicherte Spitzen sichtbar bleiben. Auf schmalen Handy-Bildschirmen (Windows, Linux, Android) stehen die Messwerte in zwei Spalten und die Verläufe nutzen die volle Breite, ohne abgeschnitten zu werden. Headless-UI-Tests prüfen Karten, Remote-Werte, Offline-/Ohne-Daten-Hinweise und die 420-px-Handybreite; Unit-Tests prüfen Verlauf, Spitzen, Remote-Frische und Uptime-Format.
- **Node-Übersicht:** Der Nodes-Dialog zeigt oben eine Übersicht aller Nodes: lokaler Rechner zuerst, dann alle entfernten Nodes (auch offline oder deaktiviert). Jede Zeile nennt Name, Status, Anzahl der Server, CPU-Auslastung, RAM-Auslastung mit Prozent, Datenträger mit freiem Platz und Auslastung sowie die letzte Antwortzeit (Uhrzeit und Alter). Der eigene Rechner trägt das Kennzeichen „This computer“ und „Cannot be removed“, entfernte Nodes „Remote“. Ein Klick auf einen Node-Namen klappt die Serverliste mit Status auf; auf Windows und Linux ist die Übersicht eine Tabelle, auf Android und schmalen Handy-Bildschirmen Karten mit umbrochenen Werten und voller Breite. Offline- und deaktivierte Nodes zeigen `n/a` statt erfundener Zahlen. Der Node-Status wird jetzt auch um die echte Datenträger-Größe ergänzt (`disk_total_bytes`, alte Nodes omittern das Feld weiterhin); Heartbeat-Nodes melden freien und gesamten Datenträgerplatz mit, damit auch Token-Nodes die Datenträger-Auslastung zeigen. Headless-UI-Tests prüfen Tabelle, Aufklappen, Remote-Werte, Offline-Fallback und 420-px-Handybreite; ein lokaler Live-Test startet einen zweiten Node auf einem eigenen Loopback-Port in separatem Datenordner und prüft die echten Live-Werte der Übersicht, danach wird der Node wieder beendet.
- **Android-Systemwerte, Dashboard und Node-Übersicht:** Android nutzt jetzt denselben Linux-Backend-Pfad wie Linux (`sys_linux` mit `/proc` und `statvfs`) statt des leeren `sys_other`-Fallbacks. Dadurch liefern Server-Dashboard und Node-Übersicht auf Android echte Werte: Das Dashboard zeigte auf dem Emulator Live-CPU, RAM, Datenträger und Verlauf; die Node-Übersicht ist auf Android jetzt über Einstellungen > Netzwerk & Nodes > Nodes > Open Nodes erreichbar (vorher war die Nodes-Karte auf Android ausgeblendet) und zeigt den lokalen Rechner als Karte mit Serverzahl, RAM und Datenträger. Die lokale CPU der Node-Übersicht bleibt auf Android `n/a`, weil Android 37 App-Prozessen den Zugriff auf `/proc/stat` verweigert (`Permission denied`); Remote-Nodes melden ihre CPU weiterhin per Heartbeat. Die Bestandsaufnahme aller 0.5.0-Funktionen mit Desktop- und Android-Pfaden steht in `docs/android-0.5.0-features.md`. Headless auf dem Emulator mit einem Debug-Test-APK geprüft: Fabric 26.4.1 angelegt, Java 25 automatisch geladen, Server bis `Done` gestartet, Fabric API per Modrinth nach `mods/` installiert und wieder entfernt, Dashboard-Livewerte und Node-Übersicht angesehen.
- **Tests:** Unit-Tests prüfen die Java-Regeln, die kuratierte Fallback-Liste, die `.mrpack`-Loader-Erkennung, die Regeln fürs Umbenennen und die neuen Netzwerk-/Download-Hinweise; UI-Tests prüfen die gefilterte Versionsauswahl im Wechsel-Dialog, den Offline-Fallback auch auf schmaler Handy-Breite und den direkten Update-Knopf sowie die Fehlermeldung mit Retry; ein UI-Test legt einen Server aus einem `.mrpack` an, prüft Mod, Override und Backup und meldet danach einen vorhandenen Mod-Konflikt ohne weitere Änderung; neue Server und Modpack-Importe der UI-Tests bleiben im temporären Ordner statt in echten Dokumenten. Weitere UI-Tests prüfen den direkten „Rename“-Knopf in der installierten Liste samt Eingabefeld, Bestätigung, Datei im Serverordner, aktualisiertem Eintrag und `.disabled`-Endung sowie das Umbenennen über einen Remote-Node. Headless UI-Livetests klicken den Desktop-Pfad „Anlegen mit automatischer Java-Installation“ in einem frischen Datenordner durch: ohne vorhandenes Java lädt der Job Java 21, führt den echten Quilt-, Forge- oder NeoForge-Installer aus und legt den Server mit passenden Startargumenten an, ohne Fenster oder Maus/Tastatur zu benutzen. Ein weiterer Headless-Livetest importiert das echte FPS-Modpack über den Dialog (Vorschau 5 Server-Dateien, 8 Client-only übersprungen), legt den Fabric-Server 26.4 samt Mods und Overrides an, startet ihn mit automatisch geladenem Java 25 im Serverordner bis „Done“ und stoppt ihn wieder. Zusätzlich lief ein lokaler Test mit echten Downloads und Starts in temporären Ordnern; der echte `.mrpack`-Live-Install mit Hermitcraft (21 Server-Dateien, 24 Overrides), Fastly Optimised (9 Server-Dateien, Client-Overrides übersprungen) und dem kleinen FPS Modpack (5 Server-Dateien, 8 Client-only übersprungen, 6 Overrides) lief in einem temporären Serverordner durch, und die echte `config.json` bleibt unberührt. Ein neuer Headless-Livetest führt die ganze Desktop-Strecke in einem frischen Datenordner aus: Fabric 1.21.4 anlegen, Lithium live von Modrinth installieren, in der Mods-Liste umbenennen, mit Bestätigung entfernen, den Server mit automatisch geladenem Java 21 starten und das Log bis „Done“ lesen.

### Aus dem geplanten 0.4.9

- **Benachrichtigungen:** Eine neue Glocke „Notifications“ in Desktop und Webpanel öffnet dieselbe Liste der letzten Ereignisse; Crafthost meldet Abstürze (mit Hinweis, ob ein automatischer Neustart aktiv ist), automatische Neustarts, fehlgeschlagene Aufgaben, automatische Backups und Online-/Offline-Wechsel von Nodes, behält die neuesten 100 Einträge, wiederholt ein Ereignis nicht innerhalb von 24 Stunden und blendet einen Eintrag erst nach dem Lesen oder Leeren aus.
- **Benachrichtigungseinstellungen:** Desktop und Webpanel teilen sich die Einstellungen; In-App-Benachrichtigungen sind standardmäßig an, und die Felder für Discord-Webhook und E-Mail prüfen und speichern die Eingabe, zeigen aber klar, dass noch nichts gesendet wird. (0.5.1-beta.2: Discord-Webhooks senden neue Alerts, und Desktop und Webpanel haben eine Testnachricht.)
- **Crash-Neustart im Webpanel:** Läuft nur das Webpanel, startet es einen abgestürzten Server mit aktiviertem automatischem Neustart einmal neu, legt dazu einen Absturz- und Neustart-Hinweis sowie einen Audit-Eintrag an und meldet den Grund, wenn der Start fehlschlägt.
- **Crash-Erklärung:** Das Webpanel-Overview zeigt nach einem Absturz dieselbe verständliche Erklärung wie die Live-Konsole: was passiert ist und was als Nächstes zu tun ist.
- **Software-Update-Hinweis:** Crafthost prüft beim Start, alle sechs Stunden und beim Öffnen des Webpanel-Overviews, ob für Vanilla- oder Paper-Server eine neuere Minecraft-Version oder ein neuerer Paper-Build verfügbar ist, und zeigt das Ergebnis im Desktop-Dashboard, im Webpanel-Overview und als Benachrichtigung; Server auf erreichbaren Remote-Nodes werden über den Node geprüft, offline Nodes übersprungen, Loader bekommen einen Hinweis auf eigene Update-Schritte und Pro-Mode-Server bleiben unangetastet.
- **Paper-Build-Update per Klick:** Wählt man im Desktop-Switch oder im Webpanel-Switch dieselbe Software und Minecraft-Version erneut, installiert Crafthost mit dem Hinweis „Update to latest build“ den neuesten Paper-Build über den normalen Wechsel mit Sicherheitsbackup, während Plugins und Welten erhalten bleiben.
- **Server auf einen anderen Node verschieben:** Ein gestoppter Server lässt sich in den Desktop-Einstellungen und im Webpanel unter Settings > Node verschieben; Crafthost kopiert alle Dateien außer `session.lock` in einen neuen oder leeren Ordner, prüft den Ordner, wählt Java auf dem Ziel-Node automatisch, meldet Dateien über dem 64-MiB-Limit vorher klar, lässt Backups und alten Ordner auf dem alten Node und hält den Umzug im Audit fest.
- **Node-Name und Android-Node:** Bei der manuellen Node-Anmeldung übernimmt die Node-Liste den eingegebenen Namen als Label statt des Gerätestandardnamens, und die Anleitung beschreibt jetzt auch Android-Handys als Node, die weiterhin keinen Port öffnen und sich von sich aus mit dem Panel verbinden.
- **Zeitpläne im Webpanel:** Der Hinweis im Webpanel erklärt jetzt, dass das Webpanel fällige Backups, Aufgaben und Crash-Neustarts ausführt, solange es offen ist, und der Desktop dieselben Zeitpläne ausführt, solange er offen ist.
- **Kopfzeile und Speichern:** Kurze Hinweise in der Desktop-Kopfzeile bleiben neben der neuen Benachrichtigungsglocke sichtbar, und das Speichern der Panel-Konfiguration ist gegen gleichzeitige Schreibvorgänge aus einem zweiten Crafthost-Prozess abgesichert.
- **Darstellung im Webpanel:** Ein eigener Schalter „Appearance“ in der Kopfzeile öffnet die Theme-Auswahl direkt, statt sie nur im Dialog „What's new“ zu verstecken.
- **Klarere Hinweise und Java-Installation:** Der Dialog „New Minecraft server“ zeigt keinen falschen Java-Hinweis („Java 17 … Minecraft .“) mehr, solange die Versionsliste noch lädt. Schlägt das Verschieben des entpackten Java-Ordners fehl, versucht Crafthost es kurz erneut und nennt danach den Zielordner und die nächsten Schritte (Scanprogramm schließen, erneut starten oder Java manuell von Adoptium holen). Die Java-Runtime-Anzeige schreibt „reused from shared cache“ statt „reused from (shared cache)“, ein veralteter Cleanup-Bericht über eine leere Download-Cache verschwindet nach einer erfolgreichen Java-Installation, und die Geräteliste schreibt „This device: Windows - Crafthost 0.4.8.“ statt fälschlich „installed“.
- **Tests und Anleitung (keine sichtbare Änderung):** Die Tests arbeiten in eigenen temporären Datenordnern statt in der echten App-Konfiguration, ein neuer End-to-End-Test verbindet zwei Crafthost-Instanzen über die echte LAN-IPv4-Adresse, und `docs/node-agent.md` enthält eine kurze Handanleitung für den Rest-Test auf zwei echten Rechnern.

## 0.4.8

This is a normal update for Windows, Linux and Android. It includes every change from 0.4.8-beta.1 and 0.4.8-beta.2. The app shows version 0.4.8 and Android versionCode is 400890. A beta build on the Beta channel receives 0.4.8 through the normal update flow and stays on Beta for later beta builds.

- Automatic seasonal themes now have a master switch and one switch per theme in the desktop app and the web panel. Winter from 24 December to 5 January stays forced. Easter weekend and Valentine's Day are new automatic themes with shared colours for the desktop app, terminal, Android and web panel. The winter palette (frost-blue accent `#9fc7e8`, ice-white text `#e8f2fb`, quiet snow) applies everywhere; reduced motion turns the snow off.
- An open desktop window takes over an appearance change made in the web panel (Amber, Classic or an automatic theme) without a restart.
- The optional update channel is shared by desktop, Android and web panel: Stable (default) or Beta. Beta builds carry a Beta badge, get beta updates through the normal flow, and the next stable release replaces the beta automatically while the channel stays on Beta. Android version codes use a shared base per version (400801 for 0.4.8-beta.1, 400890 for 0.4.8).
- While the Stable channel is selected, a running beta build says that no newer stable release is out yet and that the next stable replaces the beta automatically. Beta package metadata on Linux stays below stable (`0.4.8~beta.2` and `0.4.8-0.beta.2.1`), so the stable package is a normal upgrade.
- Android: the in-app update and the Java runtime no longer fail with `CANNOT LINK EXECUTABLE`. The managed OpenJDK links `bin/java` and its libraries against `libc++_shared.so`, which the archive does not ship, so the app now extracts the library for the running ABI from its own APK into the app folder once and adds that folder to `LD_LIBRARY_PATH`. A Paper or Vanilla server starts on Java 25 after an in-app update.
- The Android emulator test is stable again: it turns emulator Wi-Fi off after boot so the cellular-to-Wi-Fi switch cannot cut a running update or Paper download, waits for a real TCP connect before each download, retries an interrupted update download, and reaches the server page after creating a Paper server (step 5). Verified from 0.4.3 through the live beta feed to 0.4.8-beta.2 including the Paper server.
- The web panel console has **Clear**, **Copy** and **Load latest.log** buttons. The Players tab shows player head images (with initials while loading or offline), an Op/Kick action per player, a refused-join list with one-click whitelist, and the Test join tab shows the LAN address, port and protocol version with a copy button.
- The web panel Files tab has **Install file**, which copies a jar, zip, mrpack or plugin from a path on the node into the server folder and asks before replacing an existing file. Saving or deleting `server.properties` in the Files editor is refused while the Settings copy differs, so one view cannot overwrite the other.
- The web panel Settings tab now edits the MOTD with a Server list preview and uploads or removes the 64x64 server icon, shown in the server header and list. The Startup tab gains Pro mode with a custom launch command, a live command preview, shell and memory warnings and **Reset launch**.
- In the web panel wide layout the server cards stay visible as a library, and the overview shows a global CPU and memory peak dashboard per node and in total. Peaks last in memory until the panel restarts.
- The web panel Nodes section offers **Pair a node** with a 10-minute single-use code and its live status, **Connect as node** by code or by hand with **Stop node agent**, and **Disable**, **Enable** and **Reconnect** for remote nodes.
- The web panel sign-in and all views load again; a wrong backslash escape in the network folder check broke the whole panel script.
- The web panel create form starts with safe recommended values (Paper, latest stable Minecraft version, 4096 MB, port 25565, 20 players, Start after creation), warns about a network drive folder, shows a plain hint after nine seconds for a slow server creation or Java download, and resets the MOTD field and start-after-creation checkbox after a server is created. The desktop assistant says the Java download is about 200 MB.
- The web panel keeps the server status current on every tab, says that saving Settings needs a restart while the server runs, accepts escaped Minecraft settings values again, shows "Server settings could not be loaded" instead of stale values, explains the less obvious switches, and keeps keyboard focus on the control you used.
- In the web panel, choosing Stable or Beta under Update channel runs the check for the new channel at once, **Download update** links the package for the computer that runs the panel, the About & updates card lists the newest file per platform, the top bar shows the version and an Update ready pill, a brief network drop keeps the screen and console usable with one reconnect notice, and file or backup actions explain a full disk.
- Installing a Modrinth modpack or file in the web panel shows a busy label, a status line and a slow hint after nine seconds; searching Modrinth and loading versions also show a slow hint. A server that stops because its port is in use points to the free port in Settings. On phones, Send fills the row under the input and long names wrap.
- **Move to installed** now works for a copy already in the standard Crafthost folder with a portable marker: it removes the marker and adds the folder to PATH in place. The Devices & downloads card lists every system with a direct link to its newest file, including this device and all three Linux packages; with Beta selected it opens the pre-release files.
- The desktop empty screen and web panel empty lists tell a new user what to do first. Long server names in the sidebar and world picker are shortened with an ellipsis and show the full name on hover. Test join uses an installed Minecraft client automatically when the server needs online mode, while offline servers still use Crafthost's test client. The port-in-use hint points to the free port in Settings on desktop, Android and web panel.
- The website serves `/updates.json` for Stable and `/updates.json?channel=beta` for Beta, lists beta pre-releases on the roadmap, and keeps the beta feed on the newest beta when GitHub cannot be reached.

## 0.4.8-beta.2

This is a beta pre-release for testers. It is published as a GitHub pre-release and is never offered on the Stable channel. The app shows version 0.4.8-beta.2 with a Beta badge; Android versionCode is 400802. This build includes all changes from 0.4.8-beta.1.

- The web panel Nodes section now offers **Pair a node** with a 10-minute single-use code and its live status (active with remaining time, used, expired), **Connect as node** by code or by hand with **Stop node agent**, and **Disable**, **Enable** and **Reconnect** for remote nodes. The pairing gateway stops when the code is used, expires or the box is closed, and a paired panel resumes its outbound node agent at the next start.
- The web panel console has **Clear**, **Copy** and **Load latest.log** buttons. The Players tab shows player head images (with initials while loading or offline), an Op/Kick action per player, a refused-join list with one-click whitelist, and the Test join tab shows LAN address, port and protocol version with a copy button.
- The web panel Files tab has **Install file**, which copies a jar, zip, mrpack or plugin from a path on the node into the server folder and asks before replacing an existing file. Saving or deleting `server.properties` in the Files editor is refused while the Settings copy differs, so one view cannot overwrite the other.
- The web panel Settings tab now edits the MOTD with a Server list preview and uploads or removes the 64x64 server icon, shown in the server header and list. The Startup tab gains Pro mode with a custom launch command, a live command preview, shell/memory warnings and **Reset launch**.
- In the web panel wide layout the server cards stay visible as a library, and the overview shows a global CPU and memory peak dashboard per node and in total. Peaks last in memory until the panel restarts.
- The web panel sign-in and all views now load again. A wrong backslash escape in the network folder check broke the whole panel script, so the browser rejected it and the sign-in form did nothing.
- Automatic seasonal themes now have a master switch and one switch per theme in the desktop app and the web panel. Winter from 24 December to 5 January stays forced. Easter weekend and Valentine's Day are new automatic themes with shared colours for the desktop app, terminal and web panel.
- The desktop Server Assistant, `crafthost create` and the web panel preflight now show a non-blocking Folder warning when the server folder is on a network drive, explaining that servers there can be slower, file locks can fail and backups take longer. The web panel create form also shows the warning while you type the folder.
- Installing a Modrinth modpack or file in the web panel now shows a busy button label and a status line that says every file hash is checked and the page should stay open. After nine seconds it adds a slow-install hint for large modpacks. Searching Modrinth and loading a project's versions also show a status line with a slow hint after nine seconds.
- The web panel create form now warns when the server folder is a network drive like `\server\share` or `//server/share`, and explains that servers on network drives can be slower, file locks can fail and backups take longer. A local folder is more reliable.
- After a server is created in the web panel, the MOTD field is cleared and "Start the server after creation" is unchecked, so the next server does not inherit them by accident.
- The web panel now keeps the server status current on every tab. Before, a server started or stopped from Files, Backups, Settings or a phone card stayed on "Starting" or "Stopping" until the page was reloaded.
- When the server is running, saving the Settings in the web panel now says that a restart is needed to apply the changes (the whitelist toggle applies live).
- Saving the server Settings in the web panel now works on a real Minecraft server again. Minecraft writes colons with a backslash escape (`level-type=minecraft\:normal`, `motd=§6Hello\: world`), and the form sent `minecraft\:normal` back and refused it with "Choose a level type". The form now shows and accepts the plain values (`minecraft:normal`, `§6Hello: world`). The desktop and terminal MOTD editors also show the plain text again.
- A server that stops at once because its port is already in use now says to open the server Settings and set a free port. Before, the hint pointed to a Find a free port button that exists only while creating a server, not in Settings on desktop, Android or the web panel.
- Creating a server in the web panel now shows a short list of the named steps after it finishes instead of every percentage update of the jar download. The empty create form no longer shows red problem checks for a missing name, a missing folder and a port that the just-created server now uses.
- In the web panel, choosing Stable or Beta under Update channel now runs the update check for the new channel at once, so the result and download list always match the selected channel. Before, an old result from the other channel stayed visible until the next Check for updates.
- **Move to installed** now works when `crafthost.exe` already sits in the standard Crafthost folder with a portable marker, for example after `crafthost mode portable` on an installed copy. Before, the move failed with "This copy already lives at the target path." Now Crafthost removes the portable marker and adds the folder to PATH in place, with no copy and no restart.
- Crafthost settings group the node cards under one Network & nodes heading. Before, a separate Node heading sat right above Network & nodes, which made the same topic look like two different sections.
- The web panel's About & updates card now lists the newest file for every device and platform after Check for updates, with a direct download button for each one, this computer's platform first. It works for Stable and Beta.
- The Devices & downloads card in Crafthost settings now lists every system with a direct link to its newest file, including this device. The running system is listed first and marked "This device", and a Linux copy also gets all three Linux packages (.deb, .rpm, .AppImage). Before, the card left out the running system, so a Linux copy had no Linux package link at all and a Windows or Android copy had no direct link to its own newest file.
- With the Stable channel selected, a running beta build now says plainly that no newer stable release is out yet and that the next stable replaces the beta automatically, in the desktop app, Android and the web panel. Before, the check just said "up to date".
- The website beta feed now stays on the newest beta when GitHub cannot be reached, keeps long release notes inside the 16 KiB the updater reads, and names the newest beta of the next version on the roadmap without a manual edit.
- The update channel choice is shared. The desktop app, Android and the web panel now read and save Stable or Beta in the same settings file, so a switch in the web panel reaches an open desktop window and a desktop choice shows in the web panel. A channel saved by 0.4.8-beta.1 in its own update file is taken over once on the first start.
- An open desktop window now takes over an appearance change made in the web panel (Amber, Classic or an automatic theme) without a restart, instead of keeping the old look until the next save.
- The web panel's **Download update** button now links the package for the computer that runs the panel (Windows .exe, Linux .deb, .rpm or AppImage) instead of always the Windows file, for Stable and Beta.
- With the Beta channel selected, the Devices & downloads card now opens the pre-release files it names instead of the stable download routes. Before, it showed the beta version while the link downloaded the older stable release.
- Linux .deb beta packages now carry the package version `0.4.8~beta.N` in their metadata while the file name keeps `crafthost_0.4.8-beta.N_amd64.deb`. Debian and Ubuntu ordered the old `0.4.8-beta.1` version above the stable `0.4.8` package, so the stable release would have looked like a downgrade to beta testers. Installers of the 0.4.8-beta.1 .deb need `sudo apt install --allow-downgrades ./crafthost_0.4.8-beta.2_amd64.deb` once.
- Linux .rpm beta packages now use the RPM version `0.4.8` with release `0.beta.N.1` (for 0.4.8-beta.2: `0.4.8-0.beta.2.1`), because RPM does not allow a hyphen in the version. The published file name keeps `crafthost-0.4.8-beta.N-1.x86_64.rpm`, so the stable `0.4.8` package stays newer than its beta builds.
- The web panel server cards now update the player count, memory and Java values every 2.5 seconds even when the server status stays the same. Running cards on the phone dashboard show one Play button for the console instead of a second Open console button, and the always-empty Uptime row is gone.
- The web panel Settings now explain the less obvious switches: Online mode, Whitelist and Enforce whitelist, Force game mode, Hardcore, Level type and Level seed.
- The installation hint in Crafthost settings now says that Move to installed switches a copy already in the standard Crafthost folder in place and keeps it open, instead of saying it copies the app and restarts it.
- The web panel Settings no longer keep the values of the previous server when the settings cannot be loaded or when you switch servers quickly. It shows "Server settings could not be loaded" and disables the form until the values for the selected server arrive.
- The web panel create form now starts with safe recommended values: Paper, the latest stable Minecraft version, 4096 MB memory, port 25565, 20 players and Start the server after creation checked. If the version list cannot be loaded, it says to type a version such as 1.21.4. Both the Nodes area and the create form now explain that a node is the computer that runs the server and that the local node is this computer.
- The web panel now shows a plain hint after nine seconds when a server creation or Java download is still running, so a slow connection does not look stuck. The desktop assistant says that the Java download is about 200 MB and can take a few minutes. A server that needs Java but has no runtime now says to open the Startup tab and click Install Java, or to set the Java path in the desktop app.
- The desktop empty screen and the web panel empty lists now tell a new user what to do first: create a server, pick a version and folder, then click Start. The desktop steps also say that Crafthost downloads Java and the server jar.
- Test join now uses an installed Minecraft client automatically when the server requires a Minecraft account (online mode) and Crafthost has detected one, so the test works without changing settings. A manual client choice is kept, and offline-mode servers still use Crafthost's own test client.
- On phones, the web panel's Send command button now fills the row under the input, and file names start at the left with their label above. Long server titles and world names wrap instead of running off the screen.
- Long server names in the desktop sidebar and world picker are shortened with an ellipsis, with the full name on hover, so they no longer push buttons or player counts off the row.
- File saves, uploads, folder creation, ZIP extraction, plugin and mod installs, web panel file actions and web panel backups now explain a full disk and say to free some space and try again, instead of showing only the raw system error.
- A brief network drop in the web panel now keeps the current screen and the console input usable, shows one reconnect notice that says servers keep running, and clears the notice automatically when the panel answers again.
- The web panel top bar now shows the running Crafthost version and an Update ready pill when a newer build is available.
- Saving in the web panel now keeps keyboard focus on the control you used, including server names, settings, startup, schedules, sharing, members, tasks, API keys, access tokens and account forms; rebuilt member, share, schedule and token lists keep focus on the same or next control, and the account creation and own-password forms no longer share a password field. When the Minecraft version list cannot be loaded offline, the create form says to type a version such as 1.21.4. Choosing a node now updates the capacity hint and preflight check once.

## 0.4.8-beta.1

This is a beta pre-release for testers. It is published as a GitHub pre-release and is never offered on the Stable channel. The app shows version 0.4.8-beta.1 with a Beta badge; Android versionCode is 400801.

- New optional update channel in Crafthost settings for desktop, Android and the web panel: Stable (default) or Beta. Stable users only get normal releases and never see beta builds, so the stable release stays unchanged.
- Beta builds get the next beta update through the normal update flow, including a mandatory update flag when the beta feed sets one. Version comparison orders beta.2 above beta.1 and a stable release above its beta builds, so a stable release replaces the beta automatically while the channel stays on Beta for later betas.
- Beta builds show a Beta badge beside the version in the app, Android app and web panel so test builds are easy to recognise.
- Android version codes use a shared base per version. Beta builds use ranks 1..89 (0.4.8-beta.1 is 400801) and stable builds use rank 90 plus the build counter (0.4.8 is 400890), so beta.2 > beta.1, stable 0.4.8 > 0.4.8-beta.N, and 0.4.9-beta.1 > 0.4.8. Old codes 407 and 408 upgrade into this range.
- The website serves `/updates.json` for Stable and `/updates.json?channel=beta` for Beta, lists beta pre-releases clearly on the roadmap and keeps the download picker on stable releases.
- Automatic seasonal themes for desktop, Android and the web panel: a theme has a period (a month, a single day or a date range) and activates by local date with no user action. Pride Month runs in June and Halloween on 31 October; each can be turned off or replaced with Amber or Classic in the app, Android or web panel Appearance settings, and the saved choice is shared. Winter from 24 December through 5 January is fixed and cannot be turned off. On overlap the forced theme wins, then the narrower period, otherwise the user's choice. Reduced motion turns the winter snow off while the theme stays.

## 0.4.7+2

This is a normal update for 0.4.7, not a mandatory one. The app shows version 0.4.7; the build counter is 2 and Android versionCode is 408.

- Forced winter theme from 24 December 2026 through 5 January 2027: warm dark grey surfaces with a frost-blue accent (#9fc7e8) and ice-white text (#e8f2fb), with quiet snow behind the start areas. App, web panel and Android use the same theme. The appearance choice is hidden during these days; the normal theme returns on 6 January. Reduced motion or a low-RAM Android device turns the snow off, while the theme stays.
- The update check now compares an optional numeric `build` field, so the same version with a higher build counter is offered as an update. `/updates.json` carries `build: 2`; the app still shows 0.4.7.
- Switching the loader (Fabric, Quilt, Forge, NeoForge) at the same
  Minecraft version now checks every active plugin and mod on Modrinth for the
  new loader instead of keeping the old files. A matching build is downloaded
  and replaces the old file. Incompatible or unknown files are moved to
  `plugins-disabled/` or `mods-disabled/` and are never deleted; the safety
  backup is written first. Quilt keeps Fabric mods when it has no separate
  Quilt build for the same Minecraft version. The switch report now names the
  old and new loader and explains where disabled files went.
- App settings now show the installation type and can move Crafthost between
  installed (on PATH) and portable (own folder) without manual file copying.
  On Windows the move copies the program to the standard `Crafthost` folder or
  a chosen folder, updates the user PATH, writes or removes `portable.txt`,
  starts the new copy and removes the old one after it closes. On Linux a
  loose copy moves to `~/.local/bin` only when that folder is already on PATH;
  deb and rpm packages and AppImages are not moved and say why. Moving is
  not available for the Android app.
- Manual node setup is simpler. **Connect as node > Set up by hand** takes
  the panel address and node token and starts the outbound agent right away,
  with a short guide in the Nodes dialog. `crafthost node --panel <url>
  --token <token>` saves the token for later starts. No port or firewall rule
  is needed; the dialog says so.

## 0.4.7

This is a mandatory update.

- Android: in-app updates now install the new APK through Android's own
  package installer without extra taps in the app. After the download and the
  SHA-256 check the app writes the verified APK to its cache, checks the install
  permission, opens a PackageInstaller session and shows progress and a plain
  message for every failure (signature conflict, invalid APK, blocked install,
  timeout, closed dialog). Covered by the headless emulator test from 0.4.3 to
  0.4.6 (`scripts/android-emulator-test.ps1`).
- Windows and Linux: mandatory updates now install in place for copies found on
  PATH. The app replaces its own executable, restarts and keeps the verified
  file. Portable copies stay manual and say where the verified file is.
- Nodes can be paired with a short single-use code entered in the app or web
  panel, with no listener opened on the node.
- The website is fully in English with its own landing, download, guides,
  roadmap, feedback and admin pages, and the roadmap shows the current release.
- This is a mandatory update.

## 0.4.6

- Android: creating a server no longer fails with `Read-only file system (os
  error 30)`. The default server folder is now inside the writable private
  app folder (`MainActivity.dataDir`), backups, files, the Java runtime,
  world imports and temporary downloads also use the app storage. Existing
  configs with a relative or unwritable server folder (for example
  `./Crafthost servers`) are moved into the app folder at startup and the
  config is saved; a folder that cannot be written now reports the path and
  what to do in plain language. Covered by
  `model::tests::android_relative_and_external_server_dirs_are_moved_into_the_app_folder`
  and `platform::tests::write_error_explains_an_unwritable_folder_without_a_raw_os_error`.

- The per-server file manager in the web panel now covers browsing, editing
  small text files with save and a clear hint for files above the 1 MiB limit,
  chunked upload and download up to 64 MiB, creating folders, renaming, and
  deleting files or whole folders after a confirmation. ZIP archives can be
  uploaded and extracted into a folder, with a clear error for damaged
  archives, a 512 MiB extraction limit, and protection against entries or
  destinations outside the server folder. Viewer access remains read-only,
  Operators can change and upload files but not delete, and Admins and Owners
  can also delete. Every file change writes an audit entry with paths shown
  relative to the server folder.
- Nodes can now be created and edited in the web panel and desktop app with
  name, address, port, access token, total RAM, total disk space and maximum
  server count. Each node shows online/offline status, utilization, free
  capacity, running servers and last contact, and a connection test reports
  whether it is reachable, the token is wrong, it timed out, or the version
  does not match. Server creation offers only nodes with enough free capacity
  and shows their free space. Removing a node asks for confirmation, is blocked
  while servers are assigned, and writes an audit entry. Operators cannot
  manage nodes; Admins and Owners can.
- Every server now has configurable resource limits in the desktop app and web
  panel: RAM limit, CPU cores and maximum disk space. New servers start with
  2 CPU cores and 10 GB disk space, while existing servers keep unlimited
  CPU/disk until changed. Too-low values are rejected and values above the
  recommended or node capacity show a warning. The RAM limit is passed as
  `-Xmx` and the CPU limit as `-XX:ActiveProcessorCount` in the Java start
  arguments, visible in the start line and server log. The server overview
  shows RAM and disk usage against the configured limits, and the node
  overview sums the servers on each node; usage at 85% or more turns red and
  disk usage near the limit shows a hint. Operators cannot change limits;
  Admins and Owners can.
- Every server now supports per-server users and roles in the desktop app and
  web panel: Owner, Admin, Operator and Viewer. Owner manages everything
  including ownership and deleting the server; Admin adds settings and user
  management; Operator can start and stop, use commands and files, run backups
  and run tasks; Viewer can only look. The same limits apply to the desktop app
  and web panel. Users are invited by account name and role per server, and the
  member list shows who has access. Invites use a one-time code or `/?invite=`
  link that expires and is shown once, with no email sent. Role changes and
  removals ask for confirmation, write an audit entry, and the last owner cannot
  be removed or demoted. The Tasks view now keeps editing to Admins and Owners
  while Operators can still run tasks.
- Every server now has timed tasks in the desktop app's Tasks tab and the web
  panel's Tasks view: a console command, a restart or a backup runs daily at a
  local time or every X minutes. Each task can be switched on and off, shows
  its last and next run, and can be listed, edited, deleted and run once by
  hand after a confirmation. Every execution lands in the audit log and in a
  short recent-runs result list with its outcome. The web panel worker also
  runs due tasks while the panel is open, under the same permissions as other
  server actions.
- Modrinth search results use the real update date field for the last-update
  hint, and the web panel notice no longer clears nested dependency and
  version messages while browsing Modrinth.
- Mods and plugins from Modrinth can be browsed and installed directly in the
  desktop app and the web panel. Search results show name, description,
  downloads, last update and the matching file for the server's loader and
  Minecraft version. Before any install the app checks that loader and version
  match exactly, explains why when they do not, and places no file on a
  mismatch. Required dependencies are resolved and offered on install; the
  server stop backup is written automatically as a `before-install` archive
  before the first download. Installed mods and plugins show their version and
  an update hint, can be disabled and deleted after a confirmation, and server
  start collects missing-dependency, wrong-version and wrong-loader warnings
  and shows them in the web panel.
- Automatic backups in the web panel now run on the server's schedule while
  the panel is open: the Backups view shows the next and last automatic run
  and the retention plan, and each scheduled backup removes old automatic
  archives by plan. Manual deletion and Apply retention still ask first;
  manual and before-restore backups are never removed automatically.
- Restoring a backup from the web panel now stops a running server, saves the
  current world as a before-restore copy, restores the chosen archive and
  starts the server again. The report says whether the server was stopped and
  restarted, and shows a start error if it could not be started again. The
  Backups view now confirms a restore in a dialog that explains each step,
  shows progress while it runs and presents the result as a report with the
  undo copy name and any start error.
- The Backups view can download the current world as a ZIP while the server
  keeps running. The panel pauses autosaving, flushes the world, builds a
  clean snapshot, and removes the temporary ZIP after the download. The
  Backups view shows the running download with a progress bar and lets you
  cancel it; the temporary ZIP is removed when you cancel.
- The web panel can be reached from a phone on the same network or through a
  tunnel with an access token created under Your account. External requests
  without a valid token get a token page or 403; tokens are stored hashed,
  expire when set, are audited and can be revoked. `crafthost-panel --bind
  <LAN address>` listens on one specific address only when a token exists.
  Your account also lists signed-in sessions with address, source and time,
  and lets owners and admins end sessions. The token page now loads its
  stylesheet under the panel CSP and accepts the browser form submission
  from the same origin.
- Switching a server between Vanilla, Paper, Fabric, Quilt, Forge and NeoForge
  or to another Minecraft version now keeps worlds, player data,
  `server.properties`, whitelist, OPs, permissions and resource packs. A full
  safety backup is written to `backups/pre-migration-...zip` before any file
  changes and its path is shown in the progress, the report and the CLI.
- The content check looks up every plugin and mod on Modrinth to find an exact
  build for the target loader and Minecraft version. A matching build is
  downloaded automatically and the old file is kept under `plugins-disabled/`
  or `mods-disabled/`; files without a matching or known project are disabled
  there, and files that still apply stay active. Every file is listed in the
  switch report as changed, kept, disabled or skipped, with the reason.
- A running switch can be cancelled without damage while the backup, the
  Modrinth checks, the downloads or the loader installer are running. The
  progress window has a Cancel switch button, temporary files are removed and
  the server files stay unchanged. Only the short final apply step cannot be
  cancelled, and the window says so.
- `crafthost switch <server> [--software <s>] [--version <v>]` runs the same
  switch from the CLI after a safety backup and prints the backup path and the
  per-file report. `--accept-loader-replacement` and `--accept-downgrade`
  confirm replacing an imported jar or switching to an older version.
- Quilt and NeoForge now work like Fabric and Forge in one-click creation: the
  Server Assistant and New Server dialog list the Minecraft versions the loader
  publishes, pick the newest stable loader build automatically (Quilt betas are
  no longer preferred over stable releases), use the matching Java version and
  the shared preflight checks, and create a startable server with normal
  console progress.
- When a loader has no build for the chosen Minecraft version (for example
  Quilt or NeoForge on 1.7.10), the Assistant, New Server dialog and
  `crafthost create` show a plain message with a matching alternative (Fabric
  for Quilt, Forge for NeoForge) instead of a generic loading or network error.
- `crafthost stop` now shuts a separately started server down through its
  console: it sends `stop`, waits for the world to be saved and the server to
  exit normally, and then removes the state file. It no longer kills the JVM
  for servers started with the CLI, and the console host keeps working when a
  shell pipes or captures the output of `crafthost start`.
- The Server Assistant now checks Java, memory, port, disk space, the Minecraft
  EULA, existing invite tunnels and the server loader on the Review step before
  creating a server. Every finding is written in plain language and comes with
  a one-click fix such as Download Java, Use ... MB, Find a free port, Choose
  another folder, Accept the Minecraft EULA, Set up playit.gg or Try again.
  A red check keeps Create server disabled until it is fixed.
- Quick setup now lands on the Review step with recommended values and the
  preflight checks, so one click creates the server. Guided setup walks through
  purpose, software, name and folder, port, memory, world, access (including
  the EULA and invite choice) and Pro Mode, with valid defaults on every step
  and Back/Next navigation. Quick setup also picks a free folder name when the
  default folder is already in use.
- A crashed server now gets a plain-language explanation in Live console and
  in `crafthost logs`: Crafthost reads the newest crash report and the end of
  `logs/latest.log`, names the likely cause (out of memory, old Java, busy
  port, EULA, mod mismatch, damaged world, broken server file, Java crash or
  bad start options) and suggests the next step.
- `crafthost create` now runs the same preflight checks as the Server
  Assistant before it touches the network or creates a folder: Java (present
  or downloaded through the shared cache), memory, port, folder, disk space,
  EULA, existing invite tunnels and loader. It prints the same findings with
  actionable hints for --port, --ram, --dir and --accept-eula, creates the
  server through the same NewServerForm path as the desktop app, and picks a
  free default folder when the usual name is already in use.
- `crafthost create` now waits for the Java download job to finish and write its
  manifest before it continues. Before, it could see the half-unpacked shared
  cache and exit early, so the next `start` downloaded Java a second time.
- `crafthost start` no longer stops with a Windows Firewall decision error
  after it prepares Java. The desktop firewall question stays enabled for a
  desktop start, while a non-interactive start keeps its earlier answer.
- The web panel now keeps its header in place on desktop with separate
  scrolling for the server list and the main view, hides the stray horizontal
  scrollbar in the server list, shows full node names instead of cutting off
  "This computer", and displays clean paths without doubled separators. On a
  phone-width screen the server tabs use an even three-column grid, and the
  switch report lists each file as a readable card with File, Result and Reason
  labels instead of squeezing the reason beside the new file name. The switch
  dialog now checks the downgrade warning for the default target as soon as it
  opens.
- The web panel can now switch a stopped server to Vanilla, Paper, Fabric,
  Quilt, Forge, NeoForge or another Minecraft version from the Switch tab. It
  asks for the same loader-replacement and downgrade confirmations as the
  desktop app, shows progress while the node writes the safety backup, checks
  content and prepares the target, then lists the backup path, the report with
  changed, kept, disabled and skipped files plus reasons, and the loader build.
- Live console in the web panel now shows the same crash explanation card as
  the desktop app, with What happened and What to do, and hides it while the
  server is running again.
- The web panel New Server dialog offers all six server targets (Vanilla,
  Paper, Fabric, Quilt, Forge and NeoForge) in one click and uses the loader
  preflight hints while the form changes.
- Creating a server in the web panel now shows the same Checks and fix hints
  as the desktop Server Assistant before Create server is enabled. The checks
  refresh as the form changes, and Download Java, Use ... MB, Find a free port,
  Choose another folder, Accept the Minecraft EULA and Try again work from the
  panel while playit.gg setup stays in the desktop app.

## 0.4.5

Crafthost 0.4.5 by Valekuriel. This is a normal update, not a mandatory one.

- Web panel player lists now reach a running server as live console commands:
  whitelist adds and removals use `whitelist add`/`whitelist remove` in online
  mode, offline-mode whitelist edits write the offline UUID and send
  `whitelist reload`, and operator and ban changes use `op`/`deop`,
  `ban`/`pardon` and `ban-ip`/`pardon-ip`.
- Saving server settings in the web panel now applies the `white-list` toggle
  to a running server with `whitelist on`/`whitelist off`, and writes
  `server.properties` after the server's own rewrite so the saved MOTD, player
  limit and other values stay after stop.
- Backups created from the web panel while a server is running now pause
  autosaving with `save-off`, flush the world with `save-all flush`, wait for
  the flush, and resume saves with `save-on`; the archive contains the world
  folders like the desktop app.
- Backups skip Minecraft's locked `session.lock` file, so Windows can archive
  a running world without a file-lock error.
- The web panel sidebar keeps server rows and node cards inside the rail: long
  server and node names truncate with a tooltip, nodes render as compact
  two-column cards, and buttons stay on one line with their labels attached.
- Modrinth results keep the author, download count and latest version on one
  line instead of breaking them mid-word.
- The settings server name input and label match the other fields, including a
  visible focus ring.
- Your account forms pack into two balanced columns on desktop and one column
  on phones, with the password form in the same grid as the other forms.
- The players and settings pages now explain that edits reach a running server
  live instead of asking for a manual reload.
- Rotating a node token in the web panel now keeps the one-time token box and
  its Copy and Hide buttons visible; status notices no longer overwrite it.
- Account management in the web panel follows the server's role rules: admins
  only see actions for normal user accounts and can only create users, while
  accounts a signed-in user cannot manage, including their own, stay read-only.
- The audit log keeps time, user, action and target on one line and wraps long
  details inside the detail column; the Accounts and Audit pages now offer a
  Back to servers button on desktop.
- The player list form keeps each label attached to its field in one compact
  row instead of wrapping the reason field away from its label.
- The Installed tab now explains why a resource pack cannot be served: the ZIP
  needs a valid `pack.mcmeta` at its top level with `pack_format` or
  `supported_formats`, or `min_format` and `max_format` on Minecraft 1.21.9 and
  newer. A pack without these stays installed, but Minecraft would reject it
  for players, so Crafthost does not offer it for serving.
- Creating a server in the web panel now shows errors inside the create form, so a failed attempt is visible without an open server and on phones. The node picker shows the chosen node's free memory and disk space, the Create button stays disabled with a clear reason while no node is online, and the folder field explains that it needs a full path on the node that is new or empty.
- When the web panel cannot load the audit log, the server list or the node list, the error now appears inside the Audit page, under the server table or in the Nodes section instead of updating a notice on another page.
- The Windows release executable is now a console program. PowerShell and cmd
  wait for `crafthost create` and `crafthost cli`, guided server creation reads
  its answers from the terminal, and the terminal UI receives keys again. A
  double-click still opens the desktop window without leaving a console behind,
  and update relaunches open no console window either.
- Tab completion for bash, zsh, fish and PowerShell now lists the current commands (`login`, `logout`, `gui`, `help`) and the `node` and `create` options (`node serve`, `node pair`, `--panel`, `--token-file`, `--world`, `--pro-mode`, `--accept-eula`).
- The terminal interface now enforces view-only shares: Start, Stop, Backup and the Backups screen show a clear refusal and change nothing. The TUI start path no longer bypasses the control-access check.
- Starting a server from the CLI or the terminal interface now writes a `Server start` entry to the audit log, like a start from the desktop app or web panel. Stop, restart and backup entries are unchanged.
- When the web panel cannot load the signed-in account, the error now shows at the top of the Your account page. Before, the message landed in the success boxes of the account forms.
- When the browser loses the connection to the web panel, actions and sign-in now explain that the panel cannot be reached and should be started or checked, instead of showing the browser's raw `Failed to fetch` message.
- The terminal interface now offers Restart server on the server screen. It follows the same control-access rule and reports when the server is not running.
- The terminal interface now marks servers on an offline node as Node offline in the server list and on the server screen, with the last contact time, instead of showing the old local state.
- `crafthost list` and `crafthost status` now show Node offline for a server on a disabled or missing node, and status adds the last contact time instead of showing the old local state.
- A server card in the desktop library now shows the node name for servers on another node, and the library summary says in this library instead of on this computer when remote servers are present.
- The web panel shows a server load error in the main area when no server is open, so the mobile Servers view never shows the old empty message after a failed load.
- CLI start, stop, restart and backup now stop at once with the node reason when a server's node is missing, disabled or offline, instead of waiting for a timeout.
- Desktop Backups, Settings, scheduled commands and Server files now say Node offline when the server's node is unreachable, instead of showing View only or asking for owner access.
- Desktop Mods & Plugins now tells you to use the web panel for a server on another node, instead of browsing the local folder path on this computer.
- `crafthost logs` now reads the console of a server on another node from that node and follows new lines with --follow, instead of looking for a local logs/latest.log. A missing, disabled or offline node fails with the node reason.
- The terminal interface now refreshes remote servers once a second and shows their last node console lines on the Live log screen instead of looking for a local logs/latest.log.
- TUI Backups and MOTD for a server on another node no longer read or write the local folder path; they point to the web panel or desktop app, and an offline node shows its reason.
- The desktop library summary now names servers whose node is offline instead of counting them as stopped.
- `crafthost status` now reads the port of a server on another node from that node's server.properties instead of a local file, and shows - while the node is offline.
- The TUI server screen now shows the port read from the node for a remote server instead of the local folder port, and reads server.properties when you open the server.
- `crafthost list` now reads the port of a server on another node from that node and shows - while the node is offline, instead of a local fallback port.
- The terminal interface now marks view-only shares in the server list and on the server screen, so the access level is visible before an action is refused.
- The TUI Backups screen now also shows that a view-only share cannot create a backup.
- Desktop Settings no longer shows the local MOTD and icon editor for a server on another node; it points to the web panel or Files tab instead of writing to the local folder path.
