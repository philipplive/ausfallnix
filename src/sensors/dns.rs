use std::net::{IpAddr, SocketAddr};
use std::str::FromStr;
use std::time::{Duration, Instant};

use hickory_resolver::TokioAsyncResolver;
use hickory_resolver::config::{NameServerConfigGroup, ResolverConfig, ResolverOpts};
use hickory_resolver::proto::rr::RecordType;
use serde::Deserialize;

use super::{ChannelSpec, ChannelValue, Outcome, ms};

const RESPONSE_TIME: ChannelSpec = ChannelSpec::new("response_time", "Antwortzeit", Some("ms"), true);
const RECORDS: ChannelSpec = ChannelSpec::new("records", "Einträge", Some("#"), false);
pub(super) const CHANNELS: &[ChannelSpec] = &[RESPONSE_TIME, RECORDS];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    name: Option<String>,
    #[serde(default = "default_type")]
    record_type: String,
    server: Option<String>,
    expected: Option<String>,
}

fn default_type() -> String {
    "A".into()
}

pub struct Dns {
    name: String,
    record_type: RecordType,
    expected: Option<String>,
    resolver: Result<TokioAsyncResolver, String>,
}

impl Dns {
    pub fn new(cfg: Config, host: &str, timeout: Duration) -> Result<Self, String> {
        let record_type = RecordType::from_str(&cfg.record_type.to_uppercase())
            .map_err(|_| format!("Ungültiger record_type '{}'", cfg.record_type))?;

        let mut opts = ResolverOpts::default();
        opts.cache_size = 0;
        opts.timeout = timeout;
        opts.attempts = 1;

        let server = match &cfg.server {
            Some(s) => Some(parse_server(s)?),
            None => None,
        };
        // Der Resolver wird erst zur Laufzeit gebraucht; Fehler beim Lesen der System-Config
        // machen den Sensor down, nicht die API-Validierung.
        let resolver = match server {
            Some(addr) => {
                let group = NameServerConfigGroup::from_ips_clear(&[addr.ip()], addr.port(), true);
                Ok(TokioAsyncResolver::tokio(ResolverConfig::from_parts(None, vec![], group), opts))
            }
            None => hickory_resolver::system_conf::read_system_conf()
                .map(|(conf, _)| TokioAsyncResolver::tokio(conf, opts))
                .map_err(|e| format!("System-Resolver-Konfiguration nicht lesbar: {e}")),
        };

        Ok(Self {
            name: cfg.name.unwrap_or_else(|| host.to_string()),
            record_type,
            expected: cfg.expected,
            resolver,
        })
    }

    pub async fn run(&self) -> Outcome {
        let resolver = match &self.resolver {
            Ok(r) => r,
            Err(e) => return Outcome::down(e.clone()),
        };
        let start = Instant::now();
        let lookup = match resolver.lookup(self.name.as_str(), self.record_type).await {
            Ok(l) => l,
            Err(e) => return Outcome::down(format!("{} {}: {e}", self.record_type, self.name)),
        };
        let t = ms(start.elapsed());
        let answers: Vec<String> = lookup.iter().map(|r| r.to_string()).collect();
        let values = vec![
            ChannelValue { spec: RESPONSE_TIME, value: t },
            ChannelValue { spec: RECORDS, value: answers.len() as f64 },
        ];
        if let Some(exp) = &self.expected {
            if !answers.iter().any(|a| a.trim_end_matches('.') == exp.trim_end_matches('.')) {
                return Outcome::down_with(format!("erwartet '{exp}', erhalten [{}]", answers.join(", ")), values);
            }
        }
        Outcome::up(format!("{} {} -> {}", self.record_type, self.name, answers.join(", ")), values)
    }
}

fn parse_server(s: &str) -> Result<SocketAddr, String> {
    if let Ok(a) = s.parse::<SocketAddr>() {
        return Ok(a);
    }
    s.parse::<IpAddr>()
        .map(|ip| SocketAddr::new(ip, 53))
        .map_err(|_| format!("Ungültiger server '{s}', erwartet IP oder IP:Port"))
}
