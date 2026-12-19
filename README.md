<p align="center">
  <img src="assets/logo.webp" alt="Ausfallnix" width="256">
</p>

<p align="center">
  <b>Schlankes, schnelles Netzwerk-Monitoring zum Selberhosten – verwaltbar via REST-API und WebGUI.</b>
</p>

<p align="center">
  <img alt="Rust" src="https://img.shields.io/badge/Rust-2024-b7410e?logo=rust&logoColor=white">
  <img alt="PostgreSQL" src="https://img.shields.io/badge/PostgreSQL-17-336791?logo=postgresql&logoColor=white">
  <img alt="TimescaleDB" src="https://img.shields.io/badge/TimescaleDB-2.32-fdb515">
  <img alt="Svelte" src="https://img.shields.io/badge/Svelte-5-ff3e00?logo=svelte&logoColor=white">
  <img alt="Docker" src="https://img.shields.io/badge/Docker-Compose-2496ed?logo=docker&logoColor=white">
  <a href="LICENSE"><img alt="Lizenz: MIT" src="https://img.shields.io/badge/Lizenz-MIT-green"></a>
</p>

---

Ausfallnix überwacht Server, Dienste und Netzwerkgeräte: Ping, HTTP, TCP, DNS, TLS-Zertifikate, MySQL, Mail und SNMP.
Gruppen, Geräte und Sensoren sind Baumartig organisiert, Einstellungen vererben sich nach unten. Alles lässt sich
über eine REST-API steuern oder alternativ über  die eingebaute Weboberfläche. Die Idee ist bewusst einfach gehalten: ein Binary, eine Datenbank, keine Probes, keine Mandanten. Gedacht für bis zu 10000 Sensoren.

<p align="center">
  <a href="docs/screenshots/uebersicht.webp"><img src="docs/screenshots/uebersicht.webp" alt="Übersicht: Kennzahlen, Problemliste, letzte Statuswechsel und Kachelkarte aller Sensoren" width="900"></a>
</p>

<p align="center">
  <a href="docs/screenshots/gruppe.webp"><img src="docs/screenshots/gruppe.webp" alt="Gruppenansicht: Kachelkarte und Liste der Geräte und Untergruppen mit Statusverteilung" width="49%"></a>
  <a href="docs/screenshots/sensor.webp"><img src="docs/screenshots/sensor.webp" alt="Sensoransicht: Statusverlauf, Messwerte als Diagramm, Kanäle und Limits" width="49%"></a>
</p>

## Sensortypen

| Typ | Misst |
|---|---|
| `ping` | Antwortzeit (Ø/min/max), Paketverlust |
| `http` | Antwortzeit, Grösse, Statuscode; optional Keyword, Header, Body, Redirects |
| `tcp` | Verbindungsaufbau zu einem Port |
| `dns` | Antwortzeit, Records, erwartete Werte |
| `ssl_cert` | Tage bis zum Ablauf, Handshake, Kette und Hostname |
| `mysql` | Login- und Abfragezeit, erwartetes Ergebnis |
| `mssql` | Login (SQL-Login) an Microsoft SQL Server |
| `smtp`, `imap`, `pop3` | Antwortzeit, TLS/STARTTLS, optional mit Login |
| `snmp_traffic`, `snmp_cpu`, `snmp_storage`, `snmp_uptime` | Interface-Traffic und -Auslastung, CPU, Speicher/Disks, Uptime |
| `snmp_custom` | beliebige OIDs, absolut oder als Rate |
| `heartbeat` | Push: Sekunden seit dem letzten Signal eines Jobs; down, wenn es ausbleibt oder der Job einen Fehler meldet |
| `system` | Ausfallnix selbst: freier Platz auf der Festplatte, CPU-Last (Mittel über das Intervall), Grösse der Datenbank |

### Heartbeat (Push)

Für Cronjobs, Backups und Systeme, die Ausfallnix nicht selbst erreichen kann: Der Job meldet sich, und der Sensor
geht auf *Down*, wenn die Meldung ausbleibt. Sensor vom Typ `heartbeat` anlegen und `max_age_seconds` etwas grösser
wählen als den Abstand der Läufe (stündlicher Job: z.B. `3900`). Die Sensoransicht zeigt danach die URL mit dem
erzeugten Token.

```bash
if /usr/local/bin/backup.sh; then
  curl -fsS https://monitor.example.com/heartbeat/<token>
else
  curl -fsS "https://monitor.example.com/heartbeat/<token>/fail?msg=exit+$?"
fi
```

- `GET` oder `POST` auf `/heartbeat/<token>` meldet Erfolg, `/heartbeat/<token>/fail` einen Fehler. Eine kurze Meldung
  geht per `?msg=…` oder als Request-Body mit (höchstens 200 Zeichen).
- Die URL braucht keinen API-Key: das Token ist das Geheimnis. Wer die Sensor-Config lesen darf, sieht es.
- Vor dem ersten Heartbeat wartet der Sensor `max_age_seconds` ab, bevor er auf *Down* geht.
- Geprüft wird im Intervall des Sensors; *Wiederholungen* gelten wie bei anderen Sensoren (für sofortiges *Down*
  auf `0` setzen).

### Ausfallnix-System

Überwacht den Server, auf dem Ausfallnix läuft. Den Sensor auf einem beliebigen Gerät anlegen (z.B. «Ausfallnix»),
der Host des Geräts wird nicht verwendet.

| Kanal | Misst |
|---|---|
| `disk_free_percent`, `disk_free_bytes` | Freier Platz auf dem Dateisystem von `path` (Standard `/`), Standard-Limits 15 % (Warnung) und 5 % (Fehler) |
| `cpu_load` | CPU-Last des Rechners, gemittelt über das Intervall des Sensors |
| `db_size` | Grösse der eigenen Datenbank |

- Unter Docker gilt die CPU-Last für den ganzen Rechner (bzw. die VM von Docker Desktop), die Festplatte für den
  Container. Bei docker-compose auf einem Rechner liegt das DB-Volume auf derselben Platte. Läuft die Datenbank
  anderswo, das Volume nur lesend einbinden (z.B. `dbdata:/dbdata:ro`) und `path` auf `/dbdata` setzen.
- Fällt Ausfallnix ganz aus, kann der Sensor das nicht melden: dafür eine zweite Instanz oder einen externen
  Dienst das öffentliche `/health` abfragen lassen.

## Schnellstart

Voraussetzung: Docker mit Compose.

```bash
git clone https://github.com/philipplive/ausfallnix.git && cd ausfallnix
cp .env.example .env      # BOOTSTRAP_API_KEY und POSTGRES_PASSWORD setzen
docker compose up -d --build
curl localhost:8080/health
```

Die Weboberfläche läuft danach auf **http://localhost:8080**. Angemeldet wird mit dem Wert von `BOOTSTRAP_API_KEY`.
Die Datenbank-Migrationen laufen beim Start automatisch.

> [!IMPORTANT]
> Der Port ist standardmässig nur auf `127.0.0.1` freigegeben. Für Zugriff aus dem Netz `LISTEN_BIND` in `.env` auf
> eine interne IP setzen oder – besser – einen Reverse Proxy mit HTTPS davorschalten.

## Erste Schritte

1. **Persönlichen Key anlegen:** In der Weboberfläche unter *API-Keys* einen Admin-Key für dich erstellen, damit
   neu anmelden und den Key `bootstrap` widerrufen. Für Integrationen (z.B. Grafana) eigene Keys mit Rolle `read`.
2. **Geräte anlegen:** über *Gerät hinzufügen* (optional gleich mit Ping-Sensor als Master-Sensor) oder per Import:

   ```bash
   curl -H "Authorization: Bearer <key>" -H 'Content-Type: application/json' \
     localhost:8080/api/v1/import -d '{
       "groups": [{ "name": "Webserver", "settings": { "interval_seconds": 60 },
         "devices": [{ "name": "web1", "host": "web1.example.com", "master_sensor": "Ping",
           "sensors": [
             { "name": "Ping", "sensor_type": "ping" },
             { "name": "HTTPS", "sensor_type": "http", "config": { "url": "https://{host}/" } },
             { "name": "Zertifikat", "sensor_type": "ssl_cert" }
           ] }] }] }'
   ```

3. **SNMP-Geräte:** Zugangsdaten einmal an der Gruppe hinterlegen (`settings.snmp`), dann auf dem Gerät
   *SNMP-Discovery* ausführen.
4. **Benachrichtigungen:** Unter *Benachrichtigungen* einen Webhook anlegen, mit *Testen* prüfen und eine Regel erstellen
   (z.B. Root-Gruppe, Status *Down*, 2 Minuten Verzögerung)

## REST-API

Alles, was die Weboberfläche kann, geht auch über die API unter `/api/v1`. Jeder Request braucht einen API-Key
(`Authorization: Bearer <key>` oder Header `X-API-Key`); die Rollen `read`, `write` und `admin` legen fest, was er darf.

Die vollständige Beschreibung aller Routen mit Parametern, Antworten und nötiger Rolle liefert Ausfallnix selbst als
OpenAPI-Dokument (Version 3.1):

```bash
curl -H "Authorization: Bearer <key>" localhost:8080/api/v1/openapi.json -o openapi.json
```

Die Datei lässt sich in Postman, Bruno oder Insomnia importieren, auf [editor.swagger.io](https://editor.swagger.io)
ansehen oder mit `openapi-generator` in einen Client übersetzen. Sie entsteht aus dem Code der Routen und passt
damit immer zur laufenden Version.

## Konfiguration

Umgebungsvariablen, bei Docker Compose in `.env`:

| Variable | Standard | Bedeutung |
|---|---|---|
| `BOOTSTRAP_API_KEY` | – (Pflicht) | Admin-Key für die Erstanmeldung, mindestens 24 zufällige Zeichen (`openssl rand -hex 32`) |
| `POSTGRES_PASSWORD` | – (Pflicht) | Passwort der Datenbank (wirkt beim ersten Start) |
| `LISTEN_BIND` / `LISTEN_PORT` | `127.0.0.1` / `8080` | Adresse und Port auf dem Host |
| `MAX_CONCURRENT_CHECKS` | `500` | Gleichzeitig laufende Checks |
| `DB_MAX_CONNECTIONS` | `20` | Grösse des Datenbank-Pools |
| `UI_ENABLED` | `true` | Weboberfläche ein/aus |
| `UI_READ_ONLY` | `false` | Weboberfläche nur lesend, unabhängig vom Key |
| `UI_AUTH` | `key` | `key` = Login mit API-Key, `none` = ohne Login (nur Entwicklung) |
| `RUST_LOG` | `info,sqlx=warn` | Log-Level |

## Architektur

```mermaid
flowchart LR
  B[Browser] -- "Snapshot, Live-Deltas (SSE)" --> A
  C[REST-Clients] -- "API-Key" --> A
  subgraph Ausfallnix [ausfallnix · ein Binary]
    A[axum: REST-API + UI]
    E[Engine: Topologie im Speicher, Scheduler, Checks]
    W[Writer: gebündelte Inserts]
    A <--> E
    E --> W
  end
  E -- "Ping, HTTP, SNMP, …" --> T[(Ziele)]
  W --> D[(PostgreSQL 17 + TimescaleDB)]
  A --> D
```

- **Rust** (tokio, axum, sqlx), **PostgreSQL 17** mit **TimescaleDB**, Weboberfläche mit **Svelte 5** und **uPlot**.
- Die gesamte Konfiguration und der aktuelle Status liegen im Speicher der Engine; REST-API und Weboberfläche lesen
  daraus und zeigen immer denselben Stand. Änderungen werden entprellt nachgeladen, ohne laufende Checks zu stören.
- Die Weboberfläche ist ins Binary eingebettet; das Docker-Image braucht weder Node noch eine Rust-Toolchain.


## Lizenz

[MIT](LICENSE) © 2026 PhilippLive
