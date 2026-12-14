//! Sensor `snmp_storage`: Disks und Speicher aus hrStorageTable

use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StorageConfig {
    /// hrStorageDescr, z.B. "/", "/var", "Physical memory", "C:\\ Label:..."
    storage: String,
}

pub(super) struct Storage {
    cfg: StorageConfig,
    index: Mutex<Option<u64>>,
}

const FREE_PCT: ChannelSpec = ChannelSpec::with_limits("free_percent", "Frei", Some("%"), true, Limits {
    enabled: true,
    max_error: None,
    max_warning: None,
    min_warning: Some(10.0),
    min_error: Some(5.0),
    message: None,
});
const FREE_BYTES: ChannelSpec = ChannelSpec::new("free_bytes", "Frei", Some("bytes"), false);
const USED_BYTES: ChannelSpec = ChannelSpec::new("used_bytes", "Belegt", Some("bytes"), false);
const TOTAL_BYTES: ChannelSpec = ChannelSpec::new("total_bytes", "Total", Some("bytes"), false);
pub(in crate::sensors) const STORAGE_CHANNELS: &[ChannelSpec] = &[FREE_PCT, FREE_BYTES, USED_BYTES, TOTAL_BYTES];

/// hrStorageSize/Used sind Integer32 und laufen bei grossen Volumes ins Negative.
pub(super) fn unsigned32(v: f64) -> f64 {
    if v < 0.0 { v + 4_294_967_296.0 } else { v }
}

impl Storage {
    pub(super) fn new(cfg: StorageConfig) -> Result<Self, String> {
        if cfg.storage.trim().is_empty() {
            return Err("storage darf nicht leer sein".into());
        }
        Ok(Self { cfg, index: Mutex::new(None) })
    }

    pub(super) async fn run(&self, client: &mut Client) -> Result<Outcome, String> {
        let cached = *self.index.lock().unwrap();
        let idx = match cached {
            Some(i) => i,
            None => {
                let rows = client.walk(&col(HR_STORAGE_ENTRY, 3), 1000).await?;
                let found = rows.iter().find(|(_, v)| v.as_text() == self.cfg.storage).map(|(o, _)| *o.last().unwrap());
                let Some(i) = found else {
                    return Ok(Outcome::down(format!("Speicher '{}' nicht in hrStorageDescr gefunden", self.cfg.storage)));
                };
                *self.index.lock().unwrap() = Some(i);
                i
            }
        };
        let oids = [cell(HR_STORAGE_ENTRY, 3, idx), cell(HR_STORAGE_ENTRY, 4, idx), cell(HR_STORAGE_ENTRY, 5, idx), cell(HR_STORAGE_ENTRY, 6, idx)];
        let vars = client.get(&oids).await?;
        let get = |o: &Vec<u64>| vars.iter().find(|(x, _)| x == o).map(|(_, v)| v.clone()).unwrap_or(Val::NoSuchObject);
        let descr = get(&oids[0]);
        if descr.is_missing() || descr.as_text() != self.cfg.storage {
            *self.index.lock().unwrap() = None;
            return Ok(Outcome::down(format!("Speicher '{}' hat den Index gewechselt, wird neu gesucht", self.cfg.storage)));
        }
        let units = get(&oids[1]).as_f64().unwrap_or(0.0);
        let size = unsigned32(get(&oids[2]).as_f64().unwrap_or(0.0)) * units;
        let used = unsigned32(get(&oids[3]).as_f64().unwrap_or(0.0)) * units;
        if size <= 0.0 {
            return Ok(Outcome::down(format!("{}: Grösse ist 0", self.cfg.storage)));
        }
        let free = (size - used).max(0.0);
        let pct = round2(free / size * 100.0);
        Ok(Outcome::up(
            format!("{}: {} von {} frei ({pct}%)", self.cfg.storage, fmt_bytes(free), fmt_bytes(size)),
            vec![
                ChannelValue { spec: FREE_PCT, value: pct },
                ChannelValue { spec: FREE_BYTES, value: free },
                ChannelValue { spec: USED_BYTES, value: used },
                ChannelValue { spec: TOTAL_BYTES, value: size },
            ],
        ))
    }
}
