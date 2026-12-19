//! Sensor-Implementierungen. Jeder Typ hat eine eigene Config (JSON, `deny_unknown_fields`)
//! und liefert ein [`Outcome`] mit beliebig vielen Kanälen.

mod dns;
pub mod heartbeat;
mod http;
mod mail;
mod mssql;
mod mysql;
pub mod net;
mod ping;
pub mod snmp;
mod ssl;
pub mod system;
mod tcp;

use std::borrow::Cow;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::models::Settings;

/// Limits eines Kanals: über `max_*` bzw. unter `min_*` wird der Sensor `warning` oder `down`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, utoipa::ToSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    pub enabled: bool,
    pub max_error: Option<f64>,
    pub max_warning: Option<f64>,
    pub min_warning: Option<f64>,
    pub min_error: Option<f64>,
    /// Eigene Meldung statt der erzeugten
    pub message: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ChannelSpec {
    pub key: Cow<'static, str>,
    pub name: Cow<'static, str>,
    pub unit: Option<Cow<'static, str>>,
    pub primary: bool,
    pub default_limits: Option<Limits>,
}

impl ChannelSpec {
    pub const fn new(key: &'static str, name: &'static str, unit: Option<&'static str>, primary: bool) -> Self {
        let unit = match unit {
            Some(u) => Some(Cow::Borrowed(u)),
            None => None,
        };
        Self { key: Cow::Borrowed(key), name: Cow::Borrowed(name), unit, primary, default_limits: None }
    }

    pub const fn with_limits(
        key: &'static str,
        name: &'static str,
        unit: Option<&'static str>,
        primary: bool,
        limits: Limits,
    ) -> Self {
        let unit = match unit {
            Some(u) => Some(Cow::Borrowed(u)),
            None => None,
        };
        Self { key: Cow::Borrowed(key), name: Cow::Borrowed(name), unit, primary, default_limits: Some(limits) }
    }
}

#[derive(Debug, Clone)]
pub struct ChannelValue {
    pub spec: ChannelSpec,
    pub value: f64,
}

#[derive(Debug, Clone)]
pub struct Outcome {
    pub ok: bool,
    pub message: String,
    pub values: Vec<ChannelValue>,
}

impl Outcome {
    pub fn up(message: impl Into<String>, values: Vec<ChannelValue>) -> Self {
        Self { ok: true, message: message.into(), values }
    }

    pub fn down(message: impl Into<String>) -> Self {
        Self { ok: false, message: message.into(), values: Vec::new() }
    }

    pub fn down_with(message: impl Into<String>, values: Vec<ChannelValue>) -> Self {
        Self { ok: false, message: message.into(), values }
    }
}

pub enum Probe {
    Ping(ping::Ping),
    Http(http::Http),
    Tcp(tcp::Tcp),
    Dns(dns::Dns),
    Ssl(ssl::Ssl),
    Snmp(snmp::SnmpProbe),
    Mysql(mysql::Mysql),
    Mssql(mssql::Mssql),
    Mail(mail::Mail),
    Heartbeat(heartbeat::Heartbeat),
    System(system::SystemProbe),
}

impl Probe {
    pub fn build(sensor_type: &str, config: &Value, host: &str, settings: &Settings) -> Result<Probe, String> {
        let timeout = settings.timeout;
        // Platzhalter {host} in allen String-Werten der Config ersetzen
        let config = expand(config, host);
        fn parse<T: serde::de::DeserializeOwned>(v: Value) -> Result<T, String> {
            serde_json::from_value(v).map_err(|e| format!("Ungültige Konfiguration: {e}"))
        }
        Ok(match sensor_type {
            "ping" => Probe::Ping(ping::Ping::new(parse(config)?, host, timeout)?),
            "http" => Probe::Http(http::Http::new(parse(config)?, host, timeout)?),
            "tcp" => Probe::Tcp(tcp::Tcp::new(parse(config)?, host, timeout)?),
            "dns" => Probe::Dns(dns::Dns::new(parse(config)?, host, timeout)?),
            "ssl_cert" => Probe::Ssl(ssl::Ssl::new(parse(config)?, host, timeout)?),
            "mysql" => Probe::Mysql(mysql::Mysql::new(parse(config)?, host, timeout)?),
            "mssql" => Probe::Mssql(mssql::Mssql::new(parse(config)?, host, timeout)?),
            "smtp" => Probe::Mail(mail::Mail::new(mail::Proto::Smtp, parse(config)?, host, timeout)?),
            "imap" => Probe::Mail(mail::Mail::new(mail::Proto::Imap, parse(config)?, host, timeout)?),
            "pop3" => Probe::Mail(mail::Mail::new(mail::Proto::Pop3, parse(config)?, host, timeout)?),
            "heartbeat" => Probe::Heartbeat(heartbeat::Heartbeat::new(parse(config)?)?),
            "system" => Probe::System(system::SystemProbe::new(parse(config)?, timeout)?),
            t if t.starts_with("snmp_") => Probe::Snmp(snmp::SnmpProbe::new(t, config, host, settings)?),
            other => return Err(format!("Unbekannter Sensortyp '{other}'")),
        })
    }

    pub async fn run(&self) -> Outcome {
        match self {
            Probe::Ping(p) => p.run().await,
            Probe::Http(p) => p.run().await,
            Probe::Tcp(p) => p.run().await,
            Probe::Dns(p) => p.run().await,
            Probe::Ssl(p) => p.run().await,
            Probe::Snmp(p) => p.run().await,
            Probe::Mysql(p) => p.run().await,
            Probe::Mssql(p) => p.run().await,
            Probe::Mail(p) => p.run().await,
            Probe::Heartbeat(p) => p.run().await,
            Probe::System(p) => p.run().await,
        }
    }
}

/// Prüft Typ und Config, ohne etwas auszuführen.
/// Kanäle, die ein Sensortyp immer liefert. Sie werden schon beim Laden der Konfiguration angelegt,
/// damit Limits gesetzt werden können, bevor der Sensor zum ersten Mal gemessen hat (z.B. pausiert).
/// `snmp_custom` hat konfigurationsabhängige Kanäle; die entstehen erst mit dem ersten Messwert.
pub fn declared_channels(sensor_type: &str) -> &'static [ChannelSpec] {
    match sensor_type {
        "ping" => ping::CHANNELS,
        "http" => http::CHANNELS,
        "tcp" => tcp::CHANNELS,
        "dns" => dns::CHANNELS,
        "ssl_cert" => ssl::CHANNELS,
        "mysql" => mysql::CHANNELS,
        "mssql" => mssql::CHANNELS,
        "smtp" | "imap" | "pop3" => mail::CHANNELS,
        "heartbeat" => heartbeat::CHANNELS,
        "system" => system::CHANNELS,
        "snmp_traffic" => snmp::TRAFFIC_CHANNELS,
        "snmp_cpu" => snmp::CPU_CHANNELS,
        "snmp_storage" => snmp::STORAGE_CHANNELS,
        "snmp_uptime" => snmp::UPTIME_CHANNELS,
        _ => &[],
    }
}

/// Alle Sensortypen mit festen Kanälen (für das Anlegen in einem Rutsch)
pub const TYPES_WITH_DECLARED_CHANNELS: &[&str] = &[
    "ping", "http", "tcp", "dns", "ssl_cert", "mysql", "mssql", "smtp", "imap", "pop3", "heartbeat", "system",
    "snmp_traffic", "snmp_cpu", "snmp_storage", "snmp_uptime",
];

/// Ergänzt Config-Werte, die der Server erzeugt (Token eines Heartbeat-Sensors). Vor [`validate`] aufrufen.
/// `stored`: die bisherige Config, wenn ein bestehender Sensor geändert wird.
pub fn prepare(sensor_type: &str, config: &mut Value, stored: Option<&Value>) {
    if sensor_type == "heartbeat" {
        heartbeat::ensure_token(config, stored);
    }
}

pub fn validate(sensor_type: &str, config: &Value) -> Result<(), String> {
    Probe::build(sensor_type, config, "example.invalid", &Settings::default()).map(|_| ())
}

fn expand(v: &Value, host: &str) -> Value {
    match v {
        Value::String(s) => Value::String(s.replace("{host}", host)),
        Value::Array(a) => Value::Array(a.iter().map(|x| expand(x, host)).collect()),
        Value::Object(o) => Value::Object(o.iter().map(|(k, x)| (k.clone(), expand(x, host))).collect()),
        other => other.clone(),
    }
}

pub fn ms(d: Duration) -> f64 {
    (d.as_secs_f64() * 1000.0 * 100.0).round() / 100.0
}

/// Rundet auf zwei Nachkommastellen (für Kanalwerte)
fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// Bytes für Statusmeldungen (dezimal: MB, GB, TB)
fn fmt_bytes(b: f64) -> String {
    match b {
        x if x >= 1e12 => format!("{:.2} TB", x / 1e12),
        x if x >= 1e9 => format!("{:.2} GB", x / 1e9),
        x if x >= 1e6 => format!("{:.1} MB", x / 1e6),
        x => format!("{x:.0} B"),
    }
}

/// Beschreibung der verfügbaren Sensortypen für `GET /api/v1/sensor-types`.
pub fn catalog() -> Value {
    json!([
        {
            "type": "ping",
            "description": "ICMP-Echo. Kanäle: ping_time (ms), ping_min, ping_max, packet_loss (%)",
            "config": { "count": "Anzahl Pakete (Standard 3)" }
        },
        {
            "type": "http",
            "description": "HTTP(S)-Request. Kanäle: response_time (ms), bytes, status_code (HTTP-Statuscode)",
            "config": {
                "url": "Standard http://{host}/",
                "method": "GET|HEAD|POST|... (Standard GET)",
                "expected_status": "Liste erlaubter Statuscodes (Standard 200-399)",
                "keyword": "Text muss in der Antwort vorkommen",
                "keyword_absent": "Text darf nicht vorkommen",
                "verify_tls": "Standard true",
                "follow_redirects": "Standard true",
                "headers": "Objekt mit zusätzlichen Headern",
                "body": "Request-Body"
            }
        },
        {
            "type": "tcp",
            "description": "TCP-Verbindungsaufbau. Kanal: connect_time (ms)",
            "config": { "port": "Pflicht" }
        },
        {
            "type": "dns",
            "description": "DNS-Auflösung. Kanäle: response_time (ms), records",
            "config": {
                "name": "Standard {host}",
                "record_type": "A|AAAA|CNAME|MX|TXT|NS|... (Standard A)",
                "server": "optional, IP[:Port] des Nameservers (Standard: System-Resolver)",
                "expected": "optional, Wert muss in der Antwort vorkommen"
            }
        },
        {
            "type": "ssl_cert",
            "description": "TLS-Zertifikat. Kanäle: days_remaining (Limits 30/7 Tage), handshake_time (ms)",
            "config": {
                "port": "Standard 443",
                "sni": "Standard {host}",
                "verify_hostname": "Standard true",
                "verify_chain": "Standard true"
            }
        },
        {
            "type": "mysql",
            "description": "MySQL/MariaDB: Anmeldung an einer Datenbank, optional eine Abfrage. Kanäle: connect_time (Verbindung + Login, ms), query_time (ms)",
            "config": {
                "username": "Pflicht",
                "password": "Passwort",
                "database": "optional, Datenbank für den Login",
                "port": "Standard 3306",
                "ssl_mode": "disabled|preferred|required|verify_ca|verify_identity (Standard preferred)",
                "query": "optional, Standard SELECT 1",
                "expected": "optional, Text muss im ersten Feld der ersten Zeile vorkommen"
            }
        },
        {
            "type": "mssql",
            "description": "Microsoft SQL Server: prüft, ob die Anmeldung mit SQL-Login funktioniert. Kanal: connect_time (Verbindung + Login, ms)",
            "config": {
                "username": "Pflicht (SQL-Login, keine Windows-Anmeldung)",
                "password": "Passwort",
                "database": "optional, Login muss Zugriff auf diese Datenbank haben",
                "port": "Standard 1433",
                "encryption": "required|login|none (Standard required; login = nur die Anmeldung verschlüsselt)",
                "verify_tls": "Standard true; false für selbstsignierte Zertifikate"
            }
        },
        {
            "type": "smtp",
            "description": "SMTP: Begrüssung (220), EHLO, optional STARTTLS und AUTH PLAIN. Kanäle: response_time (ms), connect_time (ms)",
            "config": {
                "tls": "none|starttls|tls (Standard none)",
                "port": "Standard 25 (starttls: 587, tls: 465)",
                "verify_tls": "Standard true",
                "username": "optional, Login testen",
                "password": "Passwort für den Login",
                "expect_banner": "optional, Text muss in der Begrüssung vorkommen"
            }
        },
        {
            "type": "imap",
            "description": "IMAP: Begrüssung, optional STARTTLS und LOGIN. Kanäle: response_time (ms), connect_time (ms)",
            "config": {
                "tls": "none|starttls|tls (Standard tls)",
                "port": "Standard 993 (none/starttls: 143)",
                "verify_tls": "Standard true",
                "username": "optional, Login testen",
                "password": "Passwort für den Login",
                "expect_banner": "optional, Text muss in der Begrüssung vorkommen"
            }
        },
        {
            "type": "pop3",
            "description": "POP3: Begrüssung, optional STLS und USER/PASS. Kanäle: response_time (ms), connect_time (ms)",
            "config": {
                "tls": "none|starttls|tls (Standard tls)",
                "port": "Standard 995 (none/starttls: 110)",
                "verify_tls": "Standard true",
                "username": "optional, Login testen",
                "password": "Passwort für den Login",
                "expect_banner": "optional, Text muss in der Begrüssung vorkommen"
            }
        },
        {
            "type": "heartbeat",
            "description": "Heartbeat (Push): erwartet regelmässig einen Aufruf von /heartbeat/{token}, z.B. am Ende eines Cronjobs; /heartbeat/{token}/fail meldet einen Fehler. Kanal: age (Sekunden seit dem letzten Heartbeat)",
            "config": {
                "max_age_seconds": "Pflicht: down, wenn so viele Sekunden kein Heartbeat kam (z.B. 3900 für einen stündlichen Job)",
                "token": "leer lassen = wird erzeugt; 16-64 Zeichen aus A-Z, a-z, 0-9, - und _"
            }
        },
        {
            "type": "system",
            "description": "Ausfallnix selbst: freier Platz auf der Festplatte (Limits 15/5 %), CPU-Last des Rechners (Mittel über das Intervall), Grösse der Datenbank. Kanäle: disk_free_percent (%), disk_free_bytes, cpu_load (%), db_size. Misst den Server, auf dem Ausfallnix läuft, der Host des Geräts wird nicht verwendet. Unter Docker gilt die CPU-Last für den ganzen Rechner, die Festplatte für den Container (bei docker-compose auf einem Rechner dieselbe Platte wie die der Datenbank)",
            "config": { "path": "optional, Standard /: Pfad auf dem Dateisystem, dessen freier Platz gemessen wird (z.B. ein eingebundenes DB-Volume)" }
        },
        {
            "type": "snmp_traffic",
            "description": "Interface-Traffic (64-Bit-Zähler, Fallback 32 Bit). Kanäle: traffic_total/in/out (bit/s), utilization_in/out (%), errors_in/out, discards_in/out (#/s). Down, wenn ifOperStatus nicht up",
            "config": {
                "interface": "ifName, ifDescr oder ifAlias (exakt) – oder:",
                "if_index": "ifIndex",
                "require_oper_up": "Standard true"
            }
        },
        {
            "type": "snmp_cpu",
            "description": "CPU-Last aus HOST-RESOURCES-MIB (Fallback UCD ssCpuIdle). Kanäle: cpu_load, cpu_max (%), cores",
            "config": {}
        },
        {
            "type": "snmp_storage",
            "description": "Disk/Memory aus hrStorageTable. Kanäle: free_percent (Limits 10/5 %), free_bytes, used_bytes, total_bytes",
            "config": { "storage": "hrStorageDescr, z.B. \"/\" oder \"Physical memory\" (siehe /devices/{id}/snmp/storage)" }
        },
        {
            "type": "snmp_uptime",
            "description": "System-Uptime (hrSystemUptime, Fallback sysUpTime). Kanal: uptime (days)",
            "config": {}
        },
        {
            "type": "snmp_custom",
            "description": "Beliebige numerische OIDs, je OID ein Kanal",
            "config": {
                "channels": "[{\"oid\": \"1.3.6.1...\", \"name\": \"...\", \"unit\": \"...\", \"key\": \"optional\", \"mode\": \"absolute|delta\", \"factor\": 1.0}]"
            }
        }
    ])
}

#[cfg(test)]
mod declared_tests {
    use super::*;

    #[test]
    fn declared_channels_consistent() {
        for t in TYPES_WITH_DECLARED_CHANNELS {
            let ch = declared_channels(t);
            assert!(!ch.is_empty(), "{t}: no declared channels");
            assert_eq!(ch.iter().filter(|c| c.primary).count(), 1, "{t}: exactly one primary channel expected");
            let mut keys: Vec<_> = ch.iter().map(|c| c.key.as_ref()).collect();
            keys.sort_unstable();
            keys.dedup();
            assert_eq!(keys.len(), ch.len(), "{t}: duplicate channel keys");
        }
        assert!(declared_channels("snmp_custom").is_empty());
    }
}
