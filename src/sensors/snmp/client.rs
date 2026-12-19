//! Zugangsdaten, Werte und der SNMP-Client (Timeouts, Retries, Walk)

use super::*;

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

/// Eigenständige (nicht vom Empfangspuffer abhängige) Kopie eines SNMP-Werts.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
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

    pub(super) fn is_missing(&self) -> bool {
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

pub(super) fn with_index(base: &[u64], idx: u64) -> Vec<u64> {
    let mut v = base.to_vec();
    v.push(idx);
    v
}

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
        let addr = crate::sensors::net::resolve_one(host, creds.port).await?;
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
