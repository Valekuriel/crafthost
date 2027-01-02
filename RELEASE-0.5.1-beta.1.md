# Crafthost 0.5.1-beta.1

Crafthost 0.5.1-beta.1 ist die erste Beta-Vorabversion für Windows, Linux und Android. Die App zeigt Version 0.5.1-beta.1 und der Android-versionCode ist 500101. Stable bleibt auf 0.5.0.

## 0.5.1 (Beta 1)

- **Player-Spitzen mit Datum und Uhrzeit:** Das Dashboard und der Verlauf speichern jetzt echte Spieler-Spitzen pro Zeitfenster. Für jeden Server gibt es einen Allzeit-Rekord mit Zeitstempel, 15-Minuten-Fenster für die letzten 24 Stunden und Tagesfenster für die letzten 30 Tage. Spätere niedrigere Messwerte überschreiben eine Spitze nicht mehr; angezeigt werden Spitzenwert plus lokaler Wochentag, Datum und Uhrzeit, zum Beispiel `12 / Sa 27.12. 20:14`. Alte `player-peaks.json`-Dateien werden beim Laden migriert. Die Datei bleibt begrenzt, weil ältere Fenster zusammengefasst und nach 30 Tagen entfernt werden. Die Funktion bleibt hinter dem signierten Flag `player_peaks_history`.
- **Dashboard-Zeitstempel:** Die Dashboard-Spitzen zeigen jetzt Datum und Uhrzeit statt nur der Uhrzeit, damit der Zeitpunkt einer Spitze eindeutig ist.
- **Feature-Flags:** Signierte Feature-Flags vom Crafthost-Server schalten Beta-Funktionen frei; ohne gültige Signatur bleiben sie aus, und eine gültige Antwort wird für den Offline-Betrieb zwischengespeichert.
- **Inhaltspakete mit ES256:** Inhalte wie Themes, Anleitungen, Übersetzungen, Loader-Listen und Flag-Definitionen kommen als signiertes Inhaltspaket mit ES256-Signatur. Das Admin-Panel kann Pakete hochladen, prüfen und pro Kanal aktivieren.
- **Pinggy-Tunnel:** Pinggy läuft auf Windows, Linux und Android über einen eingebetteten SSH-Client ohne System-`ssh` und ohne Konto. Android bietet nur Pinggy an; die öffentliche Adresse beantwortet einen echten Minecraft-Status-Ping.
- **Play-Protect-Doku:** `docs/android-play-protect.md` erklärt die Play-Protect-Warnung wegen targetSdk 28, den Ablauf über den Dateimanager mit „More details“ und „Install anyway“ sowie die Grenzen auf Emulatoren.
- **Website-Roadmap:** `/roadmap/` trennt jetzt klar zwischen „Here now“ für das aktuelle Release und „Coming next“ für geplante Arbeit. Beide kommen aus `/api/roadmap`; nichts ist erfunden.

Version bleibt in der Beta, bis 0.5.1 als Stable erscheint.
