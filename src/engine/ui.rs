//! Daten für die Weboberfläche direkt aus dem Speicher der Engine:
//! ein kompakter Snapshot (spaltenweise) und gebündelte Live-Änderungen (für SSE).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::broadcast;

use super::Engine;
use super::topology::SensorDef;
use super::writer::StateRow;
use crate::models::Status;

/// Wie oft gesammelte Änderungen an die Clients gehen.
const FLUSH_EVERY: Duration = Duration::from_secs(1);

/// Status als kompakte Zahl; die UI hat dieselbe Tabelle.
pub fn status_code(s: Status) -> u8 {
    match s {
        Status::Unknown => 0,
        Status::Up => 1,
        Status::Warning => 2,
        Status::Down => 3,
        Status::DownAck => 4,
        Status::Paused => 5,
        Status::Unusual => 6,
    }
}

pub struct UiHub {
    /// Letzter Zustand pro Sensor seit dem letzten Versand
    pending: Mutex<HashMap<i64, StateRow>>,
    tx: broadcast::Sender<Arc<str>>,
    /// Laufnummer der Versände. Der Snapshot nennt die aktuelle Nummer, damit die UI ältere Deltas verwirft.
    seq: AtomicU64,
}

impl UiHub {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(256);
        Self { pending: Mutex::new(HashMap::new()), tx, seq: AtomicU64::new(0) }
    }

    /// Wird für jede Zustandsänderung aufgerufen. Kostet nichts, solange niemand zuschaut.
    pub fn record(&self, row: &StateRow) {
        if self.tx.receiver_count() > 0 {
            self.pending.lock().unwrap().insert(row.sensor_id, row.clone());
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Arc<str>> {
        self.tx.subscribe()
    }
}

fn ts(t: Option<chrono::DateTime<chrono::Utc>>) -> Value {
    t.map_or(Value::Null, |t| json!(t.timestamp()))
}

/// Schlüssel des primären Kanals (für die Anzeige des Hauptwerts).
fn primary_key(def: &SensorDef) -> Option<&str> {
    def.channels.iter().find(|(_, c)| c.is_primary).map(|(k, _)| k.as_str())
}

impl Engine {
    /// Kompletter Zustand für die UI, spaltenweise (Arrays statt Objekte), ohne DB-Zugriff.
    pub fn ui_snapshot(&self) -> Value {
        let topo = self.topology();
        let seq = self.ui.seq.load(Ordering::SeqCst);

        let g = &topo.groups_info;
        let d = &topo.devices_info;

        let mut sensors: Vec<&Arc<SensorDef>> = topo.sensors.values().collect();
        sensors.sort_unstable_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
        let n = sensors.len();
        let (mut id, mut dev, mut name, mut typ, mut prio, mut unit) =
            (Vec::with_capacity(n), Vec::with_capacity(n), Vec::with_capacity(n), Vec::with_capacity(n), Vec::with_capacity(n), Vec::with_capacity(n));
        let (mut status, mut since, mut checked, mut msg, mut value, mut interval) =
            (Vec::with_capacity(n), Vec::with_capacity(n), Vec::with_capacity(n), Vec::with_capacity(n), Vec::with_capacity(n), Vec::with_capacity(n));
        // Sensor selbst pausiert (nicht geerbt); für Pausieren/Fortsetzen im Kontextmenü
        let mut paused = Vec::with_capacity(n);
        {
            let rt = self.runtime.lock().unwrap();
            for s in &sensors {
                id.push(s.id);
                dev.push(s.device_id);
                name.push(s.name.as_str());
                typ.push(s.sensor_type.as_str());
                prio.push(s.priority);
                paused.push(s.paused_self);
                interval.push(s.settings.interval.as_secs());
                let pk = primary_key(s);
                unit.push(pk.and_then(|k| s.channels[k].unit.as_deref()));
                match rt.get(&s.id) {
                    Some(r) => {
                        status.push(status_code(r.status));
                        since.push(json!(r.status_since.timestamp()));
                        checked.push(ts(r.last_check_at));
                        msg.push(r.message.clone().map_or(Value::Null, Value::String));
                        value.push(pk.and_then(|k| r.last_values.get(k)).cloned().unwrap_or(Value::Null));
                    }
                    None => {
                        status.push(0);
                        since.push(Value::Null);
                        checked.push(Value::Null);
                        msg.push(Value::Null);
                        value.push(Value::Null);
                    }
                }
            }
        }

        json!({
            "seq": seq,
            "version": topo.structure_version.to_string(),
            "now": chrono::Utc::now().timestamp(),
            "groups": {
                "id": g.iter().map(|x| x.id).collect::<Vec<_>>(),
                "parent": g.iter().map(|x| x.parent_id).collect::<Vec<_>>(),
                "name": g.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(),
                "paused": g.iter().map(|x| x.paused).collect::<Vec<_>>(),
            },
            "devices": {
                "id": d.iter().map(|x| x.id).collect::<Vec<_>>(),
                "group": d.iter().map(|x| x.group_id).collect::<Vec<_>>(),
                "name": d.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(),
                "host": d.iter().map(|x| x.host.as_str()).collect::<Vec<_>>(),
                "paused": d.iter().map(|x| x.paused).collect::<Vec<_>>(),
            },
            "sensors": {
                "id": id, "device": dev, "name": name, "type": typ, "priority": prio, "interval": interval,
                "unit": unit, "paused": paused, "status": status, "since": since, "checked": checked, "message": msg, "value": value,
            },
        })
    }

    pub fn ui_subscribe(&self) -> broadcast::Receiver<Arc<str>> {
        self.ui.subscribe()
    }

    /// Kanal-ID des primären Kanals eines Sensors (für Sparklines).
    pub fn primary_channel(&self, sensor_id: i64) -> Option<i64> {
        let topo = self.topology();
        let s = topo.sensors.get(&sensor_id)?;
        primary_key(s).map(|k| s.channels[k].id)
    }

    /// Versendet gesammelte Änderungen und meldet Strukturänderungen.
    pub(super) async fn ui_loop(self: Arc<Self>) {
        let mut last_version = self.topology().structure_version;
        let mut tick = tokio::time::interval(FLUSH_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = tick.tick() => {}
                _ = self.shutdown.cancelled() => return,
            }
            let topo = self.topology();
            if topo.structure_version != last_version {
                last_version = topo.structure_version;
                let ev = json!({ "type": "topology", "version": last_version.to_string() });
                let _ = self.ui.tx.send(ev.to_string().into());
            }

            let rows: Vec<StateRow> = {
                let mut p = self.ui.pending.lock().unwrap();
                if p.is_empty() {
                    continue;
                }
                p.drain().map(|(_, r)| r).collect()
            };
            let seq = self.ui.seq.fetch_add(1, Ordering::SeqCst) + 1;
            if self.ui.tx.receiver_count() == 0 {
                continue;
            }
            // [id, status, since, checked, message, value]
            let items: Vec<Value> = rows
                .iter()
                .map(|r| {
                    let v = topo
                        .sensors
                        .get(&r.sensor_id)
                        .and_then(|s| primary_key(s))
                        .and_then(|k| r.last_values.get(k))
                        .cloned()
                        .unwrap_or(Value::Null);
                    json!([r.sensor_id, status_code(r.status), r.status_since.timestamp(), ts(r.last_check_at), r.message, v])
                })
                .collect();
            let ev = json!({ "type": "delta", "seq": seq, "s": items });
            let _ = self.ui.tx.send(ev.to_string().into());
        }
    }
}
