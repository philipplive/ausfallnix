use std::time::Duration;

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};
use utoipa::ToSchema;

/// Status eines Sensors. In der DB als `object_status`; in SQL immer per `::text` / `::object_status` gecastet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    #[default]
    Unknown,
    Up,
    Warning,
    Down,
    DownAck,
    Paused,
    Unusual,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Unknown => "unknown",
            Status::Up => "up",
            Status::Warning => "warning",
            Status::Down => "down",
            Status::DownAck => "down_ack",
            Status::Paused => "paused",
            Status::Unusual => "unusual",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "unknown" => Status::Unknown,
            "up" => Status::Up,
            "warning" => Status::Warning,
            "down" => Status::Down,
            "down_ack" => Status::DownAck,
            "paused" => Status::Paused,
            "unusual" => Status::Unusual,
            _ => return None,
        })
    }

    /// Für Aggregation in Gruppen: höher = schlimmer.
    pub fn severity(self) -> u8 {
        match self {
            Status::Down => 6,
            Status::DownAck => 5,
            Status::Warning => 4,
            Status::Unusual => 3,
            Status::Up => 2,
            Status::Paused => 1,
            Status::Unknown => 0,
        }
    }

    pub fn is_down(self) -> bool {
        matches!(self, Status::Down | Status::DownAck)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ObjectKind {
    Group,
    Device,
    Sensor,
}

impl ObjectKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ObjectKind::Group => "group",
            ObjectKind::Device => "device",
            ObjectKind::Sensor => "sensor",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "group" => ObjectKind::Group,
            "device" => ObjectKind::Device,
            "sensor" => ObjectKind::Sensor,
            _ => return None,
        })
    }

    pub fn table(self) -> &'static str {
        match self {
            ObjectKind::Group => "groups",
            ObjectKind::Device => "devices",
            ObjectKind::Sensor => "sensors",
        }
    }
}

/// PATCH-Feld, das zwischen "fehlt", "null" und "Wert" unterscheidet.
/// Felder müssen mit `#[serde(default)]` annotiert sein.
#[derive(Debug, Clone, Default)]
pub enum Patch<T> {
    #[default]
    Missing,
    Null,
    Value(T),
}

impl<T> Patch<T> {
    pub fn is_present(&self) -> bool {
        !matches!(self, Patch::Missing)
    }

    pub fn value(self) -> Option<T> {
        match self {
            Patch::Value(v) => Some(v),
            _ => None,
        }
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Patch<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(match Option::<T>::deserialize(d)? {
            Some(v) => Patch::Value(v),
            None => Patch::Null,
        })
    }
}

/// Effektive (vererbte) Einstellungen eines Sensors oder Geräts.
#[derive(Debug, Clone)]
pub struct Settings {
    pub interval: Duration,
    pub timeout: Duration,
    pub retries: u32,
    /// SNMP-Zugangsdaten; pro Ebene feldweise überschrieben
    pub snmp: Map<String, Value>,
}

impl Default for Settings {
    fn default() -> Self {
        Self { interval: Duration::from_secs(60), timeout: Duration::from_secs(DEFAULT_TIMEOUT_SECS), retries: 1, snmp: Map::new() }
    }
}

impl Settings {
    /// Wendet die `settings` einer Ebene (Gruppe, Gerät, Sensor) an.
    pub fn apply(&mut self, v: &Value) {
        if let Some(i) = v.get("interval_seconds").and_then(Value::as_u64) {
            // Auch ältere, direkt in der DB gesetzte Werte nie unter das Minimum
            self.interval = Duration::from_secs(i.clamp(MIN_INTERVAL_SECS, MAX_INTERVAL_SECS));
        }
        if let Some(t) = v.get("timeout_seconds").and_then(Value::as_u64) {
            self.timeout = Duration::from_secs(t.clamp(1, 300));
        }
        if let Some(r) = v.get("retries").and_then(Value::as_u64) {
            self.retries = r.min(u64::from(MAX_RETRIES)) as u32;
        }
        if let Some(s) = v.get("snmp").and_then(Value::as_object) {
            for (k, x) in s {
                self.snmp.insert(k.clone(), x.clone());
            }
        }
    }
}

/// Vererbbare Einstellungen (Gruppe -> Gerät -> Sensor), wie sie über die API gesetzt werden.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SettingsPatch {
    /// Abstand der Prüfungen, 30 Sekunden bis 7 Tage (Standard 60)
    pub interval_seconds: Option<u64>,
    /// Timeout einer Prüfung, 1 bis 300 Sekunden (Standard 20)
    pub timeout_seconds: Option<u64>,
    /// Anzahl Fehlversuche (Status `warning`), bevor der Sensor auf `down` geht.
    pub retries: Option<u32>,
    pub snmp: Option<SnmpSettings>,
}

/// SNMP-Zugangsdaten. Die Geheimnisse (`community`, `auth_password`, `priv_password`) kommen nur maskiert zurück.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SnmpSettings {
    /// "1", "2c" (Standard) oder "3"
    pub version: Option<String>,
    pub port: Option<u16>,
    pub community: Option<String>,
    pub username: Option<String>,
    /// md5, sha1, sha224, sha256, sha384, sha512
    pub auth_protocol: Option<String>,
    pub auth_password: Option<String>,
    /// des, aes128, aes192, aes256
    pub priv_protocol: Option<String>,
    pub priv_password: Option<String>,
    pub context: Option<String>,
}

pub const SECRET_MASK: &str = "********";
/// Standard-Timeout eines Checks in Sekunden.
pub const DEFAULT_TIMEOUT_SECS: u64 = 20;
/// Standardintervall für Sensortypen, die selten geprüft werden müssen (gilt, solange
/// am Sensor selbst kein `interval_seconds` gesetzt ist; Gruppen-/Geräte-Intervalle zählen nicht).
pub fn type_default_interval(sensor_type: &str) -> Option<u64> {
    match sensor_type {
        "ssl_cert" => Some(86_400),
        _ => None,
    }
}
/// Kleinstes erlaubtes Abfrageintervall in Sekunden.
pub const MIN_INTERVAL_SECS: u64 = 30;
/// Grösstes erlaubtes Abfrageintervall (7 Tage).
pub const MAX_INTERVAL_SECS: u64 = 7 * 86_400;
/// Höchste Anzahl Wiederholungen, bevor ein Sensor auf `down` geht.
pub const MAX_RETRIES: u32 = 100;
const SNMP_SECRETS: [&str; 3] = ["community", "auth_password", "priv_password"];

impl SettingsPatch {
    pub fn validate(v: &Value) -> Result<(), String> {
        let s: SettingsPatch = serde_json::from_value(v.clone()).map_err(|e| format!("Ungültige Einstellungen: {e}"))?;
        if s.interval_seconds.is_some_and(|i| !(MIN_INTERVAL_SECS..=MAX_INTERVAL_SECS).contains(&i)) {
            return Err(format!("interval_seconds muss zwischen {MIN_INTERVAL_SECS} und {MAX_INTERVAL_SECS} liegen"));
        }
        if s.retries.is_some_and(|r| r > MAX_RETRIES) {
            return Err(format!("retries darf höchstens {MAX_RETRIES} sein"));
        }
        if s.timeout_seconds.is_some_and(|t| t == 0 || t > 300) {
            return Err("timeout_seconds muss zwischen 1 und 300 liegen".into());
        }
        if let Some(snmp) = &s.snmp {
            let check = |field: &str, val: &Option<String>, allowed: &[&str]| -> Result<(), String> {
                match val {
                    Some(x) if !allowed.contains(&x.to_lowercase().as_str()) => {
                        Err(format!("snmp.{field} muss einer der Werte {allowed:?} sein"))
                    }
                    _ => Ok(()),
                }
            };
            check("version", &snmp.version, &["1", "2c", "3"])?;
            check("auth_protocol", &snmp.auth_protocol, &["md5", "sha1", "sha224", "sha256", "sha384", "sha512"])?;
            check("priv_protocol", &snmp.priv_protocol, &["des", "aes128", "aes192", "aes256"])?;
            for secret in [&snmp.community, &snmp.auth_password, &snmp.priv_password].into_iter().flatten() {
                if secret == SECRET_MASK {
                    return Err("SNMP-Geheimnisse dürfen nicht die Maske '********' sein; echten Wert senden oder Feld weglassen".into());
                }
            }
        }
        Ok(())
    }
}

/// `serialize_with` für `settings`-Felder in API-Antworten.
pub fn serialize_masked<S: serde::Serializer>(v: &Value, s: S) -> Result<S::Ok, S::Error> {
    let mut v = v.clone();
    mask_secrets(&mut v);
    v.serialize(s)
}

/// Schlüssel in Sensor-Configs, die als Geheimnis gelten (z.B. MySQL-/Mail-Login).
pub const CONFIG_SECRETS: [&str; 1] = ["password"];

/// `serialize_with` für Sensor-`config` in API-Antworten.
pub fn serialize_config_masked<S: serde::Serializer>(v: &Value, s: S) -> Result<S::Ok, S::Error> {
    let mut v = v.clone();
    mask_config(&mut v);
    v.serialize(s)
}

/// Bereich des Passworts in einer URL der Form `schema://user:passwort@host/…`, falls vorhanden.
/// Bewusst von Hand statt mit einem URL-Parser: Sensor-URLs dürfen Platzhalter wie `{host}` enthalten.
fn url_password_range(url: &str) -> Option<std::ops::Range<usize>> {
    let start = url.find("://")? + 3;
    let end = url[start..].find(['/', '?', '#']).map_or(url.len(), |i| start + i);
    let at = start + url[start..end].rfind('@')?;
    let colon = start + url[start..at].find(':')?;
    (colon + 1 < at).then_some(colon + 1..at)
}

/// Ersetzt Geheimnisse in einer Sensor-Config durch die Maske: `password`, alle Werte in `headers`
/// (z.B. `Authorization`) und das Passwort in `url` (`https://user:passwort@host/`).
pub fn mask_config(config: &mut Value) {
    let Some(o) = config.as_object_mut() else { return };
    for k in CONFIG_SECRETS {
        if let Some(v) = o.get_mut(k) {
            if v.as_str().is_some_and(|s| !s.is_empty()) {
                *v = Value::String(SECRET_MASK.into());
            }
        }
    }
    if let Some(h) = o.get_mut("headers").and_then(Value::as_object_mut) {
        for v in h.values_mut().filter(|v| v.is_string()) {
            *v = Value::String(SECRET_MASK.into());
        }
    }
    if let Some(Value::String(url)) = o.get_mut("url") {
        if let Some(r) = url_password_range(url) {
            url.replace_range(r, SECRET_MASK);
        }
    }
}

/// Gegenstück zu [`mask_config`]: Wo der Client die Maske zurückschickt, wird der gespeicherte Wert
/// eingesetzt. Ohne gespeicherten Wert (neuer Sensor, neuer Header) ist die Maske ein Fehler.
pub fn unmask_config(config: &mut Value, stored: Option<&Value>) -> Result<(), String> {
    let Some(o) = config.as_object_mut() else { return Ok(()) };
    let missing = |what: &str| format!("config.{what}: kein gespeicherter Wert vorhanden; bitte den echten Wert statt '{SECRET_MASK}' senden");
    for k in CONFIG_SECRETS {
        if o.get(k).and_then(Value::as_str) == Some(SECRET_MASK) {
            let old = stored.and_then(|s| s.get(k)).filter(|v| v.is_string()).ok_or_else(|| missing(k))?;
            o.insert(k.to_string(), old.clone());
        }
    }
    if let Some(h) = o.get_mut("headers").and_then(Value::as_object_mut) {
        let old_headers = stored.and_then(|s| s.get("headers")).and_then(Value::as_object);
        for (name, v) in h.iter_mut().filter(|(_, v)| v.as_str() == Some(SECRET_MASK)) {
            let old = old_headers.and_then(|m| m.get(name)).filter(|v| v.is_string());
            *v = old.ok_or_else(|| missing(&format!("headers.{name}")))?.clone();
        }
    }
    if let Some(Value::String(url)) = o.get_mut("url") {
        if let Some(r) = url_password_range(url).filter(|r| &url[r.clone()] == SECRET_MASK) {
            let old = stored.and_then(|s| s.get("url")).and_then(Value::as_str);
            let pass = old.and_then(|u| url_password_range(u).map(|r| &u[r])).ok_or_else(|| missing("url (Passwort)"))?;
            url.replace_range(r, pass);
        }
    }
    Ok(())
}

/// Ersetzt Geheimnisse (SNMP-Community, Passwörter) in `settings` für API-Antworten.
pub fn mask_secrets(settings: &mut Value) {
    if let Some(snmp) = settings.get_mut("snmp").and_then(Value::as_object_mut) {
        for k in SNMP_SECRETS {
            if let Some(v) = snmp.get_mut(k) {
                if v.is_string() {
                    *v = Value::String(SECRET_MASK.into());
                }
            }
        }
    }
}

#[cfg(test)]
mod config_secret_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn mask_and_restore_config() {
        let stored = json!({
            "url": "https://user:geheim@{host}/api?x=1",
            "headers": { "Authorization": "Bearer tok", "X-A": "1" },
            "password": "pw",
            "keyword": "ok"
        });
        let mut shown = stored.clone();
        mask_config(&mut shown);
        assert_eq!(shown["url"], "https://user:********@{host}/api?x=1");
        assert_eq!(shown["headers"]["Authorization"], SECRET_MASK);
        assert_eq!(shown["password"], SECRET_MASK);
        assert_eq!(shown["keyword"], "ok");

        // Unverändert zurückgeschickt: alles wird wiederhergestellt
        let mut back = shown.clone();
        unmask_config(&mut back, Some(&stored)).unwrap();
        assert_eq!(back, stored);

        // Ein Header neu gesetzt, einer beibehalten
        let mut edit = json!({ "url": "https://x.ch/", "headers": { "Authorization": SECRET_MASK, "X-A": "2" } });
        unmask_config(&mut edit, Some(&stored)).unwrap();
        assert_eq!(edit["headers"], json!({ "Authorization": "Bearer tok", "X-A": "2" }));

        // Maske ohne gespeicherten Wert ist ein Fehler
        assert!(unmask_config(&mut shown.clone(), None).is_err());
        assert!(unmask_config(&mut json!({ "headers": { "Neu": SECRET_MASK } }), Some(&stored)).is_err());
        assert!(unmask_config(&mut json!({ "url": "https://a:********@b/" }), Some(&json!({ "url": "https://b/" }))).is_err());
    }

    #[test]
    fn url_passwords() {
        assert_eq!(url_password_range("https://example.com/a@b:c"), None);
        assert_eq!(url_password_range("https://user@example.com/"), None);
        assert_eq!(url_password_range("http://u:p@h:8080/x").map(|r| r.len()), Some(1));
        assert_eq!(url_password_range("kein-url"), None);
    }
}
