//! Sensor `snmp_custom`: beliebige numerische OIDs, je OID ein Kanal

use super::*;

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
pub(super) struct CustomConfig {
    channels: Vec<CustomChannel>,
}

pub(super) struct Custom {
    channels: Vec<(Vec<u64>, CustomChannel)>,
    deltas: Deltas,
}

impl Custom {
    pub(super) fn new(cfg: CustomConfig) -> Result<Self, String> {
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

    pub(super) async fn run(&self, client: &mut Client) -> Result<Outcome, String> {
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
