use std::net::IpAddr;
use std::sync::OnceLock;
use std::time::Duration;

use serde::Deserialize;
use surge_ping::{Client, ICMP, PingIdentifier, PingSequence};

use super::{ChannelSpec, ChannelValue, Outcome, ms};

const PING_TIME: ChannelSpec = ChannelSpec::new("ping_time", "Ping-Zeit", Some("ms"), true);
const PING_MIN: ChannelSpec = ChannelSpec::new("ping_min", "Minimum", Some("ms"), false);
const PING_MAX: ChannelSpec = ChannelSpec::new("ping_max", "Maximum", Some("ms"), false);
const LOSS: ChannelSpec = ChannelSpec::new("packet_loss", "Paketverlust", Some("%"), false);
pub(super) const CHANNELS: &[ChannelSpec] = &[PING_TIME, PING_MIN, PING_MAX, LOSS];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "default_count")]
    count: u16,
}

fn default_count() -> u16 {
    3
}

pub struct Ping {
    host: String,
    count: u16,
    per_ping_timeout: Duration,
}

// Ein ICMP-Socket pro Adressfamilie für den ganzen Prozess
static CLIENT_V4: OnceLock<Result<Client, String>> = OnceLock::new();
static CLIENT_V6: OnceLock<Result<Client, String>> = OnceLock::new();

fn client(ip: IpAddr) -> Result<&'static Client, String> {
    let (cell, kind) = match ip {
        IpAddr::V4(_) => (&CLIENT_V4, ICMP::V4),
        IpAddr::V6(_) => (&CLIENT_V6, ICMP::V6),
    };
    cell.get_or_init(|| {
        let cfg = surge_ping::Config::builder().kind(kind).build();
        Client::new(&cfg).map_err(|e| format!("ICMP-Socket kann nicht geöffnet werden: {e}"))
    })
    .as_ref()
    .map_err(Clone::clone)
}

impl Ping {
    pub fn new(cfg: Config, host: &str, timeout: Duration) -> Result<Self, String> {
        if cfg.count == 0 || cfg.count > 20 {
            return Err("count muss zwischen 1 und 20 liegen".into());
        }
        let per_ping_timeout = (timeout / cfg.count as u32).clamp(Duration::from_millis(500), Duration::from_secs(2));
        Ok(Self { host: host.to_string(), count: cfg.count, per_ping_timeout })
    }

    pub async fn run(&self) -> Outcome {
        let ip = match super::net::resolve_one(&self.host, 0).await {
            Ok(a) => a.ip(),
            Err(e) => return Outcome::down(e),
        };
        let client = match client(ip) {
            Ok(c) => c,
            Err(e) => return Outcome::down(e),
        };

        let mut pinger = client.pinger(ip, PingIdentifier(rand::random())).await;
        pinger.timeout(self.per_ping_timeout);
        let payload = [0u8; 56];
        let mut rtts = Vec::with_capacity(self.count as usize);
        for seq in 0..self.count {
            if let Ok((_, rtt)) = pinger.ping(PingSequence(seq), &payload).await {
                rtts.push(rtt);
            }
        }

        let lost = self.count as usize - rtts.len();
        let loss = lost as f64 * 100.0 / self.count as f64;
        if rtts.is_empty() {
            return Outcome::down_with(
                format!("{ip}: 100% Paketverlust"),
                vec![ChannelValue { spec: LOSS, value: loss }],
            );
        }
        let avg = rtts.iter().sum::<Duration>() / rtts.len() as u32;
        let min = *rtts.iter().min().unwrap();
        let max = *rtts.iter().max().unwrap();
        Outcome::up(
            format!("{ip}: {:.1} ms, {loss:.0}% Verlust", ms(avg)),
            vec![
                ChannelValue { spec: PING_TIME, value: ms(avg) },
                ChannelValue { spec: PING_MIN, value: ms(min) },
                ChannelValue { spec: PING_MAX, value: ms(max) },
                ChannelValue { spec: LOSS, value: loss },
            ],
        )
    }
}
