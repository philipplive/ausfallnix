//! Microsoft SQL Server: Anmeldung mit SQL-Login (Benutzer/Passwort), optional an einer bestimmten Datenbank.

use std::time::{Duration, Instant};

use serde::Deserialize;
use tiberius::{AuthMethod, Client, EncryptionLevel};
use tokio_util::compat::TokioAsyncWriteCompatExt;

use super::{ChannelSpec, ChannelValue, Outcome, ms};

const CONNECT_TIME: ChannelSpec = ChannelSpec::new("connect_time", "Verbindung + Login", Some("ms"), true);
pub(super) const CHANNELS: &[ChannelSpec] = &[CONNECT_TIME];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "default_port")]
    port: u16,
    username: String,
    #[serde(default)]
    password: String,
    /// Login schlägt fehl, wenn der Benutzer keinen Zugriff auf diese Datenbank hat
    database: Option<String>,
    /// required | login | none
    #[serde(default = "default_encryption")]
    encryption: String,
    #[serde(default = "default_true")]
    verify_tls: bool,
}

fn default_port() -> u16 {
    1433
}
fn default_encryption() -> String {
    "required".into()
}
fn default_true() -> bool {
    true
}

pub struct Mssql {
    cfg: tiberius::Config,
    host: String,
    port: u16,
    database: Option<String>,
    timeout: Duration,
}

impl Mssql {
    pub fn new(cfg: Config, host: &str, timeout: Duration) -> Result<Self, String> {
        if cfg.username.trim().is_empty() {
            return Err("username darf nicht leer sein".into());
        }
        if cfg.port == 0 {
            return Err("port darf nicht 0 sein".into());
        }
        let encryption = match cfg.encryption.as_str() {
            "required" => EncryptionLevel::Required,
            // Nur der Login-Vorgang wird verschlüsselt
            "login" => EncryptionLevel::Off,
            "none" => EncryptionLevel::NotSupported,
            other => return Err(format!("encryption muss required, login oder none sein (erhalten: '{other}')")),
        };
        let database = cfg.database.filter(|d| !d.is_empty());

        let mut c = tiberius::Config::new();
        // Der Hostname dient auch als TLS-Servername; verbunden wird zur selbst aufgelösten Adresse
        c.host(host);
        c.port(cfg.port);
        c.application_name("ausfallnix");
        c.authentication(AuthMethod::sql_server(&cfg.username, &cfg.password));
        c.encryption(encryption);
        if !cfg.verify_tls {
            c.trust_cert();
        }
        if let Some(db) = &database {
            c.database(db);
        }
        Ok(Self { cfg: c, host: host.to_string(), port: cfg.port, database, timeout })
    }

    pub async fn run(&self) -> Outcome {
        match tokio::time::timeout(self.timeout, self.check()).await {
            Ok(o) => o,
            Err(_) => Outcome::down("Zeitüberschreitung"),
        }
    }

    async fn check(&self) -> Outcome {
        let start = Instant::now();
        let tcp = match super::net::connect_tcp(&self.host, self.port).await {
            Ok(s) => s,
            Err(e) => return Outcome::down(e),
        };
        let _ = tcp.set_nodelay(true);
        // connect() kehrt erst nach Prelogin, TLS und abgeschlossenem Login zurück
        let client = match Client::connect(self.cfg.clone(), tcp.compat_write()).await {
            Ok(c) => c,
            Err(e) => return Outcome::down(describe(&e)),
        };
        let t = ms(start.elapsed());
        let _ = client.close().await;
        let db = self.database.as_deref().map(|d| format!(" auf {d}")).unwrap_or_default();
        Outcome::up(format!("Anmeldung ok{db} ({t:.0} ms)"), vec![ChannelValue { spec: CONNECT_TIME, value: t }])
    }
}

fn describe(e: &tiberius::error::Error) -> String {
    use tiberius::error::Error;
    match e {
        // z.B. 18456 "Login failed for user 'x'.", 4060 "Cannot open database ..."
        Error::Server(t) => format!("{} (Fehler {})", t.message(), t.code()),
        Error::Tls(m) => format!("TLS: {m}"),
        // Zertifikatsfehler aus rustls kommen als I/O-Fehler an
        Error::Io { message, .. } if message.contains("certificate") => {
            format!("TLS: {message} (selbstsigniertes Zertifikat? verify_tls auf false setzen)")
        }
        Error::Io { message, .. } => message.clone(),
        Error::Routing { host, port } => format!("Server leitet weiter auf {host}:{port} (nicht unterstützt)"),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn probe(cfg: serde_json::Value) -> Mssql {
        Mssql::new(serde_json::from_value(cfg).unwrap(), "127.0.0.1", Duration::from_secs(10)).unwrap()
    }

    #[test]
    fn config_validation() {
        let bad = |v| Mssql::new(serde_json::from_value(v).unwrap(), "h", Duration::from_secs(1)).is_err();
        assert!(bad(json!({"username": " "})));
        assert!(bad(json!({"username": "sa", "encryption": "maybe"})));
        assert!(bad(json!({"username": "sa", "port": 0})));
        assert!(!bad(json!({"username": "sa", "port": 14330, "encryption": "login", "verify_tls": false})));
        assert!(serde_json::from_value::<Config>(json!({"username": "sa", "query": "SELECT 1"})).is_err());
    }

    /// Braucht einen SQL Server auf 127.0.0.1:14330 (sa / Test_Pass_123!), siehe Docker-Image mssql/server.
    #[tokio::test]
    #[ignore]
    async fn live_login() {
        let ok = probe(json!({"username": "sa", "password": "Test_Pass_123!", "port": 14330, "verify_tls": false})).run().await;
        assert!(ok.ok, "{}", ok.message);
        let db = probe(json!({"username": "sa", "password": "Test_Pass_123!", "port": 14330, "verify_tls": false, "database": "nope"})).run().await;
        assert!(!db.ok);
        println!("{}", db.message);
        let wrong = probe(json!({"username": "sa", "password": "wrong", "port": 14330, "verify_tls": false})).run().await;
        assert!(!wrong.ok);
        println!("{}", wrong.message);
        let strict = probe(json!({"username": "sa", "password": "Test_Pass_123!", "port": 14330})).run().await;
        assert!(!strict.ok);
        println!("{}", strict.message);
        let plain = probe(json!({"username": "sa", "password": "Test_Pass_123!", "port": 14330, "encryption": "login", "verify_tls": false})).run().await;
        assert!(plain.ok, "{}", plain.message);
        println!("{} / {}", ok.message, plain.message);
    }
}
