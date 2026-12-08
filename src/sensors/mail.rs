//! Mailserver: SMTP, IMAP und POP3. Verbindung (unverschlüsselt, STARTTLS oder TLS),
//! Begrüssung prüfen und optional mit Benutzer/Passwort anmelden.

use std::sync::Arc;
use std::time::{Duration, Instant};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio_rustls::TlsConnector;

use super::{ChannelSpec, ChannelValue, Outcome, ms};

const RESPONSE_TIME: ChannelSpec = ChannelSpec::new("response_time", "Antwortzeit gesamt", Some("ms"), true);
const CONNECT_TIME: ChannelSpec = ChannelSpec::new("connect_time", "Verbindungsaufbau", Some("ms"), false);
pub(super) const CHANNELS: &[ChannelSpec] = &[RESPONSE_TIME, CONNECT_TIME];

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Proto {
    Smtp,
    Imap,
    Pop3,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Tls {
    None,
    StartTls,
    Implicit,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    port: Option<u16>,
    /// none | starttls | tls
    tls: Option<String>,
    #[serde(default = "yes")]
    verify_tls: bool,
    username: Option<String>,
    password: Option<String>,
    /// Text, der in der Begrüssung des Servers vorkommen muss
    expect_banner: Option<String>,
}

fn yes() -> bool {
    true
}

pub struct Mail {
    proto: Proto,
    host: String,
    port: u16,
    tls: Tls,
    verify: bool,
    login: Option<(String, String)>,
    expect: Option<String>,
    timeout: Duration,
}

impl Mail {
    pub fn new(proto: Proto, cfg: Config, host: &str, timeout: Duration) -> Result<Self, String> {
        let tls = match cfg.tls.as_deref().map(str::to_lowercase).as_deref() {
            None | Some("") => match proto {
                Proto::Smtp => Tls::None,
                _ => Tls::Implicit,
            },
            Some("none") => Tls::None,
            Some("starttls") => Tls::StartTls,
            Some("tls") | Some("ssl") => Tls::Implicit,
            Some(o) => return Err(format!("tls muss none, starttls oder tls sein (erhalten: '{o}')")),
        };
        let port = cfg.port.unwrap_or(match (proto, tls) {
            (Proto::Smtp, Tls::Implicit) => 465,
            (Proto::Smtp, Tls::StartTls) => 587,
            (Proto::Smtp, Tls::None) => 25,
            (Proto::Imap, Tls::Implicit) => 993,
            (Proto::Imap, _) => 143,
            (Proto::Pop3, Tls::Implicit) => 995,
            (Proto::Pop3, _) => 110,
        });
        if port == 0 {
            return Err("port darf nicht 0 sein".into());
        }
        let login = match (cfg.username.filter(|u| !u.is_empty()), cfg.password) {
            (Some(u), Some(p)) => Some((u, p)),
            (Some(_), None) => return Err("password ist erforderlich, wenn username gesetzt ist".into()),
            _ => None,
        };
        Ok(Self {
            proto,
            host: host.to_string(),
            port,
            tls,
            verify: cfg.verify_tls,
            login,
            expect: cfg.expect_banner.filter(|e| !e.is_empty()),
            timeout,
        })
    }

    pub async fn run(&self) -> Outcome {
        let start = Instant::now();
        let mut connect_ms = None;
        let r = tokio::time::timeout(self.timeout, self.session(&mut connect_ms)).await;
        let total = ms(start.elapsed());
        let mut values = Vec::new();
        if let Some(c) = connect_ms {
            values.push(ChannelValue { spec: CONNECT_TIME, value: c });
        }
        match r {
            Ok(Ok(msg)) => {
                values.push(ChannelValue { spec: RESPONSE_TIME, value: total });
                Outcome::up(format!("{msg} ({total:.0} ms)"), values)
            }
            Ok(Err(e)) => Outcome::down_with(e, values),
            Err(_) => Outcome::down_with("Zeitüberschreitung", values),
        }
    }

    async fn session(&self, connect_ms: &mut Option<f64>) -> Result<String, String> {
        let name = match self.proto {
            Proto::Smtp => "SMTP",
            Proto::Imap => "IMAP",
            Proto::Pop3 => "POP3",
        };
        let t = Instant::now();
        let tcp = super::net::connect_tcp(&self.host, self.port).await?;
        *connect_ms = Some(ms(t.elapsed()));

        let io: Box<dyn Io> = if self.tls == Tls::Implicit { self.wrap_tls(Box::new(tcp)).await? } else { Box::new(tcp) };
        let mut c = Conn { r: BufReader::new(io) };
        let mut notes: Vec<&str> = Vec::new();
        if self.tls == Tls::Implicit {
            notes.push("TLS");
        }

        // Begrüssung
        let banner = match self.proto {
            Proto::Smtp => c.smtp_reply(220).await?,
            Proto::Imap => c.expect_prefix("* OK").await?,
            Proto::Pop3 => c.expect_prefix("+OK").await?,
        };
        if let Some(exp) = &self.expect {
            if !banner.contains(exp.as_str()) {
                return Err(format!("Begrüssung enthält '{exp}' nicht: {}", short(&banner)));
            }
        }

        if self.proto == Proto::Smtp {
            c.send("EHLO ausfallnix").await?;
            c.smtp_reply(250).await?;
        }

        if self.tls == Tls::StartTls {
            match self.proto {
                Proto::Smtp => {
                    c.send("STARTTLS").await?;
                    c.smtp_reply(220).await?;
                }
                Proto::Imap => {
                    c.send("a1 STARTTLS").await?;
                    c.imap_tagged("a1").await?;
                }
                Proto::Pop3 => {
                    c.send("STLS").await?;
                    c.expect_prefix("+OK").await?;
                }
            }
            let inner = c.r.into_inner();
            c = Conn { r: BufReader::new(self.wrap_tls(inner).await?) };
            notes.push("STARTTLS");
            if self.proto == Proto::Smtp {
                c.send("EHLO ausfallnix").await?;
                c.smtp_reply(250).await?;
            }
        }

        if let Some((user, pass)) = &self.login {
            match self.proto {
                Proto::Smtp => {
                    let token = base64(format!("\0{user}\0{pass}").as_bytes());
                    c.send(&format!("AUTH PLAIN {token}")).await?;
                    c.smtp_reply(235).await.map_err(|e| format!("Anmeldung fehlgeschlagen: {e}"))?;
                }
                Proto::Imap => {
                    c.send(&format!("a2 LOGIN {} {}", imap_quote(user), imap_quote(pass))).await?;
                    c.imap_tagged("a2").await.map_err(|e| format!("Anmeldung fehlgeschlagen: {e}"))?;
                }
                Proto::Pop3 => {
                    c.send(&format!("USER {user}")).await?;
                    c.expect_prefix("+OK").await.map_err(|e| format!("Anmeldung fehlgeschlagen: {e}"))?;
                    c.send(&format!("PASS {pass}")).await?;
                    c.expect_prefix("+OK").await.map_err(|e| format!("Anmeldung fehlgeschlagen: {e}"))?;
                }
            }
            notes.push("Anmeldung ok");
        }

        // Sauber abmelden (Fehler hier sind egal)
        let _ = match self.proto {
            Proto::Smtp => c.send("QUIT").await,
            Proto::Imap => c.send("a3 LOGOUT").await,
            Proto::Pop3 => c.send("QUIT").await,
        };

        let extra = if notes.is_empty() { String::new() } else { format!(" · {}", notes.join(" · ")) };
        Ok(format!("{name} {}{extra}", short(&banner)))
    }

    async fn wrap_tls(&self, io: Box<dyn Io>) -> Result<Box<dyn Io>, String> {
        let config = rustls::ClientConfig::builder_with_provider(super::ssl::provider())
            .with_safe_default_protocol_versions()
            .map_err(|e| e.to_string())?;
        let config = if self.verify {
            config.with_webpki_verifier(super::ssl::webpki()).with_no_client_auth()
        } else {
            config.dangerous().with_custom_certificate_verifier(Arc::new(AcceptAll)).with_no_client_auth()
        };
        let name = ServerName::try_from(self.host.clone()).map_err(|e| format!("Ungültiger Hostname: {e}"))?;
        let tls = TlsConnector::from(Arc::new(config)).connect(name, io).await.map_err(|e| format!("TLS: {e}"))?;
        Ok(Box::new(tls))
    }
}

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

struct Conn {
    r: BufReader<Box<dyn Io>>,
}

impl Conn {
    async fn line(&mut self) -> Result<String, String> {
        // Höchstens MAX_LINE Bytes lesen (ein Dienst, der nie ein Zeilenende schickt, darf den Speicher nicht füllen)
        const MAX_LINE: u64 = 8192;
        let mut buf = Vec::new();
        let n = (&mut self.r).take(MAX_LINE + 1).read_until(b'\n', &mut buf).await.map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("Verbindung vom Server geschlossen".into());
        }
        if buf.len() as u64 > MAX_LINE {
            return Err("Antwortzeile zu lang".into());
        }
        Ok(String::from_utf8_lossy(&buf).trim_end().to_string())
    }

    async fn send(&mut self, cmd: &str) -> Result<(), String> {
        let w = self.r.get_mut();
        w.write_all(cmd.as_bytes()).await.map_err(|e| e.to_string())?;
        w.write_all(b"\r\n").await.map_err(|e| e.to_string())?;
        w.flush().await.map_err(|e| e.to_string())
    }

    /// SMTP-Antwort (ggf. mehrzeilig "250-…" bis "250 …") mit erwartetem Code
    async fn smtp_reply(&mut self, expect: u16) -> Result<String, String> {
        let mut first = String::new();
        loop {
            let l = self.line().await?;
            if first.is_empty() {
                first = l.clone();
            }
            let code: u16 = l.get(..3).and_then(|c| c.parse().ok()).ok_or_else(|| format!("Ungültige Antwort: {}", short(&l)))?;
            if l.as_bytes().get(3) == Some(&b'-') {
                continue;
            }
            if code != expect {
                return Err(format!("erwartet {expect}, erhalten: {}", short(&l)));
            }
            return Ok(first);
        }
    }

    async fn expect_prefix(&mut self, prefix: &str) -> Result<String, String> {
        let l = self.line().await?;
        if l.starts_with(prefix) { Ok(l) } else { Err(format!("Unerwartete Antwort: {}", short(&l))) }
    }

    /// Wartet auf die getaggte IMAP-Antwort (ungetaggte "* …" werden übersprungen)
    async fn imap_tagged(&mut self, tag: &str) -> Result<String, String> {
        loop {
            let l = self.line().await?;
            if let Some(rest) = l.strip_prefix(tag).map(str::trim_start) {
                return if rest.starts_with("OK") { Ok(l) } else { Err(short(rest)) };
            }
        }
    }
}

fn short(s: &str) -> String {
    let s = s.trim();
    if s.chars().count() > 100 { format!("{}…", s.chars().take(100).collect::<String>()) } else { s.to_string() }
}

fn imap_quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

fn base64(input: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(T[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Für `verify_tls: false`: jedes Zertifikat akzeptieren.
#[derive(Debug)]
struct AcceptAll;

impl ServerCertVerifier for AcceptAll {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        d: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(m, c, d, &super::ssl::provider().signature_verification_algorithms)
    }
    fn verify_tls13_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        d: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(m, c, d, &super::ssl::provider().signature_verification_algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        super::ssl::provider().signature_verification_algorithms.supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::base64;

    #[test]
    fn base64_works() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"\0user\0pass"), "AHVzZXIAcGFzcw==");
    }
}
