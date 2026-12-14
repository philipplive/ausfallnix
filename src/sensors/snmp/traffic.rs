//! Sensor `snmp_traffic`: Interface-Traffic, Auslastung, Fehler

use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TrafficConfig {
    if_index: Option<u64>,
    /// Name des Interfaces (ifName, ifDescr oder ifAlias, exakt)
    interface: Option<String>,
    #[serde(default = "yes")]
    require_oper_up: bool,
}

fn yes() -> bool {
    true
}

pub(super) struct Traffic {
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
pub(in crate::sensors) const TRAFFIC_CHANNELS: &[ChannelSpec] = &[
    TRAFFIC_TOTAL, TRAFFIC_IN, TRAFFIC_OUT, UTIL_IN, UTIL_OUT, ERRORS_IN, ERRORS_OUT, DISCARDS_IN, DISCARDS_OUT,
];

impl Traffic {
    pub(super) fn new(cfg: TrafficConfig) -> Result<Self, String> {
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

    pub(super) async fn run(&self, client: &mut Client) -> Result<Outcome, String> {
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
