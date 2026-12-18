use std::collections::BTreeMap;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use serde::Deserialize;

use super::{ChannelSpec, ChannelValue, Outcome, ms};

const RESPONSE_TIME: ChannelSpec = ChannelSpec::new("response_time", "Antwortzeit", Some("ms"), true);
const BYTES: ChannelSpec = ChannelSpec::new("bytes", "Grösse", Some("bytes"), false);
/// Mehr wird vom Body nicht gelesen (Kanal "Grösse" und Keyword-Suche beziehen sich dann auf diesen Anfang)
const MAX_BODY_BYTES: usize = 10 * 1024 * 1024;
const STATUS_CODE: ChannelSpec = ChannelSpec::new("status_code", "HTTP-Status", Some("code"), false);
pub(super) const CHANNELS: &[ChannelSpec] = &[RESPONSE_TIME, BYTES, STATUS_CODE];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    url: Option<String>,
    #[serde(default = "default_method")]
    method: String,
    expected_status: Option<Vec<u16>>,
    keyword: Option<String>,
    keyword_absent: Option<String>,
    #[serde(default = "yes")]
    verify_tls: bool,
    #[serde(default = "yes")]
    follow_redirects: bool,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    body: Option<String>,
}

fn default_method() -> String {
    "GET".into()
}

fn yes() -> bool {
    true
}

pub struct Http {
    cfg: Config,
    url: reqwest::Url,
    method: reqwest::Method,
    client: reqwest::Client,
    timeout: Duration,
}

/// Geteilte Clients, je einer pro Kombination aus TLS-Prüfung und Redirect-Verhalten.
/// Ein Client pro Sensor kostet bei vielen Sensoren viel Speicher (TLS-Konfiguration, Connector);
/// das Timeout wird pro Request gesetzt.
static CLIENTS: [OnceLock<Result<reqwest::Client, String>>; 4] =
    [OnceLock::new(), OnceLock::new(), OnceLock::new(), OnceLock::new()];

fn shared_client(verify_tls: bool, follow_redirects: bool) -> Result<reqwest::Client, String> {
    CLIENTS[usize::from(verify_tls) * 2 + usize::from(follow_redirects)]
        .get_or_init(|| {
            reqwest::Client::builder()
                .danger_accept_invalid_certs(!verify_tls)
                .redirect(if follow_redirects {
                    reqwest::redirect::Policy::limited(10)
                } else {
                    reqwest::redirect::Policy::none()
                })
                // Kein Connection-Reuse: jede Messung enthält den Verbindungsaufbau
                .pool_max_idle_per_host(0)
                .dns_resolver(super::net::reqwest_resolver())
                // Nicht CARGO_PKG_VERSION: massgebend ist die Datei `VERSION`
                .user_agent(format!("ausfallnix/{}", crate::VERSION))
                .build()
                .map_err(|e| e.to_string())
        })
        .clone()
}

impl Http {
    pub fn new(cfg: Config, host: &str, timeout: Duration) -> Result<Self, String> {
        let url = cfg.url.clone().unwrap_or_else(|| format!("http://{host}/"));
        let url = reqwest::Url::parse(&url).map_err(|e| format!("Ungültige url '{url}': {e}"))?;
        let method = reqwest::Method::from_bytes(cfg.method.to_uppercase().as_bytes())
            .map_err(|_| format!("Ungültige method '{}'", cfg.method))?;
        let client = shared_client(cfg.verify_tls, cfg.follow_redirects)?;
        Ok(Self { cfg, url, method, client, timeout })
    }

    pub async fn run(&self) -> Outcome {
        let start = Instant::now();
        let mut req = self.client.request(self.method.clone(), self.url.clone()).timeout(self.timeout);
        for (k, v) in &self.cfg.headers {
            req = req.header(k, v);
        }
        if let Some(b) = &self.cfg.body {
            req = req.body(b.clone());
        }

        let resp = match req.send().await {
            Ok(r) => r,
            // without_url: Zugangsdaten in der URL gehören nicht in die Statusmeldung
            Err(e) => return Outcome::down(error_chain(&e.without_url())),
        };
        let status = resp.status();
        // Body mit Obergrenze lesen: ein grosser Download oder Endlos-Stream darf den Speicher nicht füllen
        let mut resp = resp;
        let mut body: Vec<u8> = Vec::new();
        let mut truncated = false;
        loop {
            match resp.chunk().await {
                Ok(Some(c)) => {
                    let room = MAX_BODY_BYTES - body.len();
                    if c.len() > room {
                        body.extend_from_slice(&c[..room]);
                        truncated = true;
                        break;
                    }
                    body.extend_from_slice(&c);
                }
                Ok(None) => break,
                Err(e) => return Outcome::down(format!("Lesen der Antwort: {}", error_chain(&e.without_url()))),
            }
        }
        drop(resp);
        let elapsed = start.elapsed();

        let values = vec![
            ChannelValue { spec: RESPONSE_TIME, value: ms(elapsed) },
            ChannelValue { spec: BYTES, value: body.len() as f64 },
            ChannelValue { spec: STATUS_CODE, value: f64::from(status.as_u16()) },
        ];

        let status_ok = match &self.cfg.expected_status {
            Some(list) => list.contains(&status.as_u16()),
            None => status.is_success() || status.is_redirection(),
        };
        if !status_ok {
            return Outcome::down_with(format!("HTTP {status}"), values);
        }

        if self.cfg.keyword.is_some() || self.cfg.keyword_absent.is_some() {
            let text = String::from_utf8_lossy(&body);
            if let Some(k) = &self.cfg.keyword {
                if !text.contains(k.as_str()) {
                    let note = if truncated { ", nur die ersten 10 MB durchsucht" } else { "" };
                    return Outcome::down_with(format!("Text '{k}' nicht gefunden (HTTP {}{note})", status.as_u16()), values);
                }
            }
            if let Some(k) = &self.cfg.keyword_absent {
                if text.contains(k.as_str()) {
                    return Outcome::down_with(format!("Unerwünschter Text '{k}' gefunden"), values);
                }
            }
        }

        Outcome::up(format!("HTTP {} in {:.0} ms", status.as_u16(), ms(elapsed)), values)
    }
}

fn error_chain(e: &dyn std::error::Error) -> String {
    let mut s = e.to_string();
    let mut src = e.source();
    while let Some(inner) = src {
        s.push_str(": ");
        s.push_str(&inner.to_string());
        src = inner.source();
    }
    s
}
