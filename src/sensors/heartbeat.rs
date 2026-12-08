//! Heartbeat (Push): Der Sensor fragt nichts ab, sondern erwartet regelmässig einen Aufruf von aussen
//! (`/heartbeat/{token}`), z.B. am Ende eines Cronjobs oder Backups. Bleibt der Aufruf länger als
//! `max_age_seconds` aus oder meldet der Job einen Fehler (`/heartbeat/{token}/fail`), ist der Sensor down.
//!
//! Der letzte Heartbeat pro Token liegt im Speicher ([`record`]); die Engine lädt ihn beim Start aus der
//! Tabelle `heartbeats` und schreibt jeden neuen dorthin, damit ein Neustart keinen Fehlalarm auslöst.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::Value;

use super::{ChannelSpec, ChannelValue, Outcome};

const AGE: ChannelSpec = ChannelSpec::new("age", "Seit letztem Heartbeat", Some("s"), true);
pub(super) const CHANNELS: &[ChannelSpec] = &[AGE];

/// Obergrenze für die mitgeschickte Meldung (Zeichen)
pub const MAX_MESSAGE_CHARS: usize = 200;

const TOKEN_MIN: usize = 16;
const TOKEN_MAX: usize = 64;

/// Letztes Signal eines Jobs
#[derive(Debug, Clone, PartialEq)]
pub struct Beat {
    pub at: DateTime<Utc>,
    /// `false`: der Job hat einen Fehler gemeldet
    pub ok: bool,
    pub message: Option<String>,
}

static BEATS: LazyLock<Mutex<HashMap<String, Beat>>> = LazyLock::new(Default::default);

/// Merkt sich das letzte Signal zu einem Token.
pub fn record(token: &str, beat: Beat) {
    BEATS.lock().unwrap().insert(token.to_string(), beat);
}

fn last(token: &str) -> Option<Beat> {
    BEATS.lock().unwrap().get(token).cloned()
}

fn valid_token(t: &str) -> bool {
    (TOKEN_MIN..=TOKEN_MAX).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Setzt `config.token`, wenn es fehlt: beim Ändern das bisherige Token (die URL beim Job bleibt gültig),
/// sonst ein neues, zufälliges.
pub fn ensure_token(config: &mut Value, stored: Option<&Value>) {
    let Some(o) = config.as_object_mut() else { return };
    let missing = match o.get("token") {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.trim().is_empty(),
        Some(_) => false,
    };
    if !missing {
        return;
    }
    let kept = stored.and_then(|s| s.get("token")).and_then(Value::as_str).filter(|t| valid_token(t));
    let token = kept.map_or_else(|| hex::encode(rand::random::<[u8; 16]>()), str::to_string);
    o.insert("token".into(), Value::String(token));
}

/// Meldung aus dem Aufruf: Steuerzeichen entfernen, kürzen; leer ergibt `None`.
pub fn clean_message(raw: &str) -> Option<String> {
    let s: String = raw.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.is_empty() { None } else { Some(s.chars().take(MAX_MESSAGE_CHARS).collect()) }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    max_age_seconds: u64,
    token: String,
}

pub struct Heartbeat {
    token: String,
    max_age: Duration,
    /// Beginn der Überwachung (Start des Sensor-Tasks): Bezugspunkt, solange noch nie ein Heartbeat kam
    since: DateTime<Utc>,
}

impl Heartbeat {
    pub fn new(cfg: Config) -> Result<Self, String> {
        if cfg.max_age_seconds == 0 {
            return Err("max_age_seconds muss grösser als 0 sein".into());
        }
        if !valid_token(&cfg.token) {
            return Err(format!("token muss {TOKEN_MIN}-{TOKEN_MAX} Zeichen aus A-Z, a-z, 0-9, '-' oder '_' haben"));
        }
        Ok(Self { token: cfg.token, max_age: Duration::from_secs(cfg.max_age_seconds), since: Utc::now() })
    }

    pub async fn run(&self) -> Outcome {
        evaluate(last(&self.token).as_ref(), self.since, Utc::now(), self.max_age)
    }
}

fn secs_between(from: DateTime<Utc>, to: DateTime<Utc>) -> u64 {
    (to - from).num_seconds().max(0) as u64
}

fn evaluate(beat: Option<&Beat>, since: DateTime<Utc>, now: DateTime<Utc>, max_age: Duration) -> Outcome {
    let max = max_age.as_secs();
    let Some(b) = beat else {
        let waited = secs_between(since, now);
        return if waited > max {
            Outcome::down(format!("noch kein Heartbeat empfangen (wartet seit {}, max. {})", fmt_dur(waited), fmt_dur(max)))
        } else {
            Outcome::up("wartet auf ersten Heartbeat", Vec::new())
        };
    };
    let age = secs_between(b.at, now);
    let values = vec![ChannelValue { spec: AGE, value: age as f64 }];
    let note = b.message.as_deref().map(|m| format!(": {m}")).unwrap_or_default();
    if !b.ok {
        Outcome::down_with(format!("Fehler gemeldet vor {}{note}", fmt_dur(age)), values)
    } else if age > max {
        Outcome::down_with(format!("seit {} kein Heartbeat (max. {})", fmt_dur(age), fmt_dur(max)), values)
    } else {
        Outcome::up(format!("letzter Heartbeat vor {}{note}", fmt_dur(age)), values)
    }
}

fn fmt_dur(s: u64) -> String {
    match s {
        0..60 => format!("{s} s"),
        60..3600 => format!("{} min", s / 60),
        3600..86400 => format!("{} h {} min", s / 3600, s % 3600 / 60),
        _ => format!("{} d {} h", s / 86400, s % 86400 / 3600),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn at(secs: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000 + secs, 0).unwrap()
    }

    const HOUR: Duration = Duration::from_secs(3600);

    #[test]
    fn fresh_heartbeat_is_up() {
        let b = Beat { at: at(0), ok: true, message: Some("backup ok".into()) };
        let o = evaluate(Some(&b), at(-500), at(600), HOUR);
        assert!(o.ok);
        assert_eq!(o.message, "letzter Heartbeat vor 10 min: backup ok");
        assert_eq!(o.values[0].value, 600.0);
        // Genau an der Grenze gilt noch als rechtzeitig
        assert!(evaluate(Some(&b), at(0), at(3600), HOUR).ok);
    }

    #[test]
    fn stale_heartbeat_is_down() {
        let b = Beat { at: at(0), ok: true, message: None };
        let o = evaluate(Some(&b), at(0), at(3601), HOUR);
        assert!(!o.ok);
        assert_eq!(o.message, "seit 1 h 0 min kein Heartbeat (max. 1 h 0 min)");
        assert_eq!(o.values[0].value, 3601.0);
    }

    #[test]
    fn reported_failure_is_down() {
        let b = Beat { at: at(0), ok: false, message: Some("exit 2".into()) };
        let o = evaluate(Some(&b), at(0), at(30), HOUR);
        assert!(!o.ok);
        assert_eq!(o.message, "Fehler gemeldet vor 30 s: exit 2");
    }

    #[test]
    fn waits_for_first_heartbeat_then_goes_down() {
        let o = evaluate(None, at(0), at(3600), HOUR);
        assert!(o.ok && o.values.is_empty());
        let o = evaluate(None, at(0), at(2 * 86400), HOUR);
        assert!(!o.ok);
        assert_eq!(o.message, "noch kein Heartbeat empfangen (wartet seit 2 d 0 h, max. 1 h 0 min)");
        // Uhr zurückgestellt: kein negatives Alter
        assert!(evaluate(None, at(100), at(0), HOUR).ok);
    }

    #[test]
    fn token_is_generated_or_kept() {
        let mut c = json!({ "max_age_seconds": 60 });
        ensure_token(&mut c, None);
        let t = c["token"].as_str().unwrap().to_string();
        assert_eq!(t.len(), 32);
        assert!(valid_token(&t));

        // Beim Ändern ohne Token bleibt das bisherige
        let mut edit = json!({ "max_age_seconds": 120, "token": "" });
        ensure_token(&mut edit, Some(&c));
        assert_eq!(edit["token"], t.as_str());

        // Ein mitgeschicktes Token wird nicht angefasst (die Prüfung macht `Heartbeat::new`)
        let mut own = json!({ "max_age_seconds": 60, "token": "kurz" });
        ensure_token(&mut own, Some(&c));
        assert_eq!(own["token"], "kurz");
    }

    #[test]
    fn config_is_validated() {
        let cfg = |v: Value| serde_json::from_value::<Config>(v).map_err(|e| e.to_string()).and_then(Heartbeat::new);
        assert!(cfg(json!({ "max_age_seconds": 60, "token": "0123456789abcdef" })).is_ok());
        assert!(cfg(json!({ "max_age_seconds": 0, "token": "0123456789abcdef" })).is_err());
        assert!(cfg(json!({ "max_age_seconds": 60, "token": "zu-kurz" })).is_err());
        assert!(cfg(json!({ "max_age_seconds": 60, "token": "0123456789abcde/" })).is_err());
        assert!(cfg(json!({ "token": "0123456789abcdef" })).is_err());
    }

    #[test]
    fn message_is_cleaned() {
        assert_eq!(clean_message("  exit 1\r\n  disk full\t").as_deref(), Some("exit 1 disk full"));
        assert_eq!(clean_message(" \n "), None);
        assert_eq!(clean_message(&"ä".repeat(500)).unwrap().chars().count(), MAX_MESSAGE_CHARS);
    }
}
