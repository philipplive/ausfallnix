//! Sensor `snmp_cpu`: CPU-Last

use super::*;

const CPU_LOAD: ChannelSpec = ChannelSpec::new("cpu_load", "CPU-Last", Some("%"), true);
const CPU_MAX: ChannelSpec = ChannelSpec::new("cpu_max", "CPU-Last max. Kern", Some("%"), false);
const CPU_CORES: ChannelSpec = ChannelSpec::new("cores", "Kerne", Some("#"), false);
pub(in crate::sensors) const CPU_CHANNELS: &[ChannelSpec] = &[CPU_LOAD, CPU_MAX, CPU_CORES];

pub(super) async fn cpu(client: &mut Client) -> Result<Outcome, String> {
    let loads: Vec<f64> = client
        .walk(HR_PROCESSOR_LOAD, 1024)
        .await?
        .iter()
        .filter_map(|(_, v)| v.as_f64())
        .collect();
    if !loads.is_empty() {
        let avg = round2(loads.iter().sum::<f64>() / loads.len() as f64);
        let max = loads.iter().copied().fold(0.0, f64::max);
        return Ok(Outcome::up(
            format!("{avg}% Ø über {} Kerne, max. {max}%", loads.len()),
            vec![
                ChannelValue { spec: CPU_LOAD, value: avg },
                ChannelValue { spec: CPU_MAX, value: max },
                ChannelValue { spec: CPU_CORES, value: loads.len() as f64 },
            ],
        ));
    }
    // Fallback: UCD-SNMP-MIB (net-snmp)
    let vars = client.get(&[UCD_SS_CPU_IDLE.to_vec()]).await?;
    match vars.first().and_then(|(_, v)| v.as_f64()) {
        Some(idle) => {
            let load = round2(100.0 - idle);
            Ok(Outcome::up(format!("{load}% (UCD ssCpuIdle)"), vec![ChannelValue { spec: CPU_LOAD, value: load }]))
        }
        None => Ok(Outcome::down("weder HOST-RESOURCES hrProcessorLoad noch UCD ssCpuIdle verfügbar")),
    }
}
