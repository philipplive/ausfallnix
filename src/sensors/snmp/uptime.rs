//! Sensor `snmp_uptime`

use super::*;

const UPTIME: ChannelSpec = ChannelSpec::new("uptime", "Uptime", Some("days"), true);
pub(in crate::sensors) const UPTIME_CHANNELS: &[ChannelSpec] = &[UPTIME];

pub(super) async fn uptime(client: &mut Client) -> Result<Outcome, String> {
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
