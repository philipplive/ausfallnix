//! SNMP v1/v2c/v3: Client (mit Timeouts/Retries und Walk) und Sensoren
//! `snmp_custom`, `snmp_traffic`, `snmp_cpu`, `snmp_storage`, `snmp_uptime`.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use snmp2::{AsyncSession, Oid, v3};

use super::{ChannelSpec, ChannelValue, Limits, Outcome};
use crate::models::Settings;

// ---------------------------------------------------------------
// Zugangsdaten
// ---------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Version {
    V1,
    V2c,
    V3,
}

#[derive(Debug, Clone)]
pub struct Creds {
    version: Version,
    port: u16,
    community: String,
    security: Option<v3::Security>,
}

impl Creds {
    /// Aus den vererbten `settings.snmp`. Standard: v2c, Community `public`, Port 161.
    pub fn from_settings(snmp: &Map<String, Value>) -> Result<Self, String> {
        let s = |k: &str| snmp.get(k).and_then(Value::as_str).map(str::to_string);
        let version = match s("version").as_deref().unwrap_or("2c") {
            "1" => Version::V1,
            "2c" => Version::V2c,
            "3" => Version::V3,
            other => return Err(format!("Nicht unterstützte SNMP-Version '{other}'")),
        };
        let port = snmp.get("port").and_then(Value::as_u64).unwrap_or(161) as u16;

        let security = if version == Version::V3 {
            let user = s("username").ok_or("SNMPv3 erfordert snmp.username")?;
            let auth_password = s("auth_password");
            let auth_protocol = match s("auth_protocol").as_deref().unwrap_or("sha1") {
                "md5" => v3::AuthProtocol::Md5,
                "sha1" => v3::AuthProtocol::Sha1,
                "sha224" => v3::AuthProtocol::Sha224,
                "sha256" => v3::AuthProtocol::Sha256,
                "sha384" => v3::AuthProtocol::Sha384,
                "sha512" => v3::AuthProtocol::Sha512,
                other => return Err(format!("Nicht unterstütztes auth_protocol '{other}'")),
            };
            let auth = match (&auth_password, s("priv_password")) {
                (None, _) => v3::Auth::NoAuthNoPriv,
                (Some(_), None) => v3::Auth::AuthNoPriv,
                (Some(_), Some(priv_pw)) => v3::Auth::AuthPriv {
                    cipher: match s("priv_protocol").as_deref().unwrap_or("aes128") {
                        "des" => v3::Cipher::Des,
                        "aes128" => v3::Cipher::Aes128,
                        "aes192" => v3::Cipher::Aes192,
                        "aes256" => v3::Cipher::Aes256,
                        other => return Err(format!("Nicht unterstütztes priv_protocol '{other}'")),
                    },
                    privacy_password: priv_pw.into_bytes(),
                },
            };
            let mut sec = v3::Security::new(user.as_bytes(), auth_password.unwrap_or_default().as_bytes())
                .with_auth_protocol(auth_protocol)
                .with_auth(auth);
            if let Some(ctx) = s("context") {
                sec = sec.with_context_name(&ctx);
            }
            Some(sec)
        } else {
            None
        };

        Ok(Self { version, port, community: s("community").unwrap_or_else(|| "public".into()), security })
    }
}

// ---------------------------------------------------------------
// Werte und OIDs
// ---------------------------------------------------------------

/// Eigenständige (nicht vom Empfangspuffer abhängige) Kopie eines SNMP-Werts.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum Val {
    Integer(i64),
    Counter32(u32),
    Counter64(u64),
    Gauge32(u32),
    Timeticks(u32),
    String(String),
    Oid(String),
    IpAddress(String),
    Null,
    NoSuchObject,
    EndOfMibView,
    Other(String),
}

impl Val {
    fn from_snmp(v: snmp2::Value<'_>) -> Self {
        use snmp2::Value as V;
        match v {
            V::Integer(i) => Val::Integer(i),
            V::Boolean(b) => Val::Integer(b as i64),
            V::Counter32(c) => Val::Counter32(c),
            V::Unsigned32(u) => Val::Gauge32(u),
            V::Timeticks(t) => Val::Timeticks(t),
            V::Counter64(c) => Val::Counter64(c),
            V::OctetString(s) | V::Opaque(s) => Val::String(String::from_utf8_lossy(s).into_owned()),
            V::ObjectIdentifier(o) => Val::Oid(o.to_id_string()),
            V::IpAddress(a) => Val::IpAddress(format!("{}.{}.{}.{}", a[0], a[1], a[2], a[3])),
            V::Null => Val::Null,
            V::NoSuchObject | V::NoSuchInstance => Val::NoSuchObject,
            V::EndOfMibView => Val::EndOfMibView,
            other => Val::Other(format!("{other:?}")),
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Val::Integer(i) => Some(*i as f64),
            Val::Counter32(c) | Val::Gauge32(c) | Val::Timeticks(c) => Some(*c as f64),
            Val::Counter64(c) => Some(*c as f64),
            // z.B. UCD laLoad liefert "0.15"
            Val::String(s) => s.trim().parse().ok(),
            _ => None,
        }
    }

    pub fn as_text(&self) -> String {
        match self {
            Val::String(s) | Val::Oid(s) | Val::IpAddress(s) | Val::Other(s) => s.trim_end_matches('\0').to_string(),
            Val::Integer(i) => i.to_string(),
            Val::Counter32(c) | Val::Gauge32(c) | Val::Timeticks(c) => c.to_string(),
            Val::Counter64(c) => c.to_string(),
            Val::Null => "null".into(),
            Val::NoSuchObject => "noSuchObject".into(),
            Val::EndOfMibView => "endOfMibView".into(),
        }
    }

    fn is_missing(&self) -> bool {
        matches!(self, Val::NoSuchObject | Val::EndOfMibView | Val::Null)
    }
}

pub fn parse_oid(s: &str) -> Result<Vec<u64>, String> {
    let arcs: Result<Vec<u64>, _> = s.trim().trim_start_matches('.').split('.').map(str::parse).collect();
    match arcs {
        Ok(a) if a.len() >= 2 && a[0] <= 2 => Ok(a),
        _ => Err(format!("Ungültige OID '{s}' (numerisch erwartet, z.B. 1.3.6.1.2.1.1.3.0)")),
    }
}

pub fn oid_string(oid: &[u64]) -> String {
    oid.iter().map(u64::to_string).collect::<Vec<_>>().join(".")
}

fn to_oid(arcs: &[u64]) -> Result<Oid<'static>, String> {
    Oid::from(arcs).map_err(|e| format!("Ungültige OID {}: {e:?}", oid_string(arcs)))
}

fn with_index(base: &[u64], idx: u64) -> Vec<u64> {
    let mut v = base.to_vec();
    v.push(idx);
    v
}

// ---------------------------------------------------------------
// Client
// ---------------------------------------------------------------

enum Req {
    Get,
    GetNext,
    GetBulk(u32),
}

struct Resp {
    error_status: u32,
    error_index: u32,
    vars: Vec<(Vec<u64>, Val)>,
}

pub struct Client {
    sess: AsyncSession,
    version: Version,
    req_timeout: Duration,
}

fn error_status_name(s: u32) -> &'static str {
    match s {
        1 => "tooBig",
        2 => "noSuchName",
        3 => "badValue",
        4 => "readOnly",
        5 => "genErr",
        6 => "noAccess",
        16 => "authorizationError",
        _ => "error",
    }
}

impl Client {
    pub async fn connect(host: &str, creds: &Creds, timeout: Duration) -> Result<Self, String> {
        let req_timeout = (timeout / 3).clamp(Duration::from_secs(1), Duration::from_secs(5));
        // Asynchron auflösen; snmp2 würde sonst getaddrinfo im Blocking-Pool aufrufen
        let addr = super::net::resolve_one(host, creds.port).await?;
        let req_id = rand::random::<i32>() & 0x3fff_ffff;
        let sess = match creds.version {
            Version::V1 => AsyncSession::new_v1(addr, creds.community.as_bytes(), req_id).await,
            Version::V2c => AsyncSession::new_v2c(addr, creds.community.as_bytes(), req_id).await,
            Version::V3 => {
                let sec = creds.security.clone().ok_or("SNMPv3-Sicherheitsparameter fehlen")?;
                AsyncSession::new_v3(addr, req_id, sec).await
            }
        }
        .map_err(|e| format!("{host}:{}: {e}", creds.port))?;

        let mut client = Self { sess, version: creds.version, req_timeout };
        if creds.version == Version::V3 {
            match tokio::time::timeout(req_timeout * 2, client.sess.init()).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => return Err(format!("SNMPv3-Engine-Discovery fehlgeschlagen: {e:?}")),
                Err(_) => return Err("SNMPv3-Engine-Discovery: Zeitüberschreitung (keine Antwort)".into()),
            }
        }
        Ok(client)
    }

    async fn request(&mut self, req: &Req, oids: &[Vec<u64>]) -> Result<Resp, String> {
        let oids: Vec<Oid<'static>> = oids.iter().map(|o| to_oid(o)).collect::<Result<_, _>>()?;
        let refs: Vec<&Oid<'_>> = oids.iter().collect();
        let mut last_err = String::new();
        // Mehrere Versuche: UDP kann verloren gehen; eine verspätete Antwort auf einen früheren
        // Versuch wird von snmp2 als ungültig verworfen und führt ebenfalls zu einem neuen Versuch.
        for _ in 0..3 {
            let fut = async {
                let pdu = match req {
                    Req::Get => self.sess.get_many(&refs).await,
                    Req::GetNext => self.sess.getnext(refs[0]).await,
                    Req::GetBulk(n) => self.sess.getbulk(&refs, 0, *n).await,
                }
                .map_err(|e| format!("{e:?}"))?;
                Ok::<_, String>(Resp {
                    error_status: pdu.error_status,
                    error_index: pdu.error_index,
                    vars: pdu
                        .varbinds
                        .map(|(o, v)| (o.iter().map(|it| it.collect()).unwrap_or_default(), Val::from_snmp(v)))
                        .collect(),
                })
            };
            match tokio::time::timeout(self.req_timeout, fut).await {
                Ok(Ok(r)) => return Ok(r),
                Ok(Err(e)) => last_err = e,
                Err(_) => last_err = "Zeitüberschreitung (keine Antwort)".into(),
            }
        }
        Err(format!("SNMP: {last_err}"))
    }

    /// GET mehrerer OIDs. Fehlende Objekte erscheinen als `Val::NoSuchObject`.
    pub async fn get(&mut self, oids: &[Vec<u64>]) -> Result<Vec<(Vec<u64>, Val)>, String> {
        let r = self.request(&Req::Get, oids).await?;
        if r.error_status != 0 {
            // v1 kennt kein noSuchObject: der ganze Request schlägt fehl
            let bad = oids.get((r.error_index as usize).saturating_sub(1)).map(|o| oid_string(o)).unwrap_or_default();
            return Err(format!("SNMP {} ({bad})", error_status_name(r.error_status)));
        }
        Ok(r.vars)
    }

    /// Alle Objekte unterhalb von `base` (GETBULK bei v2c/v3, GETNEXT bei v1).
    pub async fn walk(&mut self, base: &[u64], max: usize) -> Result<Vec<(Vec<u64>, Val)>, String> {
        let mut out = Vec::new();
        let mut cur = base.to_vec();
        loop {
            let req = if self.version == Version::V1 { Req::GetNext } else { Req::GetBulk(30) };
            let r = self.request(&req, std::slice::from_ref(&cur)).await?;
            if r.error_status == 2 {
                break; // v1: Ende des MIB
            }
            if r.error_status != 0 {
                return Err(format!("SNMP {}", error_status_name(r.error_status)));
            }
            if r.vars.is_empty() {
                break;
            }
            for (oid, val) in r.vars {
                if !oid.starts_with(base) || matches!(val, Val::EndOfMibView) || oid <= cur {
                    return Ok(out);
                }
                cur = oid.clone();
                out.push((oid, val));
                if out.len() >= max {
                    return Ok(out);
                }
            }
        }
        Ok(out)
    }

    pub fn supports_64bit(&self) -> bool {
        self.version != Version::V1
    }
}

// ---------------------------------------------------------------
// Raten aus Zählern
// ---------------------------------------------------------------

#[derive(Default)]
struct Deltas(Mutex<HashMap<String, (f64, Instant)>>);

impl Deltas {
    /// Rate pro Sekunde seit dem letzten Aufruf; `None` beim ersten Wert oder nach einem Zähler-Reset.
    /// Bei 32-Bit-Zählern wird ein Überlauf korrigiert.
    fn rate(&self, key: &str, val: &Val, now: Instant) -> Option<f64> {
        let (cur, wrap) = match val {
            Val::Counter32(c) => (*c as f64, Some(4_294_967_296.0)),
            other => (other.as_f64()?, None),
        };
        let prev = self.0.lock().unwrap().insert(key.to_string(), (cur, now));
        let (p, t) = prev?;
        let dt = now.duration_since(t).as_secs_f64();
        if dt <= 0.0 {
            return None;
        }
        let diff = if cur >= p {
            cur - p
        } else {
            // Kleinerer Zählerstand: Überlauf oder Reset (Neustart des Geräts, "clear counters").
            // Als Überlauf zählt es nur, wenn die Differenz unter dem halben Wertebereich liegt; nach einem
            // Reset stand der Zähler meist weit unten, und die "Differenz" wäre fast der ganze Bereich.
            // Das fängt auch den Wechsel von 64- auf 32-Bit-Zähler ab (negative Differenz).
            let w = wrap?;
            let d = cur + w - p;
            if !(0.0..w / 2.0).contains(&d) {
                return None;
            }
            d
        };
        Some(diff / dt)
    }
}

pub(super) fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn fmt_bps(bps: f64) -> String {
    match bps {
        b if b >= 1e9 => format!("{:.2} Gbit/s", b / 1e9),
        b if b >= 1e6 => format!("{:.2} Mbit/s", b / 1e6),
        b if b >= 1e3 => format!("{:.1} kbit/s", b / 1e3),
        b => format!("{b:.0} bit/s"),
    }
}

pub(super) fn fmt_bytes(b: f64) -> String {
    match b {
        x if x >= 1e12 => format!("{:.2} TB", x / 1e12),
        x if x >= 1e9 => format!("{:.2} GB", x / 1e9),
        x if x >= 1e6 => format!("{:.1} MB", x / 1e6),
        x => format!("{x:.0} B"),
    }
}

fn dynamic(key: String, name: String, unit: Option<String>, primary: bool) -> ChannelSpec {
    ChannelSpec { key: Cow::Owned(key), name: Cow::Owned(name), unit: unit.map(Cow::Owned), primary, default_limits: None }
}

// ---------------------------------------------------------------
// OIDs
// ---------------------------------------------------------------

const SYS_DESCR: &[u64] = &[1, 3, 6, 1, 2, 1, 1, 1, 0];
const SYS_OBJECT_ID: &[u64] = &[1, 3, 6, 1, 2, 1, 1, 2, 0];
const SYS_UPTIME: &[u64] = &[1, 3, 6, 1, 2, 1, 1, 3, 0];
const SYS_CONTACT: &[u64] = &[1, 3, 6, 1, 2, 1, 1, 4, 0];
const SYS_NAME: &[u64] = &[1, 3, 6, 1, 2, 1, 1, 5, 0];
const SYS_LOCATION: &[u64] = &[1, 3, 6, 1, 2, 1, 1, 6, 0];
const HR_SYSTEM_UPTIME: &[u64] = &[1, 3, 6, 1, 2, 1, 25, 1, 1, 0];

const IF_ENTRY: &[u64] = &[1, 3, 6, 1, 2, 1, 2, 2, 1];
const IF_X_ENTRY: &[u64] = &[1, 3, 6, 1, 2, 1, 31, 1, 1, 1];
const HR_STORAGE_ENTRY: &[u64] = &[1, 3, 6, 1, 2, 1, 25, 2, 3, 1];
const HR_PROCESSOR_LOAD: &[u64] = &[1, 3, 6, 1, 2, 1, 25, 3, 3, 1, 2];
const UCD_SS_CPU_IDLE: &[u64] = &[1, 3, 6, 1, 4, 1, 2021, 11, 11, 0];

fn col(entry: &[u64], column: u64) -> Vec<u64> {
    with_index(entry, column)
}

fn cell(entry: &[u64], column: u64, idx: u64) -> Vec<u64> {
    with_index(&col(entry, column), idx)
}

// ---------------------------------------------------------------
// Probe
// ---------------------------------------------------------------

pub struct SnmpProbe {
    host: String,
    creds: Result<Creds, String>,
    timeout: Duration,
    kind: Kind,
}

enum Kind {
    Custom(Custom),
    Traffic(Traffic),
    Cpu,
    Storage(Storage),
    Uptime,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoConfig {}

fn parse<T: serde::de::DeserializeOwned>(v: Value) -> Result<T, String> {
    serde_json::from_value(v).map_err(|e| format!("Ungültige Konfiguration: {e}"))
}

impl SnmpProbe {
    pub fn new(sensor_type: &str, config: Value, host: &str, settings: &Settings) -> Result<Self, String> {
        let kind = match sensor_type {
            "snmp_custom" => Kind::Custom(Custom::new(parse(config)?)?),
            "snmp_traffic" => Kind::Traffic(Traffic::new(parse(config)?)?),
            "snmp_cpu" => {
                parse::<NoConfig>(config)?;
                Kind::Cpu
            }
            "snmp_storage" => Kind::Storage(Storage::new(parse(config)?)?),
            "snmp_uptime" => {
                parse::<NoConfig>(config)?;
                Kind::Uptime
            }
            other => return Err(format!("Unbekannter Sensortyp '{other}'")),
        };
        Ok(Self {
            host: host.to_string(),
            creds: Creds::from_settings(&settings.snmp),
            timeout: settings.timeout,
            kind,
        })
    }

    pub async fn run(&self) -> Outcome {
        let creds = match &self.creds {
            Ok(c) => c,
            Err(e) => return Outcome::down(format!("SNMP-Einstellungen: {e}")),
        };
        let mut client = match Client::connect(&self.host, creds, self.timeout).await {
            Ok(c) => c,
            Err(e) => return Outcome::down(e),
        };
        let r = match &self.kind {
            Kind::Custom(k) => k.run(&mut client).await,
            Kind::Traffic(k) => k.run(&mut client).await,
            Kind::Cpu => cpu(&mut client).await,
            Kind::Storage(k) => k.run(&mut client).await,
            Kind::Uptime => uptime(&mut client).await,
        };
        r.unwrap_or_else(Outcome::down)
    }
}

// ---------------------------------------------------------------
// snmp_custom
// ---------------------------------------------------------------

#[derive(Deserialize, Default, Clone, Copy, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Mode {
    #[default]
    Absolute,
    /// Differenz pro Sekunde (für Zähler)
    Delta,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CustomChannel {
    oid: String,
    name: String,
    key: Option<String>,
    unit: Option<String>,
    #[serde(default)]
    mode: Mode,
    #[serde(default = "one")]
    factor: f64,
}

fn one() -> f64 {
    1.0
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CustomConfig {
    channels: Vec<CustomChannel>,
}

struct Custom {
    channels: Vec<(Vec<u64>, CustomChannel)>,
    deltas: Deltas,
}

impl Custom {
    fn new(cfg: CustomConfig) -> Result<Self, String> {
        if cfg.channels.is_empty() || cfg.channels.len() > 50 {
            return Err("channels muss 1 bis 50 Einträge enthalten".into());
        }
        let channels = cfg
            .channels
            .into_iter()
            .map(|c| Ok((parse_oid(&c.oid)?, c)))
            .collect::<Result<Vec<_>, String>>()?;
        Ok(Self { channels, deltas: Deltas::default() })
    }

    async fn run(&self, client: &mut Client) -> Result<Outcome, String> {
        let oids: Vec<Vec<u64>> = self.channels.iter().map(|(o, _)| o.clone()).collect();
        let vars = client.get(&oids).await?;
        let now = Instant::now();
        let mut values = Vec::new();
        let mut parts = Vec::new();
        for (i, (oid, ch)) in self.channels.iter().enumerate() {
            let val = vars.iter().find(|(o, _)| o == oid).map(|(_, v)| v).ok_or_else(|| format!("{}: kein Wert geliefert", ch.oid))?;
            if val.is_missing() {
                return Ok(Outcome::down_with(format!("{} ({}): Objekt existiert nicht", ch.name, ch.oid), values));
            }
            let raw = val.as_f64().ok_or_else(|| format!("{} ({}): nicht numerisch: '{}'", ch.name, ch.oid, val.as_text()))?;
            let key = ch.key.clone().unwrap_or_else(|| ch.oid.trim_start_matches('.').to_string());
            let v = match ch.mode {
                Mode::Absolute => Some(raw),
                Mode::Delta => self.deltas.rate(&key, val, now),
            };
            if let Some(v) = v {
                let v = round2(v * ch.factor);
                parts.push(format!("{}={v}{}", ch.name, ch.unit.as_deref().map(|u| format!(" {u}")).unwrap_or_default()));
                values.push(ChannelValue { spec: dynamic(key, ch.name.clone(), ch.unit.clone(), i == 0), value: v });
            }
        }
        let msg = if parts.is_empty() { "erste Messung, Raten folgen mit der nächsten Abfrage".to_string() } else { parts.join(", ") };
        Ok(Outcome::up(msg, values))
    }
}

// ---------------------------------------------------------------
// snmp_traffic
// ---------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TrafficConfig {
    if_index: Option<u64>,
    /// Name des Interfaces (ifName, ifDescr oder ifAlias, exakt)
    interface: Option<String>,
    #[serde(default = "yes")]
    require_oper_up: bool,
}

fn yes() -> bool {
    true
}

struct Traffic {
    cfg: TrafficConfig,
    index: Mutex<Option<u64>>,
    deltas: Deltas,
}

const TRAFFIC_TOTAL: ChannelSpec = ChannelSpec::new("traffic_total", "Traffic total", Some("bit/s"), true);
const TRAFFIC_IN: ChannelSpec = ChannelSpec::new("traffic_in", "Traffic in", Some("bit/s"), false);
const TRAFFIC_OUT: ChannelSpec = ChannelSpec::new("traffic_out", "Traffic out", Some("bit/s"), false);
const UTIL_IN: ChannelSpec = ChannelSpec::new("utilization_in", "Auslastung in", Some("%"), false);
const UTIL_OUT: ChannelSpec = ChannelSpec::new("utilization_out", "Auslastung out", Some("%"), false);
const ERRORS_IN: ChannelSpec = ChannelSpec::new("errors_in", "Fehler in", Some("#/s"), false);
const ERRORS_OUT: ChannelSpec = ChannelSpec::new("errors_out", "Fehler out", Some("#/s"), false);
const DISCARDS_IN: ChannelSpec = ChannelSpec::new("discards_in", "Verworfen in", Some("#/s"), false);
const DISCARDS_OUT: ChannelSpec = ChannelSpec::new("discards_out", "Verworfen out", Some("#/s"), false);
pub(super) const TRAFFIC_CHANNELS: &[ChannelSpec] = &[
    TRAFFIC_TOTAL, TRAFFIC_IN, TRAFFIC_OUT, UTIL_IN, UTIL_OUT, ERRORS_IN, ERRORS_OUT, DISCARDS_IN, DISCARDS_OUT,
];

impl Traffic {
    fn new(cfg: TrafficConfig) -> Result<Self, String> {
        match (&cfg.if_index, &cfg.interface) {
            (Some(_), None) | (None, Some(_)) => {}
            _ => return Err("genau eines von if_index oder interface ist erforderlich".into()),
        }
        Ok(Self { index: Mutex::new(cfg.if_index), cfg, deltas: Deltas::default() })
    }

    async fn resolve(&self, client: &mut Client) -> Result<u64, String> {
        if let Some(i) = *self.index.lock().unwrap() {
            return Ok(i);
        }
        let name = self.cfg.interface.as_deref().unwrap_or_default();
        for column in [col(IF_X_ENTRY, 1), col(IF_ENTRY, 2), col(IF_X_ENTRY, 18)] {
            let rows = client.walk(&column, 5000).await.unwrap_or_default();
            if let Some((oid, _)) = rows.iter().find(|(_, v)| v.as_text() == name) {
                let idx = *oid.last().unwrap();
                *self.index.lock().unwrap() = Some(idx);
                return Ok(idx);
            }
        }
        Err(format!("Interface '{name}' nicht gefunden (ifName/ifDescr/ifAlias)"))
    }

    async fn run(&self, client: &mut Client) -> Result<Outcome, String> {
        let idx = self.resolve(client).await?;
        let mut oids = vec![
            cell(IF_ENTRY, 2, idx),  // ifDescr
            cell(IF_ENTRY, 8, idx),  // ifOperStatus
            cell(IF_ENTRY, 5, idx),  // ifSpeed
            cell(IF_ENTRY, 10, idx), // ifInOctets
            cell(IF_ENTRY, 16, idx), // ifOutOctets
            cell(IF_ENTRY, 14, idx), // ifInErrors
            cell(IF_ENTRY, 20, idx), // ifOutErrors
            cell(IF_ENTRY, 13, idx), // ifInDiscards
            cell(IF_ENTRY, 19, idx), // ifOutDiscards
        ];
        if client.supports_64bit() {
            oids.extend([
                cell(IF_X_ENTRY, 1, idx),  // ifName
                cell(IF_X_ENTRY, 6, idx),  // ifHCInOctets
                cell(IF_X_ENTRY, 10, idx), // ifHCOutOctets
                cell(IF_X_ENTRY, 15, idx), // ifHighSpeed
            ]);
        }
        let vars = match client.get(&oids).await {
            Ok(v) => v,
            Err(e) => {
                // Index existiert evtl. nicht mehr (Reboot, Umnummerierung): beim nächsten Mal neu auflösen
                if self.cfg.interface.is_some() {
                    *self.index.lock().unwrap() = None;
                }
                return Err(e);
            }
        };
        let get = |o: &Vec<u64>| vars.iter().find(|(x, _)| x == o).map(|(_, v)| v.clone()).unwrap_or(Val::NoSuchObject);

        let oper = get(&oids[1]);
        if oper.is_missing() {
            if self.cfg.interface.is_some() {
                *self.index.lock().unwrap() = None;
            }
            return Ok(Outcome::down(format!("Interface-Index {idx} nicht gefunden")));
        }
        let name = match oids.get(9).map(&get) {
            Some(v) if !v.is_missing() && !v.as_text().is_empty() => v.as_text(),
            _ => get(&oids[0]).as_text(),
        };

        let hc_in = oids.get(10).map(&get).filter(|v| matches!(v, Val::Counter64(_)));
        let hc_out = oids.get(11).map(&get).filter(|v| matches!(v, Val::Counter64(_)));
        let in_octets = hc_in.unwrap_or_else(|| get(&oids[3]));
        let out_octets = hc_out.unwrap_or_else(|| get(&oids[4]));

        let speed_bps = oids
            .get(12)
            .map(&get)
            .and_then(|v| v.as_f64())
            .filter(|s| *s > 0.0)
            .map(|mbps| mbps * 1e6)
            .or_else(|| get(&oids[2]).as_f64().filter(|s| *s > 0.0 && *s < 4_294_967_295.0));

        let now = Instant::now();
        let rate_in = self.deltas.rate("in", &in_octets, now).map(|b| b * 8.0);
        let rate_out = self.deltas.rate("out", &out_octets, now).map(|b| b * 8.0);
        let mut values = Vec::new();
        let mut push = |spec: ChannelSpec, v: Option<f64>| {
            if let Some(v) = v {
                values.push(ChannelValue { spec, value: round2(v) });
            }
        };
        if let (Some(i), Some(o)) = (rate_in, rate_out) {
            push(TRAFFIC_TOTAL, Some(i + o));
        }
        push(TRAFFIC_IN, rate_in);
        push(TRAFFIC_OUT, rate_out);
        if let Some(speed) = speed_bps {
            push(UTIL_IN, rate_in.map(|r| r / speed * 100.0));
            push(UTIL_OUT, rate_out.map(|r| r / speed * 100.0));
        }
        push(ERRORS_IN, self.deltas.rate("err_in", &get(&oids[5]), now));
        push(ERRORS_OUT, self.deltas.rate("err_out", &get(&oids[6]), now));
        push(DISCARDS_IN, self.deltas.rate("disc_in", &get(&oids[7]), now));
        push(DISCARDS_OUT, self.deltas.rate("disc_out", &get(&oids[8]), now));

        let oper_status = oper.as_f64().unwrap_or(0.0) as i64;
        if self.cfg.require_oper_up && oper_status != 1 {
            let state = match oper_status {
                2 => "down",
                3 => "testing",
                5 => "dormant",
                6 => "notPresent",
                7 => "lowerLayerDown",
                _ => "unknown",
            };
            return Ok(Outcome::down_with(format!("{name} (ifIndex {idx}) ist {state}"), values));
        }

        let msg = match (rate_in, rate_out) {
            (Some(i), Some(o)) => format!("{name}: in {}, out {}", fmt_bps(i), fmt_bps(o)),
            _ => format!("{name}: erste Messung, Raten folgen mit der nächsten Abfrage"),
        };
        Ok(Outcome::up(msg, values))
    }
}

// ---------------------------------------------------------------
// snmp_cpu
// ---------------------------------------------------------------

const CPU_LOAD: ChannelSpec = ChannelSpec::new("cpu_load", "CPU-Last", Some("%"), true);
const CPU_MAX: ChannelSpec = ChannelSpec::new("cpu_max", "CPU-Last max. Kern", Some("%"), false);
const CPU_CORES: ChannelSpec = ChannelSpec::new("cores", "Kerne", Some("#"), false);
pub(super) const CPU_CHANNELS: &[ChannelSpec] = &[CPU_LOAD, CPU_MAX, CPU_CORES];

async fn cpu(client: &mut Client) -> Result<Outcome, String> {
    let loads: Vec<f64> = client
        .walk(HR_PROCESSOR_LOAD, 1024)
        .await?
        .iter()
        .filter_map(|(_, v)| v.as_f64())
        .collect();
    if !loads.is_empty() {
        let avg = round2(loads.iter().sum::<f64>() / loads.len() as f64);
        let max = loads.iter().copied().fold(0.0, f64::max);
        return Ok(Outcome::up(
            format!("{avg}% Ø über {} Kerne, max. {max}%", loads.len()),
            vec![
                ChannelValue { spec: CPU_LOAD, value: avg },
                ChannelValue { spec: CPU_MAX, value: max },
                ChannelValue { spec: CPU_CORES, value: loads.len() as f64 },
            ],
        ));
    }
    // Fallback: UCD-SNMP-MIB (net-snmp)
    let vars = client.get(&[UCD_SS_CPU_IDLE.to_vec()]).await?;
    match vars.first().and_then(|(_, v)| v.as_f64()) {
        Some(idle) => {
            let load = round2(100.0 - idle);
            Ok(Outcome::up(format!("{load}% (UCD ssCpuIdle)"), vec![ChannelValue { spec: CPU_LOAD, value: load }]))
        }
        None => Ok(Outcome::down("weder HOST-RESOURCES hrProcessorLoad noch UCD ssCpuIdle verfügbar")),
    }
}

// ---------------------------------------------------------------
// snmp_storage
// ---------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StorageConfig {
    /// hrStorageDescr, z.B. "/", "/var", "Physical memory", "C:\\ Label:..."
    storage: String,
}

struct Storage {
    cfg: StorageConfig,
    index: Mutex<Option<u64>>,
}

const FREE_PCT: ChannelSpec = ChannelSpec::with_limits("free_percent", "Frei", Some("%"), true, Limits {
    enabled: true,
    max_error: None,
    max_warning: None,
    min_warning: Some(10.0),
    min_error: Some(5.0),
    message: None,
});
const FREE_BYTES: ChannelSpec = ChannelSpec::new("free_bytes", "Frei", Some("bytes"), false);
const USED_BYTES: ChannelSpec = ChannelSpec::new("used_bytes", "Belegt", Some("bytes"), false);
const TOTAL_BYTES: ChannelSpec = ChannelSpec::new("total_bytes", "Total", Some("bytes"), false);
pub(super) const STORAGE_CHANNELS: &[ChannelSpec] = &[FREE_PCT, FREE_BYTES, USED_BYTES, TOTAL_BYTES];

/// hrStorageSize/Used sind Integer32 und laufen bei grossen Volumes ins Negative.
fn unsigned32(v: f64) -> f64 {
    if v < 0.0 { v + 4_294_967_296.0 } else { v }
}

impl Storage {
    fn new(cfg: StorageConfig) -> Result<Self, String> {
        if cfg.storage.trim().is_empty() {
            return Err("storage darf nicht leer sein".into());
        }
        Ok(Self { cfg, index: Mutex::new(None) })
    }

    async fn run(&self, client: &mut Client) -> Result<Outcome, String> {
        let cached = *self.index.lock().unwrap();
        let idx = match cached {
            Some(i) => i,
            None => {
                let rows = client.walk(&col(HR_STORAGE_ENTRY, 3), 1000).await?;
                let found = rows.iter().find(|(_, v)| v.as_text() == self.cfg.storage).map(|(o, _)| *o.last().unwrap());
                let Some(i) = found else {
                    return Ok(Outcome::down(format!("Speicher '{}' nicht in hrStorageDescr gefunden", self.cfg.storage)));
                };
                *self.index.lock().unwrap() = Some(i);
                i
            }
        };
        let oids = [cell(HR_STORAGE_ENTRY, 3, idx), cell(HR_STORAGE_ENTRY, 4, idx), cell(HR_STORAGE_ENTRY, 5, idx), cell(HR_STORAGE_ENTRY, 6, idx)];
        let vars = client.get(&oids).await?;
        let get = |o: &Vec<u64>| vars.iter().find(|(x, _)| x == o).map(|(_, v)| v.clone()).unwrap_or(Val::NoSuchObject);
        let descr = get(&oids[0]);
        if descr.is_missing() || descr.as_text() != self.cfg.storage {
            *self.index.lock().unwrap() = None;
            return Ok(Outcome::down(format!("Speicher '{}' hat den Index gewechselt, wird neu gesucht", self.cfg.storage)));
        }
        let units = get(&oids[1]).as_f64().unwrap_or(0.0);
        let size = unsigned32(get(&oids[2]).as_f64().unwrap_or(0.0)) * units;
        let used = unsigned32(get(&oids[3]).as_f64().unwrap_or(0.0)) * units;
        if size <= 0.0 {
            return Ok(Outcome::down(format!("{}: Grösse ist 0", self.cfg.storage)));
        }
        let free = (size - used).max(0.0);
        let pct = round2(free / size * 100.0);
        Ok(Outcome::up(
            format!("{}: {} von {} frei ({pct}%)", self.cfg.storage, fmt_bytes(free), fmt_bytes(size)),
            vec![
                ChannelValue { spec: FREE_PCT, value: pct },
                ChannelValue { spec: FREE_BYTES, value: free },
                ChannelValue { spec: USED_BYTES, value: used },
                ChannelValue { spec: TOTAL_BYTES, value: size },
            ],
        ))
    }
}

// ---------------------------------------------------------------
// snmp_uptime
// ---------------------------------------------------------------

const UPTIME: ChannelSpec = ChannelSpec::new("uptime", "Uptime", Some("days"), true);
pub(super) const UPTIME_CHANNELS: &[ChannelSpec] = &[UPTIME];

async fn uptime(client: &mut Client) -> Result<Outcome, String> {
    let oids = [HR_SYSTEM_UPTIME.to_vec(), SYS_UPTIME.to_vec(), SYS_NAME.to_vec()];
    // v1 bricht bei fehlendem hrSystemUptime den ganzen Request ab -> dann ohne
    let vars = match client.get(&oids).await {
        Ok(v) => v,
        Err(_) => client.get(&oids[1..]).await?,
    };
    let get = |o: &[u64]| vars.iter().find(|(x, _)| x == o).map(|(_, v)| v.clone()).unwrap_or(Val::NoSuchObject);
    let ticks = [get(HR_SYSTEM_UPTIME), get(SYS_UPTIME)]
        .into_iter()
        .find_map(|v| match v {
            Val::Timeticks(t) => Some(t as f64),
            _ => None,
        })
        .ok_or("keine Uptime (hrSystemUptime / sysUpTime) verfügbar")?;
    let days = ticks / 100.0 / 86400.0;
    let name = get(SYS_NAME).as_text();
    Ok(Outcome::up(
        format!("{name}: läuft seit {days:.2} Tagen"),
        vec![ChannelValue { spec: UPTIME, value: (days * 1000.0).round() / 1000.0 }],
    ))
}

// ---------------------------------------------------------------
// Discovery (für die API)
// ---------------------------------------------------------------

pub async fn system_info(client: &mut Client) -> Result<Value, String> {
    let oids = [SYS_DESCR, SYS_OBJECT_ID, SYS_UPTIME, SYS_CONTACT, SYS_NAME, SYS_LOCATION].map(<[u64]>::to_vec);
    let vars = client.get(&oids).await?;
    let get = |o: &[u64]| vars.iter().find(|(x, _)| x == o).map(|(_, v)| v.as_text()).unwrap_or_default();
    let uptime_days = vars
        .iter()
        .find(|(x, _)| x == SYS_UPTIME)
        .and_then(|(_, v)| v.as_f64())
        .map(|t| round2(t / 100.0 / 86400.0));
    Ok(serde_json::json!({
        "sys_descr": get(SYS_DESCR),
        "sys_object_id": get(SYS_OBJECT_ID),
        "sys_name": get(SYS_NAME),
        "sys_contact": get(SYS_CONTACT),
        "sys_location": get(SYS_LOCATION),
        "agent_uptime_days": uptime_days,
    }))
}

#[derive(Serialize, Default)]
pub struct InterfaceInfo {
    pub if_index: u64,
    pub name: String,
    pub descr: String,
    pub alias: String,
    pub if_type: Option<i64>,
    pub admin_status: Option<i64>,
    pub oper_status: Option<i64>,
    pub speed_mbps: Option<f64>,
}

/// Walk einer Tabellenspalte; liefert (Index, Wert).
async fn walk_col(client: &mut Client, base: Vec<u64>) -> Result<Vec<(u64, Val)>, String> {
    Ok(client.walk(&base, 10_000).await?.into_iter().filter_map(|(o, v)| Some((*o.last()?, v))).collect())
}

pub async fn interfaces(client: &mut Client) -> Result<Vec<InterfaceInfo>, String> {
    let mut map: std::collections::BTreeMap<u64, InterfaceInfo> = Default::default();
    for (i, v) in walk_col(client, col(IF_ENTRY, 2)).await? {
        map.entry(i).or_insert_with(|| InterfaceInfo { if_index: i, ..Default::default() }).descr = v.as_text();
    }
    if map.is_empty() {
        return Err("ifTable ist leer oder nicht zugänglich".into());
    }
    let fill = |map: &mut std::collections::BTreeMap<u64, InterfaceInfo>, rows: Vec<(u64, Val)>, f: &dyn Fn(&mut InterfaceInfo, Val)| {
        for (i, v) in rows {
            if let Some(e) = map.get_mut(&i) {
                f(e, v);
            }
        }
    };
    let rows = walk_col(client, col(IF_ENTRY, 3)).await.unwrap_or_default();
    fill(&mut map, rows, &|e, v| e.if_type = v.as_f64().map(|x| x as i64));
    let rows = walk_col(client, col(IF_ENTRY, 7)).await.unwrap_or_default();
    fill(&mut map, rows, &|e, v| e.admin_status = v.as_f64().map(|x| x as i64));
    let rows = walk_col(client, col(IF_ENTRY, 8)).await.unwrap_or_default();
    fill(&mut map, rows, &|e, v| e.oper_status = v.as_f64().map(|x| x as i64));
    let rows = walk_col(client, col(IF_ENTRY, 5)).await.unwrap_or_default();
    fill(&mut map, rows, &|e, v| e.speed_mbps = v.as_f64().map(|x| x / 1e6));
    if client.supports_64bit() {
        let rows = walk_col(client, col(IF_X_ENTRY, 1)).await.unwrap_or_default();
        fill(&mut map, rows, &|e, v| e.name = v.as_text());
        let rows = walk_col(client, col(IF_X_ENTRY, 18)).await.unwrap_or_default();
        fill(&mut map, rows, &|e, v| e.alias = v.as_text());
        let rows = walk_col(client, col(IF_X_ENTRY, 15)).await.unwrap_or_default();
        fill(&mut map, rows, &|e, v| {
            if let Some(s) = v.as_f64().filter(|s| *s > 0.0) {
                e.speed_mbps = Some(s);
            }
        });
    }
    Ok(map.into_values().collect())
}

#[derive(Serialize)]
pub struct StorageInfo {
    pub index: u64,
    pub descr: String,
    pub storage_type: String,
    pub total_bytes: f64,
    pub used_bytes: f64,
}

pub async fn storages(client: &mut Client) -> Result<Vec<StorageInfo>, String> {
    let rows = client.walk(HR_STORAGE_ENTRY, 10_000).await?;
    let mut by_idx: std::collections::BTreeMap<u64, HashMap<u64, Val>> = Default::default();
    for (oid, v) in rows {
        if oid.len() == HR_STORAGE_ENTRY.len() + 2 {
            by_idx.entry(oid[oid.len() - 1]).or_default().insert(oid[oid.len() - 2], v);
        }
    }
    Ok(by_idx
        .into_iter()
        .map(|(index, cols)| {
            let num = |c: u64| cols.get(&c).and_then(Val::as_f64).unwrap_or(0.0);
            let units = num(4);
            let storage_type = match cols.get(&2).map(Val::as_text).as_deref().and_then(|t| t.rsplit('.').next().map(str::to_string)).as_deref() {
                Some("2") => "ram",
                Some("3") => "virtual_memory",
                Some("4") => "fixed_disk",
                Some("5") => "removable_disk",
                Some("6") => "floppy",
                Some("7") => "compact_disc",
                Some("8") => "ram_disk",
                Some("9") => "flash_memory",
                Some("10") => "network_disk",
                _ => "other",
            }
            .to_string();
            StorageInfo {
                index,
                descr: cols.get(&3).map(Val::as_text).unwrap_or_default(),
                storage_type,
                total_bytes: unsigned32(num(5)) * units,
                used_bytes: unsigned32(num(6)) * units,
            }
        })
        .collect())
}
