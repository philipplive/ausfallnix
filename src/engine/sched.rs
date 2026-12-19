//! Laufzeitübersicht des Schedulers: welche Sensoren gerade geprüft werden, auf einen freien
//! Slot warten (MAX_CONCURRENT_CHECKS) oder wann sie das nächste Mal fällig sind.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::Serialize;
use utoipa::ToSchema;

use super::Engine;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// wartet auf den nächsten Termin
    Waiting,
    /// fällig, wartet auf einen freien Check-Slot
    Queued,
    /// wird gerade geprüft
    Running,
}

#[derive(Debug, Clone)]
pub struct Sched {
    pub phase: Phase,
    /// seit wann in dieser Phase
    pub since: DateTime<Utc>,
    /// nächster geplanter Check (nur in Phase Waiting)
    pub next_due: Option<DateTime<Utc>>,
    pub last_duration_ms: Option<u64>,
    pub last_start: Option<DateTime<Utc>>,
}

/// Zähler der abgeschlossenen Checks pro Sekunde (für "Checks/min").
pub struct Rate {
    buckets: [(i64, u32); 60],
}

impl Rate {
    pub fn new() -> Self {
        Self { buckets: [(0, 0); 60] }
    }
    pub fn add(&mut self, now: DateTime<Utc>) {
        let s = now.timestamp();
        let b = &mut self.buckets[(s.rem_euclid(60)) as usize];
        if b.0 != s {
            *b = (s, 0);
        }
        b.1 += 1;
    }
    /// Checks der letzten 60 Sekunden
    pub fn last_minute(&self, now: DateTime<Utc>) -> u32 {
        let s = now.timestamp();
        self.buckets.iter().filter(|(t, _)| s - t < 60).map(|(_, n)| n).sum()
    }
}

pub struct SchedState {
    pub map: Mutex<HashMap<i64, Sched>>,
    pub rate: Mutex<Rate>,
}

impl SchedState {
    pub fn new() -> Self {
        Self { map: Mutex::new(HashMap::new()), rate: Mutex::new(Rate::new()) }
    }
}

/// Ein Sensor in einer der Listen von `GET /scheduler`. Die Angaben zum Sensor sind `null`, wenn er
/// gerade gelöscht wurde.
#[derive(Serialize, ToSchema)]
pub struct SchedItem {
    id: i64,
    name: Option<String>,
    device_id: Option<i64>,
    device: Option<String>,
    #[serde(rename = "type")]
    sensor_type: Option<String>,
    /// Intervall in Sekunden
    interval: Option<u64>,
    /// Timeout in Sekunden
    timeout: Option<u64>,
    /// Seit wann der Sensor in seiner Phase ist (läuft, wartet auf einen Slot, wartet auf den Termin)
    since: DateTime<Utc>,
    elapsed_ms: i64,
    /// Nächster geplanter Check; nur bei wartenden Sensoren
    next_due: Option<DateTime<Utc>>,
    last_duration_ms: Option<u64>,
}

#[derive(Serialize, ToSchema)]
pub struct SchedSummary {
    sensors: usize,
    /// Wird gerade geprüft
    running: usize,
    /// Fällig, wartet auf einen freien Slot (`MAX_CONCURRENT_CHECKS`)
    queued: usize,
    /// Wartet auf den nächsten Termin
    waiting: usize,
    /// Termin um mehr als 5 Sekunden überschritten
    overdue: usize,
    due_next_minute: usize,
    max_concurrent: usize,
    slots_free: usize,
    checks_last_minute: u32,
    /// Erwartete Checks pro Minute aus den Intervallen aller Sensoren
    expected_per_minute: f64,
    /// Über die jeweils letzte Prüfung jedes Sensors
    avg_duration_ms: Option<u64>,
    p95_duration_ms: Option<u64>,
}

/// Antwort von `GET /scheduler`
#[derive(Serialize, ToSchema)]
pub struct SchedulerOverview {
    now: DateTime<Utc>,
    summary: SchedSummary,
    /// Höchstens 200, die am längsten laufenden zuerst
    running: Vec<SchedItem>,
    /// Höchstens 200, die am längsten wartenden zuerst
    queued: Vec<SchedItem>,
    /// Höchstens 200
    overdue: Vec<SchedItem>,
    /// Die nächsten 50 fälligen
    upcoming: Vec<SchedItem>,
}

/// Ab wie viel Verspätung ein wartender Sensor als "überfällig" gilt
const OVERDUE_GRACE: Duration = Duration::from_secs(5);
const LIST_LIMIT: usize = 200;

impl Engine {
    pub(super) fn sched_waiting(&self, id: i64, wait: Duration) {
        let now = Utc::now();
        let due = now + chrono::Duration::from_std(wait).unwrap_or_default();
        let mut m = self.sched.map.lock().unwrap();
        let e = m.entry(id).or_insert(Sched {
            phase: Phase::Waiting,
            since: now,
            next_due: None,
            last_duration_ms: None,
            last_start: None,
        });
        e.phase = Phase::Waiting;
        e.since = now;
        e.next_due = Some(due);
    }

    pub(super) fn sched_phase(&self, id: i64, phase: Phase) {
        let now = Utc::now();
        if let Some(e) = self.sched.map.lock().unwrap().get_mut(&id) {
            e.phase = phase;
            e.since = now;
            e.next_due = None;
            if phase == Phase::Running {
                e.last_start = Some(now);
            }
        }
    }

    pub(super) fn sched_done(&self, id: i64, duration: Duration) {
        if let Some(e) = self.sched.map.lock().unwrap().get_mut(&id) {
            e.last_duration_ms = Some(duration.as_millis() as u64);
        }
        self.sched.rate.lock().unwrap().add(Utc::now());
    }

    pub(super) fn sched_retain(&self, keep: impl Fn(&i64) -> bool) {
        self.sched.map.lock().unwrap().retain(|id, _| keep(id));
    }

    /// Übersicht für `GET /scheduler`
    pub fn scheduler_overview(&self) -> SchedulerOverview {
        let now = Utc::now();
        let topo = self.topology();
        let entries: Vec<(i64, Sched)> = self.sched.map.lock().unwrap().iter().map(|(k, v)| (*k, v.clone())).collect();
        let rate = self.sched.rate.lock().unwrap().last_minute(now);

        let item = |id: i64, s: &Sched| {
            let def = topo.sensors.get(&id);
            SchedItem {
                id,
                name: def.map(|d| d.name.clone()),
                device_id: def.map(|d| d.device_id),
                device: def.map(|d| d.device_name.clone()),
                sensor_type: def.map(|d| d.sensor_type.clone()),
                interval: def.map(|d| d.settings.interval.as_secs()),
                timeout: def.map(|d| d.settings.timeout.as_secs()),
                since: s.since,
                elapsed_ms: (now - s.since).num_milliseconds().max(0),
                next_due: s.next_due,
                last_duration_ms: s.last_duration_ms,
            }
        };

        let mut running: Vec<&(i64, Sched)> = entries.iter().filter(|(_, s)| s.phase == Phase::Running).collect();
        let mut queued: Vec<&(i64, Sched)> = entries.iter().filter(|(_, s)| s.phase == Phase::Queued).collect();
        let mut waiting: Vec<&(i64, Sched)> = entries.iter().filter(|(_, s)| s.phase == Phase::Waiting).collect();
        running.sort_by_key(|(_, s)| s.since);
        queued.sort_by_key(|(_, s)| s.since);
        waiting.sort_by_key(|(_, s)| s.next_due);

        let grace = chrono::Duration::from_std(OVERDUE_GRACE).unwrap_or_default();
        let overdue: Vec<_> = waiting.iter().filter(|(_, s)| s.next_due.is_some_and(|d| d + grace < now)).collect();
        let upcoming: Vec<_> = waiting.iter().filter(|(_, s)| s.next_due.is_some_and(|d| d + grace >= now)).collect();
        let next_minute = upcoming.iter().filter(|(_, s)| s.next_due.is_some_and(|d| d < now + chrono::Duration::seconds(60))).count();

        let durations: Vec<u64> = entries.iter().filter_map(|(_, s)| s.last_duration_ms).collect();
        let avg = if durations.is_empty() { None } else { Some(durations.iter().sum::<u64>() / durations.len() as u64) };
        let mut sorted = durations.clone();
        sorted.sort_unstable();
        let p95 = sorted.get(((sorted.len() as f64) * 0.95) as usize).or(sorted.last()).copied();

        // Erwartete Last: Summe 1/Intervall über alle Sensoren
        let expected_per_min: f64 = topo.sensors.values().map(|d| 60.0 / d.settings.interval.as_secs_f64().max(1.0)).sum();

        SchedulerOverview {
            now,
            summary: SchedSummary {
                sensors: topo.sensors.len(),
                running: running.len(),
                queued: queued.len(),
                waiting: waiting.len(),
                overdue: overdue.len(),
                due_next_minute: next_minute,
                max_concurrent: self.max_concurrent,
                slots_free: self.semaphore.available_permits(),
                checks_last_minute: rate,
                expected_per_minute: expected_per_min.round(),
                avg_duration_ms: avg,
                p95_duration_ms: p95,
            },
            running: running.iter().take(LIST_LIMIT).map(|(id, s)| item(*id, s)).collect(),
            queued: queued.iter().take(LIST_LIMIT).map(|(id, s)| item(*id, s)).collect(),
            overdue: overdue.iter().take(LIST_LIMIT).map(|(id, s)| item(*id, s)).collect(),
            upcoming: upcoming.iter().take(50).map(|(id, s)| item(*id, s)).collect(),
        }
    }
}
