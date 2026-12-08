use std::time::{Duration, Instant};

use serde::Deserialize;

use super::{ChannelSpec, ChannelValue, Outcome, ms};

const CONNECT_TIME: ChannelSpec = ChannelSpec::new("connect_time", "Verbindungsaufbau", Some("ms"), true);
pub(super) const CHANNELS: &[ChannelSpec] = &[CONNECT_TIME];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    port: u16,
}

pub struct Tcp {
    host: String,
    port: u16,
    timeout: Duration,
}

impl Tcp {
    pub fn new(cfg: Config, host: &str, timeout: Duration) -> Result<Self, String> {
        if cfg.port == 0 {
            return Err("port darf nicht 0 sein".into());
        }
        Ok(Self { host: host.to_string(), port: cfg.port, timeout })
    }

    pub async fn run(&self) -> Outcome {
        let start = Instant::now();
        match tokio::time::timeout(self.timeout, super::net::connect_tcp(&self.host, self.port)).await {
            Ok(Ok(_)) => {
                let t = ms(start.elapsed());
                Outcome::up(format!("Port {} offen ({t:.0} ms)", self.port), vec![ChannelValue { spec: CONNECT_TIME, value: t }])
            }
            Ok(Err(e)) => Outcome::down(e),
            Err(_) => Outcome::down(format!("Port {}: Zeitüberschreitung", self.port)),
        }
    }
}
