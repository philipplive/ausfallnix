//! MySQL/MariaDB: Anmeldung mit Benutzer/Passwort an einer Datenbank, optional eine Abfrage.

use std::str::FromStr;
use std::time::{Duration, Instant};

use serde::Deserialize;
use sqlx::mysql::{MySqlConnectOptions, MySqlSslMode};
use sqlx::{Column, ConnectOptions, Connection, Row, TypeInfo, ValueRef};

use super::{ChannelSpec, ChannelValue, Outcome, ms};

const CONNECT_TIME: ChannelSpec = ChannelSpec::new("connect_time", "Verbindung + Login", Some("ms"), true);
const QUERY_TIME: ChannelSpec = ChannelSpec::new("query_time", "Abfrage", Some("ms"), false);
pub(super) const CHANNELS: &[ChannelSpec] = &[CONNECT_TIME, QUERY_TIME];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "default_port")]
    port: u16,
    username: String,
    #[serde(default)]
    password: String,
    database: Option<String>,
    /// disabled | preferred | required | verify_ca | verify_identity
    #[serde(default = "default_ssl")]
    ssl_mode: String,
    /// Standard: SELECT 1
    query: Option<String>,
    /// Text, der im ersten Feld der ersten Ergebniszeile vorkommen muss
    expected: Option<String>,
}

fn default_port() -> u16 {
    3306
}
fn default_ssl() -> String {
    "preferred".into()
}

pub struct Mysql {
    opts: MySqlConnectOptions,
    host: String,
    port: u16,
    /// Bei verify_identity braucht TLS den Hostnamen; dann löst sqlx selbst auf
    resolve_self: bool,
    query: String,
    expected: Option<String>,
    timeout: Duration,
}

impl Mysql {
    pub fn new(cfg: Config, host: &str, timeout: Duration) -> Result<Self, String> {
        if cfg.username.trim().is_empty() {
            return Err("username darf nicht leer sein".into());
        }
        let ssl = MySqlSslMode::from_str(&cfg.ssl_mode.replace('_', "-")).map_err(|_| {
            format!("ssl_mode muss disabled, preferred, required, verify_ca oder verify_identity sein (erhalten: '{}')", cfg.ssl_mode)
        })?;
        let mut opts = MySqlConnectOptions::new()
            .host(host)
            .port(cfg.port)
            .username(&cfg.username)
            .password(&cfg.password)
            .ssl_mode(ssl)
            .disable_statement_logging();
        if let Some(db) = cfg.database.as_deref().filter(|d| !d.is_empty()) {
            opts = opts.database(db);
        }
        let query = cfg.query.filter(|q| !q.trim().is_empty()).unwrap_or_else(|| "SELECT 1".into());
        Ok(Self {
            opts,
            host: host.to_string(),
            port: cfg.port,
            resolve_self: !matches!(ssl, MySqlSslMode::VerifyIdentity),
            query,
            expected: cfg.expected.filter(|e| !e.is_empty()),
            timeout,
        })
    }

    pub async fn run(&self) -> Outcome {
        match tokio::time::timeout(self.timeout, self.check()).await {
            Ok(o) => o,
            Err(_) => Outcome::down("Zeitüberschreitung"),
        }
    }

    async fn check(&self) -> Outcome {
        let start = Instant::now();
        // Asynchron auflösen (sqlx würde getaddrinfo im Blocking-Pool aufrufen)
        let opts = if self.resolve_self {
            match super::net::resolve_one(&self.host, self.port).await {
                Ok(a) => self.opts.clone().host(&a.ip().to_string()),
                Err(e) => return Outcome::down(e),
            }
        } else {
            self.opts.clone()
        };
        let mut conn = match opts.connect().await {
            Ok(c) => c,
            Err(e) => return Outcome::down(describe(&e)),
        };
        let connect = ms(start.elapsed());
        let mut values = vec![ChannelValue { spec: CONNECT_TIME, value: connect }];

        let q = Instant::now();
        let row = sqlx::query(&self.query).fetch_optional(&mut conn).await;
        let query_ms = ms(q.elapsed());
        let _ = conn.close().await;
        let row = match row {
            Ok(r) => r,
            Err(e) => return Outcome::down_with(format!("Abfrage fehlgeschlagen: {}", describe(&e)), values),
        };
        values.push(ChannelValue { spec: QUERY_TIME, value: query_ms });

        let first = row.as_ref().and_then(first_value);
        if let Some(exp) = &self.expected {
            match &first {
                Some(v) if v.contains(exp.as_str()) => {}
                Some(v) => return Outcome::down_with(format!("erwartet '{exp}', erhalten '{}'", truncate(v)), values),
                None => return Outcome::down_with(format!("erwartet '{exp}', Abfrage lieferte keinen Wert"), values),
            }
        }
        let result = first.map(|v| format!(" → {}", truncate(&v))).unwrap_or_default();
        Outcome::up(format!("Anmeldung ok ({connect:.0} ms), Abfrage {query_ms:.0} ms{result}"), values)
    }
}

/// Erstes Feld der Zeile als Text (unabhängig vom Spaltentyp).
fn first_value(row: &sqlx::mysql::MySqlRow) -> Option<String> {
    if row.columns().is_empty() {
        return None;
    }
    let raw = row.try_get_raw(0).ok()?;
    if raw.is_null() {
        return Some("NULL".into());
    }
    let ty = row.column(0).type_info().name().to_uppercase();
    if ty.contains("INT") {
        row.try_get::<i64, _>(0).map(|v| v.to_string()).or_else(|_| row.try_get::<u64, _>(0).map(|v| v.to_string())).ok()
    } else if ty.contains("DOUBLE") || ty.contains("FLOAT") {
        row.try_get::<f64, _>(0).map(|v| v.to_string()).ok()
    } else {
        row.try_get::<String, _>(0)
            .or_else(|_| row.try_get::<Vec<u8>, _>(0).map(|b| String::from_utf8_lossy(&b).into_owned()))
            .ok()
    }
}

fn truncate(s: &str) -> String {
    if s.chars().count() > 80 { format!("{}…", s.chars().take(80).collect::<String>()) } else { s.to_string() }
}

fn describe(e: &sqlx::Error) -> String {
    match e {
        sqlx::Error::Database(d) => d.message().to_string(),
        sqlx::Error::Io(io) => io.to_string(),
        sqlx::Error::Tls(t) => format!("TLS: {t}"),
        other => other.to_string(),
    }
}
