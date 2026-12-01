//! Lädt die Konfiguration aus der DB und berechnet pro Sensor die effektiven
//! (vererbten) Einstellungen, Pausen, Wartungsfenster, Abhängigkeiten und Trigger.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::PgConnection;

use crate::models::{ObjectKind, Settings, Status};
use crate::sensors::Limits;

#[derive(Debug, Clone)]
pub struct Pause {
    pub what: String,
    pub reason: Option<String>,
    pub until: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub struct Window {
    pub starts_at: DateTime<Utc>,
    pub ends_at: DateTime<Utc>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ChannelDef {
    pub id: i64,
    pub name: String,
    pub unit: Option<String>,
    pub is_primary: bool,
    pub limits: Limits,
}

/// Gruppe (nur Anzeige-Infos, für die UI).
#[derive(Debug, Clone)]
pub struct GroupInfo {
    pub id: i64,
    pub parent_id: Option<i64>,
    pub name: String,
    pub paused: bool,
    pub position: i32,
}

/// Gerät (nur Anzeige-Infos, für die UI).
#[derive(Debug, Clone)]
pub struct DeviceInfo {
    pub id: i64,
    pub group_id: i64,
    pub name: String,
    pub host: String,
    pub paused: bool,
}

#[derive(Debug, Clone)]
pub struct SensorDef {
    pub id: i64,
    pub name: String,
    pub device_id: i64,
    pub device_name: String,
    pub host: String,
    pub sensor_type: String,
    pub config: Value,
    pub settings: Settings,
    pub priority: i16,
    /// Sensor selbst pausiert (nicht vererbt)
    pub paused_self: bool,
    pub pauses: Vec<Pause>,
    pub maintenance: Vec<Window>,
    pub deps: Vec<i64>,
    /// Root-Gruppe ... Gerät, Sensor; für Trigger-Vererbung
    pub path: Vec<(ObjectKind, i64)>,
    pub channels: HashMap<String, ChannelDef>,
    /// Ändert sich dieser Wert, wird der Sensor-Task neu gestartet.
    pub fingerprint: String,
}

impl SensorDef {
    /// Liefert die Begründung, falls der Sensor gerade pausiert oder in Wartung ist.
    pub fn active_pause(&self, now: DateTime<Utc>) -> Option<String> {
        for p in &self.pauses {
            if p.until.is_none_or(|u| u > now) {
                let mut msg = format!("Pausiert ({})", p.what);
                if let Some(r) = &p.reason {
                    msg.push_str(": ");
                    msg.push_str(r);
                }
                return Some(msg);
            }
        }
        for w in &self.maintenance {
            if w.starts_at <= now && now < w.ends_at {
                return Some(format!("Wartung: {}", w.reason.as_deref().unwrap_or("-")));
            }
        }
        None
    }
}

#[derive(Debug, Clone)]
pub struct Target {
    pub id: i64,
    pub name: String,
    pub kind: String,
    pub config: Value,
}

#[derive(Debug, Clone)]
pub struct Trigger {
    pub id: i64,
    pub statuses: Vec<Status>,
    pub delay: Duration,
    pub notify_recovery: bool,
}

#[derive(Debug, Default, Clone)]
pub struct Topology {
    pub sensors: HashMap<i64, Arc<SensorDef>>,
    /// Umkehrung von `deps`: wer hängt von Sensor X ab
    pub dependents: HashMap<i64, Vec<i64>>,
    pub triggers: HashMap<(ObjectKind, i64), Vec<Trigger>>,
    /// Heartbeat-Sensoren nach Token (für `/heartbeat/{token}`)
    pub heartbeat_tokens: HashMap<String, Vec<i64>>,
    /// Effektive Einstellungen und Host pro Gerät (für SNMP-Discovery)
    pub devices: HashMap<i64, (String, Settings)>,
    /// Anzeige-Infos für die UI
    pub groups_info: Vec<GroupInfo>,
    pub devices_info: Vec<DeviceInfo>,
    /// Hash über die für die UI sichtbare Struktur (Namen, Hierarchie, Typen, Kanäle).
    /// Ändert er sich, lädt die UI ihren Snapshot neu.
    pub structure_version: u64,
}

#[derive(sqlx::FromRow)]
struct GroupRow {
    id: i64,
    parent_id: Option<i64>,
    name: String,
    settings: Value,
    paused: bool,
    paused_until: Option<DateTime<Utc>>,
    pause_reason: Option<String>,
    position: i32,
}

#[derive(sqlx::FromRow)]
struct DeviceRow {
    id: i64,
    group_id: i64,
    name: String,
    host: String,
    settings: Value,
    master_sensor_id: Option<i64>,
    paused: bool,
    paused_until: Option<DateTime<Utc>>,
    pause_reason: Option<String>,
}

#[derive(sqlx::FromRow)]
struct SensorRow {
    id: i64,
    device_id: i64,
    name: String,
    sensor_type: String,
    config: Value,
    settings: Value,
    paused: bool,
    paused_until: Option<DateTime<Utc>>,
    pause_reason: Option<String>,
    priority: i16,
}

#[derive(sqlx::FromRow)]
struct ChannelRow {
    id: i64,
    sensor_id: i64,
    key: String,
    name: String,
    unit: Option<String>,
    is_primary: bool,
    limits_enabled: bool,
    limit_max_error: Option<f64>,
    limit_max_warning: Option<f64>,
    limit_min_warning: Option<f64>,
    limit_min_error: Option<f64>,
    limit_message: Option<String>,
}

#[derive(sqlx::FromRow)]
struct TriggerRow {
    id: i64,
    object_kind: String,
    object_id: i64,
    statuses: Vec<String>,
    delay_seconds: i32,
    notify_recovery: bool,
}

pub async fn load(conn: &mut PgConnection) -> anyhow::Result<Topology> {
    let groups: Vec<GroupRow> = sqlx::query_as(
        "SELECT id, parent_id, name, settings, paused, paused_until, pause_reason, position FROM groups",
    )
    .fetch_all(&mut *conn)
    .await?;
    let devices: Vec<DeviceRow> = sqlx::query_as(
        "SELECT id, group_id, name, host, settings, master_sensor_id, paused, paused_until, pause_reason FROM devices",
    )
    .fetch_all(&mut *conn)
    .await?;
    let sensors: Vec<SensorRow> = sqlx::query_as(
        "SELECT id, device_id, name, sensor_type, config, settings, paused, paused_until, pause_reason, priority FROM sensors",
    )
    .fetch_all(&mut *conn)
    .await?;
    let channels: Vec<ChannelRow> = sqlx::query_as(
        "SELECT id, sensor_id, key, name, unit, is_primary, limits_enabled, limit_max_error, limit_max_warning,
                limit_min_warning, limit_min_error, limit_message FROM channels",
    )
    .fetch_all(&mut *conn)
    .await?;
    let deps: Vec<(String, i64, i64)> =
        sqlx::query_as("SELECT object_kind::text, object_id, depends_on FROM dependencies")
            .fetch_all(&mut *conn)
            .await?;
    let windows: Vec<(String, i64, DateTime<Utc>, DateTime<Utc>, Option<String>)> = sqlx::query_as(
        "SELECT object_kind::text, object_id, starts_at, ends_at, reason FROM maintenance_windows WHERE ends_at > now()",
    )
    .fetch_all(&mut *conn)
    .await?;
    let trigger_rows: Vec<TriggerRow> = sqlx::query_as(
        "SELECT tr.id, tr.object_kind::text AS object_kind, tr.object_id, tr.statuses::text[] AS statuses,
                tr.delay_seconds, tr.notify_recovery
         FROM notification_triggers tr JOIN notification_targets t ON t.id = tr.target_id
         WHERE tr.enabled AND t.enabled",
    )
    .fetch_all(&mut *conn)
    .await?;

    Ok(build(groups, devices, sensors, channels, deps, windows, trigger_rows))
}

fn build(
    groups: Vec<GroupRow>,
    devices: Vec<DeviceRow>,
    sensors: Vec<SensorRow>,
    channels: Vec<ChannelRow>,
    deps: Vec<(String, i64, i64)>,
    windows: Vec<(String, i64, DateTime<Utc>, DateTime<Utc>, Option<String>)>,
    trigger_rows: Vec<TriggerRow>,
) -> Topology {
    let groups: HashMap<i64, GroupRow> = groups.into_iter().map(|g| (g.id, g)).collect();
    let devices: HashMap<i64, DeviceRow> = devices.into_iter().map(|d| (d.id, d)).collect();

    let mut deps_by_obj: HashMap<(ObjectKind, i64), Vec<i64>> = HashMap::new();
    for (k, id, on) in deps {
        if let Some(k) = ObjectKind::parse(&k) {
            deps_by_obj.entry((k, id)).or_default().push(on);
        }
    }
    let mut windows_by_obj: HashMap<(ObjectKind, i64), Vec<Window>> = HashMap::new();
    for (k, id, starts_at, ends_at, reason) in windows {
        if let Some(k) = ObjectKind::parse(&k) {
            windows_by_obj.entry((k, id)).or_default().push(Window { starts_at, ends_at, reason });
        }
    }
    let mut channels_by_sensor: HashMap<i64, HashMap<String, ChannelDef>> = HashMap::new();
    for c in channels {
        channels_by_sensor.entry(c.sensor_id).or_default().insert(
            c.key,
            ChannelDef {
                id: c.id,
                name: c.name,
                unit: c.unit,
                is_primary: c.is_primary,
                limits: Limits {
                    enabled: c.limits_enabled,
                    max_error: c.limit_max_error,
                    max_warning: c.limit_max_warning,
                    min_warning: c.limit_min_warning,
                    min_error: c.limit_min_error,
                    message: c.limit_message,
                },
            },
        );
    }

    // Gruppenpfad (Root zuerst) pro Gruppe
    let group_chain = |mut id: i64| -> Vec<&GroupRow> {
        let mut chain = Vec::new();
        let mut seen = HashSet::new();
        while let Some(g) = groups.get(&id) {
            if !seen.insert(id) {
                break;
            }
            chain.push(g);
            match g.parent_id {
                Some(p) => id = p,
                None => break,
            }
        }
        chain.reverse();
        chain
    };

    let mut topo = Topology::default();

    // Anzeige-Infos und Struktur-Hash für die UI
    let mut hasher = DefaultHasher::new();
    let mut gi: Vec<GroupInfo> = groups
        .values()
        .map(|g| GroupInfo { id: g.id, parent_id: g.parent_id, name: g.name.clone(), paused: g.paused, position: g.position })
        .collect();
    gi.sort_by(|a, b| a.position.cmp(&b.position).then_with(|| a.name.cmp(&b.name)).then(a.id.cmp(&b.id)));
    for g in &gi {
        (g.id, g.parent_id, &g.name, g.paused, g.position).hash(&mut hasher);
    }
    let mut di: Vec<DeviceInfo> = devices
        .values()
        .map(|d| DeviceInfo { id: d.id, group_id: d.group_id, name: d.name.clone(), host: d.host.clone(), paused: d.paused })
        .collect();
    di.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
    for d in &di {
        (d.id, d.group_id, &d.name, &d.host, d.paused).hash(&mut hasher);
    }
    topo.groups_info = gi;
    topo.devices_info = di;

    for dev in devices.values() {
        let mut settings = Settings::default();
        for g in group_chain(dev.group_id) {
            settings.apply(&g.settings);
        }
        settings.apply(&dev.settings);
        topo.devices.insert(dev.id, (dev.host.clone(), settings));
    }

    for s in sensors {
        let Some(dev) = devices.get(&s.device_id) else { continue };
        let chain = group_chain(dev.group_id);

        let mut settings = Settings::default();
        let mut pauses = Vec::new();
        let mut maintenance = Vec::new();
        let mut dep_set: Vec<i64> = Vec::new();
        let mut path = Vec::new();

        let mut visit = |kind: ObjectKind, id: i64, name: &str, paused: bool, until: Option<DateTime<Utc>>, reason: &Option<String>| {
            path.push((kind, id));
            if paused {
                let label = match kind {
                    ObjectKind::Group => "Gruppe",
                    ObjectKind::Device => "Gerät",
                    ObjectKind::Sensor => "Sensor",
                };
                pauses.push(Pause { what: format!("{label} '{name}'"), reason: reason.clone(), until });
            }
            if let Some(w) = windows_by_obj.get(&(kind, id)) {
                maintenance.extend(w.iter().cloned());
            }
            if let Some(d) = deps_by_obj.get(&(kind, id)) {
                dep_set.extend(d.iter().copied());
            }
        };

        for g in &chain {
            settings.apply(&g.settings);
            visit(ObjectKind::Group, g.id, &g.name, g.paused, g.paused_until, &g.pause_reason);
        }
        settings.apply(&dev.settings);
        visit(ObjectKind::Device, dev.id, &dev.name, dev.paused, dev.paused_until, &dev.pause_reason);
        // Typ-Standard (z.B. Zertifikate täglich) vor dem Sensor selbst: übersteuert vererbte Intervalle,
        // aber nicht ein direkt am Sensor gesetztes.
        if let Some(i) = crate::models::type_default_interval(&s.sensor_type) {
            settings.interval = Duration::from_secs(i);
        }
        settings.apply(&s.settings);
        visit(ObjectKind::Sensor, s.id, &s.name, s.paused, s.paused_until, &s.pause_reason);

        if let Some(m) = dev.master_sensor_id {
            dep_set.push(m);
        }
        dep_set.retain(|d| *d != s.id);
        dep_set.sort_unstable();
        dep_set.dedup();

        let fingerprint = format!(
            "{}|{}|{}|{:?}|{:?}|{}",
            s.sensor_type,
            s.config,
            dev.host,
            settings.interval,
            settings.timeout,
            Value::Object(settings.snmp.clone())
        );

        if s.sensor_type == "heartbeat" {
            if let Some(token) = s.config.get("token").and_then(Value::as_str) {
                topo.heartbeat_tokens.entry(token.to_string()).or_default().push(s.id);
            }
        }

        topo.sensors.insert(
            s.id,
            Arc::new(SensorDef {
                id: s.id,
                name: s.name,
                device_id: dev.id,
                device_name: dev.name.clone(),
                host: dev.host.clone(),
                sensor_type: s.sensor_type,
                config: s.config,
                settings,
                priority: s.priority,
                paused_self: s.paused,
                pauses,
                maintenance,
                deps: dep_set,
                path,
                channels: channels_by_sensor.remove(&s.id).unwrap_or_default(),
                fingerprint,
            }),
        );
    }

    let mut ids: Vec<&i64> = topo.sensors.keys().collect();
    ids.sort_unstable();
    for id in ids {
        let s = &topo.sensors[id];
        (s.id, s.device_id, &s.name, &s.sensor_type, s.priority, s.paused_self).hash(&mut hasher);
        let mut ch: Vec<_> = s.channels.iter().map(|(k, c)| (k, c.id, &c.name, &c.unit, c.is_primary)).collect();
        ch.sort();
        ch.hash(&mut hasher);
    }
    topo.structure_version = hasher.finish();

    for (id, def) in &topo.sensors {
        for d in &def.deps {
            topo.dependents.entry(*d).or_default().push(*id);
        }
    }

    for t in trigger_rows {
        let Some(kind) = ObjectKind::parse(&t.object_kind) else { continue };
        topo.triggers.entry((kind, t.object_id)).or_default().push(Trigger {
            id: t.id,
            statuses: t.statuses.iter().filter_map(|s| Status::parse(s)).collect(),
            delay: Duration::from_secs(t.delay_seconds.max(0) as u64),
            notify_recovery: t.notify_recovery,
        });
    }

    topo
}

impl Topology {
    /// Kopie mit zusätzlichen, von der Engine neu angelegten Kanälen (ohne DB-Reload).
    /// `None`, wenn nichts hinzukommt (Sensor gelöscht oder Kanal schon bekannt).
    pub fn with_new_channels(&self, new: Vec<(i64, String, ChannelDef)>) -> Option<Topology> {
        let mut by_sensor: HashMap<i64, Vec<(String, ChannelDef)>> = HashMap::new();
        for (sid, key, c) in new {
            let known = self.sensors.get(&sid).is_none_or(|d| d.channels.contains_key(&key));
            if !known {
                by_sensor.entry(sid).or_default().push((key, c));
            }
        }
        if by_sensor.is_empty() {
            return None;
        }
        let mut topo = self.clone();
        let mut hasher = DefaultHasher::new();
        self.structure_version.hash(&mut hasher);
        let mut sids: Vec<i64> = by_sensor.keys().copied().collect();
        sids.sort_unstable();
        for sid in sids {
            let mut def = (*topo.sensors[&sid]).clone();
            for (key, c) in by_sensor.remove(&sid).unwrap_or_default() {
                (sid, &key, c.id, &c.name, &c.unit, c.is_primary).hash(&mut hasher);
                def.channels.insert(key, c);
            }
            topo.sensors.insert(sid, Arc::new(def));
        }
        // Neue Kanäle ändern, was die UI anzeigt (Einheit, Hauptwert)
        topo.structure_version = hasher.finish();
        Some(topo)
    }

    /// Sucht einen Zyklus im effektiven Abhängigkeitsgraphen und gibt die beteiligten Sensor-IDs zurück.
    pub fn find_cycle(&self) -> Option<Vec<i64>> {
        #[derive(Clone, Copy, PartialEq)]
        enum Mark {
            Visiting,
            Done,
        }
        let mut marks: HashMap<i64, Mark> = HashMap::new();
        let mut stack: Vec<i64> = Vec::new();

        fn dfs(
            topo: &Topology,
            id: i64,
            marks: &mut HashMap<i64, Mark>,
            stack: &mut Vec<i64>,
        ) -> Option<Vec<i64>> {
            match marks.get(&id) {
                Some(Mark::Done) => return None,
                Some(Mark::Visiting) => {
                    let start = stack.iter().position(|x| *x == id).unwrap_or(0);
                    return Some(stack[start..].to_vec());
                }
                None => {}
            }
            marks.insert(id, Mark::Visiting);
            stack.push(id);
            if let Some(def) = topo.sensors.get(&id) {
                for d in &def.deps {
                    if let Some(c) = dfs(topo, *d, marks, stack) {
                        return Some(c);
                    }
                }
            }
            stack.pop();
            marks.insert(id, Mark::Done);
            None
        }

        let mut ids: Vec<i64> = self.sensors.keys().copied().collect();
        ids.sort_unstable();
        for id in ids {
            if let Some(c) = dfs(self, id, &mut marks, &mut stack) {
                return Some(c);
            }
        }
        None
    }
}
