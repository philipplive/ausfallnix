use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{CertificateError, DigitallySignedStruct, SignatureScheme};
use serde::Deserialize;
use tokio_rustls::TlsConnector;

use super::{ChannelSpec, ChannelValue, Limits, Outcome, ms};

const DAYS: ChannelSpec = ChannelSpec::with_limits("days_remaining", "Tage bis Ablauf", Some("days"), true, Limits {
    enabled: true,
    max_error: None,
    max_warning: None,
    min_warning: Some(30.0),
    min_error: Some(7.0),
    message: None,
});
const HANDSHAKE: ChannelSpec = ChannelSpec::new("handshake_time", "TLS-Handshake", Some("ms"), false);
pub(super) const CHANNELS: &[ChannelSpec] = &[DAYS, HANDSHAKE];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "default_port")]
    port: u16,
    sni: Option<String>,
    #[serde(default = "yes")]
    verify_hostname: bool,
    #[serde(default = "yes")]
    verify_chain: bool,
}

fn default_port() -> u16 {
    443
}

fn yes() -> bool {
    true
}

pub struct Ssl {
    host: String,
    port: u16,
    sni: ServerName<'static>,
    verify_hostname: bool,
    verify_chain: bool,
    timeout: Duration,
}

pub(super) fn provider() -> Arc<CryptoProvider> {
    static P: OnceLock<Arc<CryptoProvider>> = OnceLock::new();
    P.get_or_init(|| Arc::new(rustls::crypto::ring::default_provider())).clone()
}

pub(super) fn webpki() -> Arc<WebPkiServerVerifier> {
    static V: OnceLock<Arc<WebPkiServerVerifier>> = OnceLock::new();
    V.get_or_init(|| {
        let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
        WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider())
            .build()
            .expect("building webpki verifier")
    })
    .clone()
}

/// Akzeptiert jedes Zertifikat, merkt sich aber das Ergebnis der regulären Prüfung,
/// damit wir auch bei ungültigen Zertifikaten das Ablaufdatum auslesen können.
#[derive(Debug)]
struct RecordingVerifier {
    inner: Arc<WebPkiServerVerifier>,
    error: Mutex<Option<rustls::Error>>,
}

impl ServerCertVerifier for RecordingVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if let Err(e) = self.inner.verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now) {
            *self.error.lock().unwrap() = Some(e);
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

fn is_name_error(e: &rustls::Error) -> bool {
    matches!(
        e,
        rustls::Error::InvalidCertificate(CertificateError::NotValidForName)
            | rustls::Error::InvalidCertificate(CertificateError::NotValidForNameContext { .. })
    )
}

impl Ssl {
    pub fn new(cfg: Config, host: &str, timeout: Duration) -> Result<Self, String> {
        let sni = cfg.sni.unwrap_or_else(|| host.to_string());
        let sni = ServerName::try_from(sni.clone()).map_err(|_| format!("Ungültiger sni '{sni}'"))?;
        Ok(Self {
            host: host.to_string(),
            port: cfg.port,
            sni,
            verify_hostname: cfg.verify_hostname,
            verify_chain: cfg.verify_chain,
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
        let tcp = match super::net::connect_tcp(&self.host, self.port).await {
            Ok(s) => s,
            Err(e) => return Outcome::down(e),
        };

        let verifier = Arc::new(RecordingVerifier { inner: webpki(), error: Mutex::new(None) });
        let config = match rustls::ClientConfig::builder_with_provider(provider()).with_safe_default_protocol_versions() {
            Ok(b) => b.dangerous().with_custom_certificate_verifier(verifier.clone()).with_no_client_auth(),
            Err(e) => return Outcome::down(e.to_string()),
        };

        let start = Instant::now();
        let tls = match TlsConnector::from(Arc::new(config)).connect(self.sni.clone(), tcp).await {
            Ok(s) => s,
            Err(e) => return Outcome::down(format!("TLS-Handshake: {e}")),
        };
        let handshake = ms(start.elapsed());

        let Some(der) = tls.get_ref().1.peer_certificates().and_then(|c| c.first()) else {
            return Outcome::down("Kein Zertifikat erhalten");
        };
        let cert = match x509_parser::parse_x509_certificate(der) {
            Ok((_, c)) => c,
            Err(e) => return Outcome::down(format!("Zertifikat nicht lesbar: {e}")),
        };

        let not_after = cert.validity().not_after.timestamp();
        let days = ((not_after - chrono::Utc::now().timestamp()) as f64 / 86400.0 * 10.0).round() / 10.0;
        let cn = cert
            .subject()
            .iter_common_name()
            .next()
            .and_then(|cn| cn.as_str().ok())
            .unwrap_or("?")
            .to_string();
        let expires = chrono::DateTime::from_timestamp(not_after, 0)
            .map(|d| d.format("%Y-%m-%d").to_string())
            .unwrap_or_default();

        let values = vec![
            ChannelValue { spec: DAYS, value: days },
            ChannelValue { spec: HANDSHAKE, value: handshake },
        ];
        let summary = format!("CN={cn}, läuft ab am {expires} ({days:.0} Tage)");

        if let Some(err) = verifier.error.lock().unwrap().take() {
            let relevant = if is_name_error(&err) { self.verify_hostname } else { self.verify_chain };
            if relevant {
                return Outcome::down_with(format!("{err}; {summary}"), values);
            }
        }
        Outcome::up(summary, values)
    }
}
