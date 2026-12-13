//! Ausfallnix selbst (Typ `system`): freier Platz auf der Festplatte, CPU-Last des Rechners und
//! Grösse der Datenbank. Gemessen wird der Server, auf dem Ausfallnix läuft; der Host des Geräts
//! spielt keine Rolle.
//!
//! Die CPU-Last kommt aus dem Systemmonitor der Seite «Health» ([`crate::sysmon`]), der alle
//! 2 Sekunden misst. Der Sensor merkt sich die fortlaufende Summe vom letzten Lauf und liefert den
//! Mittelwert über sein Intervall, nicht nur die letzte Stichprobe. Beim ersten Lauf (nach einem
//! Neustart oder einer Änderung der Config) gibt es keinen Vorgänger: dann zählt die letzte Messung.
//!
//! Die Festplatte ist die des Ausfallnix-Prozesses (unter Docker die des Containers). Bei
//! docker-compose auf einem Rechner liegen Container und DB-Volume auf derselben Platte; sonst
//! lässt sich über `path` ein anderes Dateisystem messen, z.B. ein nur lesend eingebundenes DB-Volume.

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde::Deserialize;
use sqlx::PgPool;

use super::snmp::{fmt_bytes, round2};
use super::{ChannelSpec, ChannelValue, Limits, Outcome};
use crate::sysmon::{self, CpuTotals, DiskUsage};

const DISK_FREE_PCT: ChannelSpec = ChannelSpec::with_limits("disk_free_percent", "Festplatte frei", Some("%"), true, Limits {
    enabled: true,
    max_error: None,
    max_warning: None,
    min_warning: Some(15.0),
    min_error: Some(5.0),
    message: None,
});
const DISK_FREE_BYTES: ChannelSpec = ChannelSpec::new("disk_free_bytes", "Festplatte frei", Some("bytes"), false);
const CPU_LOAD: ChannelSpec = ChannelSpec::new("cpu_load", "CPU-Last", Some("%"), false);
const DB_SIZE: ChannelSpec = ChannelSpec::new("db_size", "Grösse Datenbank", Some("bytes"), false);
pub(super) const CHANNELS: &[ChannelSpec] = &[DISK_FREE_PCT, DISK_FREE_BYTES, CPU_LOAD, DB_SIZE];

static POOL: OnceLock<PgPool> = OnceLock::new();

/// Gibt dem Sensor Zugriff auf die eigene Datenbank. Einmal beim Start aufrufen, vor der Engine.
pub fn init(pool: PgPool) {
    let _ = POOL.set(pool);
}

fn default_path() -> String {
    "/".into()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Ein Pfad auf dem Dateisystem, dessen freier Platz gemessen wird
    #[serde(default = "default_path")]
    path: String,
}

pub struct SystemProbe {
    path: PathBuf,
    timeout: Duration,
    /// Summe der CPU-Messungen beim letzten Lauf
    cpu_prev: Mutex<Option<CpuTotals>>,
}

impl SystemProbe {
    pub fn new(cfg: Config, timeout: Duration) -> Result<Self, String> {
        let path = cfg.path.trim();
        if !path.starts_with('/') {
            return Err("path muss ein absoluter Pfad sein (z.B. /)".into());
        }
        Ok(Self { path: PathBuf::from(path), timeout, cpu_prev: Mutex::new(None) })
    }

    pub async fn run(&self) -> Outcome {
        let path = self.path.clone();
        let disk = match tokio::time::timeout(self.timeout, tokio::task::spawn_blocking(move || sysmon::disk_usage(&path))).await {
            Ok(Ok(Ok(u))) => Ok(u),
            Ok(Ok(Err(e))) => Err(io_message(&e)),
            Ok(Err(e)) => Err(format!("Messung abgebrochen: {e}")),
            Err(_) => Err("Zeitüberschreitung".into()),
        };
        let cpu = sysmon::global().and_then(|m| self.cpu_mean(m));
        let db = match POOL.get() {
            None => Err("keine Verbindung eingerichtet".into()),
            Some(pool) => {
                let q = sqlx::query_scalar::<_, i64>("SELECT pg_database_size(current_database())").fetch_one(pool);
                match tokio::time::timeout(self.timeout, q).await {
                    Ok(Ok(size)) => Ok(size),
                    Ok(Err(e)) => Err(e.to_string()),
                    Err(_) => Err("Zeitüberschreitung".into()),
                }
            }
        };
        evaluate(&self.path.to_string_lossy(), disk, cpu, db)
    }

    /// Mittlere CPU-Last seit dem letzten Lauf, ersatzweise die letzte Messung
    fn cpu_mean(&self, mon: &sysmon::SysMon) -> Option<f64> {
        let now = mon.cpu_totals();
        let prev = self.cpu_prev.lock().unwrap().replace(now);
        prev.and_then(|p| now.mean_since(&p)).or_else(|| mon.cpu().usage_percent.map(f64::from))
    }
}

fn io_message(e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::NotFound => "Pfad nicht gefunden".into(),
        std::io::ErrorKind::PermissionDenied => "keine Berechtigung".into(),
        _ => e.to_string(),
    }
}

fn evaluate(path: &str, disk: Result<DiskUsage, String>, cpu: Option<f64>, db: Result<i64, String>) -> Outcome {
    let mut values = Vec::new();
    let mut parts = Vec::new();
    let mut problems = Vec::new();
    match disk {
        Ok(u) => {
            let pct = round2(u.free_percent);
            values.push(ChannelValue { spec: DISK_FREE_PCT, value: pct });
            values.push(ChannelValue { spec: DISK_FREE_BYTES, value: u.free_bytes as f64 });
            parts.push(format!("Festplatte {path}: {} von {} frei ({pct} %)", fmt_bytes(u.free_bytes as f64), fmt_bytes(u.total_bytes as f64)));
        }
        Err(e) => problems.push(format!("Festplatte {path}: {e}")),
    }
    if let Some(c) = cpu {
        let c = round2(c);
        values.push(ChannelValue { spec: CPU_LOAD, value: c });
        parts.push(format!("CPU {c:.0} %"));
    }
    match db {
        Ok(size) => {
            values.push(ChannelValue { spec: DB_SIZE, value: size as f64 });
            parts.push(format!("Datenbank {}", fmt_bytes(size as f64)));
        }
        Err(e) => problems.push(format!("Datenbank: {e}")),
    }
    if problems.is_empty() { Outcome::up(parts.join(" · "), values) } else { Outcome::down_with(problems.join("; "), values) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn usage() -> DiskUsage {
        DiskUsage { total_bytes: 50_000_000_000, free_bytes: 12_500_000_000, used_bytes: 37_500_000_000, free_percent: 25.0 }
    }

    #[test]
    fn config() {
        let p = SystemProbe::new(serde_json::from_value(json!({})).unwrap(), Duration::from_secs(5)).unwrap();
        assert_eq!(p.path, PathBuf::from("/"));
        let p = SystemProbe::new(serde_json::from_value(json!({ "path": " /dbdata " })).unwrap(), Duration::from_secs(5)).unwrap();
        assert_eq!(p.path, PathBuf::from("/dbdata"));
        assert!(SystemProbe::new(serde_json::from_value(json!({ "path": "data" })).unwrap(), Duration::from_secs(5)).is_err());
        assert!(serde_json::from_value::<Config>(json!({ "pfad": "/" })).is_err());
    }

    #[test]
    fn alle_werte() {
        let o = evaluate("/", Ok(usage()), Some(7.25), Ok(1_200_000_000));
        assert!(o.ok);
        assert_eq!(o.message, "Festplatte /: 12.50 GB von 50.00 GB frei (25 %) · CPU 7 % · Datenbank 1.20 GB");
        let v: Vec<_> = o.values.iter().map(|v| (v.spec.key.as_ref(), v.value)).collect();
        assert_eq!(v, [("disk_free_percent", 25.0), ("disk_free_bytes", 12_500_000_000.0), ("cpu_load", 7.25), ("db_size", 1_200_000_000.0)]);
    }

    #[test]
    fn fehler_machen_down_und_behalten_die_uebrigen_werte() {
        let o = evaluate("/dbdata", Err("Pfad nicht gefunden".into()), Some(3.0), Ok(1000));
        assert!(!o.ok);
        assert_eq!(o.message, "Festplatte /dbdata: Pfad nicht gefunden");
        assert_eq!(o.values.len(), 2);

        let o = evaluate("/", Ok(usage()), None, Err("Zeitüberschreitung".into()));
        assert!(!o.ok);
        assert_eq!(o.message, "Datenbank: Zeitüberschreitung");
        assert_eq!(o.values.len(), 2);
    }

    #[test]
    fn ohne_cpu_messung_kein_cpu_wert() {
        // Direkt nach dem Start liegt noch keine CPU-Messung vor
        let o = evaluate("/", Ok(usage()), None, Ok(1000));
        assert!(o.ok);
        assert!(o.values.iter().all(|v| v.spec.key != "cpu_load"));
    }
}
