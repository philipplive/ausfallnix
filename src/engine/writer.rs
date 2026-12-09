//! Gebündeltes Schreiben von Messwerten, Ergebnissen und Zuständen (UNNEST-Inserts).
//!
//! Schlägt ein Insert wegen eines vorübergehenden Fehlers fehl (Verbindung weg, DB startet neu, ...),
//! bleiben die Daten im Puffer und werden mit wachsendem Abstand erneut geschrieben. Damit der Speicher
//! bei einem längeren Ausfall nicht unbegrenzt wächst, werden zuerst die ältesten Messwerte und
//! Einzelergebnisse verworfen; Statuswechsel (Grundlage der Uptime) und Zustände bleiben erhalten.
//!
//! `sensor_state` wird nur beim Start gelesen (im Betrieb kommt alles aus dem Speicher der Engine).
//! Zustände mit Statuswechsel werden deshalb sofort geschrieben, alle anderen (neuer Messwert, gleicher
//! Status) nur alle [`STATE_LAZY_EVERY`]: sonst gäbe es pro Check ein Zeilen-Update. Nach einem Absturz
//! sind Status und `status_since` aktuell, Meldung, letzte Werte und `last_check_at` höchstens so alt;
//! beim geordneten Herunterfahren wird alles geschrieben.

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::PgPool;
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::models::Status;

const MAX_BATCH: usize = 10_000;
const FLUSH_EVERY: Duration = Duration::from_secs(1);
const RETRY_MIN: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(10);
/// So oft werden Zustände ohne Statuswechsel in `sensor_state` nachgeführt
const STATE_LAZY_EVERY: Duration = Duration::from_secs(300);
/// Obergrenzen des Puffers während eines DB-Ausfalls (älteste Einträge fallen zuerst weg)
const MAX_BUFFERED_MEASUREMENTS: usize = 2_000_000;
const MAX_BUFFERED_RESULTS: usize = 300_000;
const MAX_BUFFERED_CHANGES: usize = 200_000;
/// Grösse des Kanals zwischen Engine und Writer
pub const QUEUE_CAPACITY: usize = 100_000;
/// Obergrenze des Puffers insgesamt (für die Anzeige des Füllstands)
pub const MAX_BUFFERED: usize = MAX_BUFFERED_MEASUREMENTS + MAX_BUFFERED_RESULTS + MAX_BUFFERED_CHANGES;

/// Kennzahlen seit dem Start (Seite «Health»)
pub struct Stats {
    /// Zeilen im Puffer, die noch nicht geschrieben sind
    pub buffered: AtomicU64,
    /// Fehlgeschlagene Schreibversuche (die Daten bleiben im Puffer und werden wiederholt)
    pub failed_flushes: AtomicU64,
    /// Verworfene Zeilen: Puffer voll während eines DB-Ausfalls oder endgültiger Fehler
    pub dropped_rows: AtomicU64,
    /// Unix-Millisekunden des letzten erfolgreichen bzw. fehlgeschlagenen Schreibversuchs (0 = noch keiner)
    pub last_ok: AtomicI64,
    pub last_fail: AtomicI64,
}

pub static STATS: Stats = Stats {
    buffered: AtomicU64::new(0),
    failed_flushes: AtomicU64::new(0),
    dropped_rows: AtomicU64::new(0),
    last_ok: AtomicI64::new(0),
    last_fail: AtomicI64::new(0),
};

fn note_dropped(rows: usize) {
    STATS.dropped_rows.fetch_add(rows as u64, Ordering::Relaxed);
}

#[derive(Debug, Clone)]
pub struct StateRow {
    pub sensor_id: i64,
    pub status: Status,
    pub status_since: DateTime<Utc>,
    pub message: Option<String>,
    pub last_check_at: Option<DateTime<Utc>>,
    pub last_up_at: Option<DateTime<Utc>>,
    pub last_down_at: Option<DateTime<Utc>>,
    pub consecutive_fail: i32,
    pub acknowledged_at: Option<DateTime<Utc>>,
    pub ack_message: Option<String>,
    pub last_values: Value,
}

#[derive(Debug)]
pub enum WriteOp {
    Measurement { time: DateTime<Utc>, channel_id: i64, value: f64 },
    Result { time: DateTime<Utc>, sensor_id: i64, status: Status, duration_ms: i32, message: String },
    Change { time: DateTime<Utc>, sensor_id: i64, old: Status, new: Status, message: Option<String> },
    /// Zustand nach einem Statuswechsel (auch Bestätigung, Pause): wird mit dem nächsten Flush geschrieben
    State(StateRow),
    /// Zustand ohne Statuswechsel (neuer Check, gleicher Status): wird gesammelt, siehe [`STATE_LAZY_EVERY`]
    StateLazy(StateRow),
    /// Schreibt alles Gepufferte sofort und meldet sich danach.
    Flush(tokio::sync::oneshot::Sender<()>),
}

#[derive(Default)]
struct Measurements {
    time: Vec<DateTime<Utc>>,
    channel: Vec<i64>,
    value: Vec<f64>,
}

#[derive(Default)]
struct Results {
    time: Vec<DateTime<Utc>>,
    sensor: Vec<i64>,
    status: Vec<String>,
    duration: Vec<i32>,
    message: Vec<String>,
}

#[derive(Default)]
struct Changes {
    time: Vec<DateTime<Utc>>,
    sensor: Vec<i64>,
    old: Vec<String>,
    new: Vec<String>,
    message: Vec<Option<String>>,
}

#[derive(Default)]
struct Batch {
    m: Measurements,
    r: Results,
    c: Changes,
    /// Zustände für den nächsten Flush
    states: HashMap<i64, StateRow>,
    /// Zustände ohne Statuswechsel, bis sie fällig sind. Ein Sensor steht nie in beiden Maps.
    lazy_states: HashMap<i64, StateRow>,
}

/// PostgreSQL lehnt NUL-Zeichen in text ab; eine einzige solche Meldung (z.B. aus einem Banner)
/// würde sonst den ganzen Batch verwerfen.
fn clean(s: String) -> String {
    if s.contains('\0') { s.replace('\0', "") } else { s }
}

fn clean_opt(s: Option<String>) -> Option<String> {
    s.map(clean)
}

/// Entfernt die ältesten Einträge, sodass höchstens `max` übrig bleiben. Gibt die Anzahl entfernter zurück.
fn trim_front<T>(v: &mut Vec<T>, max: usize) -> usize {
    if v.len() <= max {
        return 0;
    }
    let n = v.len() - max;
    v.drain(..n);
    n
}

fn clean_state(mut s: StateRow) -> StateRow {
    s.message = clean_opt(s.message);
    s.ack_message = clean_opt(s.ack_message);
    s
}

impl Batch {
    /// Anzahl Zeilen, die mit dem nächsten Flush geschrieben werden (ohne die gesammelten Zustände)
    fn len(&self) -> usize {
        self.m.time.len() + self.r.time.len() + self.c.time.len() + self.states.len()
    }

    fn push(&mut self, op: WriteOp) {
        match op {
            WriteOp::Measurement { time, channel_id, value } => {
                self.m.time.push(time);
                self.m.channel.push(channel_id);
                self.m.value.push(value);
            }
            WriteOp::Result { time, sensor_id, status, duration_ms, message } => {
                self.r.time.push(time);
                self.r.sensor.push(sensor_id);
                self.r.status.push(status.as_str().into());
                self.r.duration.push(duration_ms);
                self.r.message.push(clean(message));
            }
            WriteOp::Change { time, sensor_id, old, new, message } => {
                self.c.time.push(time);
                self.c.sensor.push(sensor_id);
                self.c.old.push(old.as_str().into());
                self.c.new.push(new.as_str().into());
                self.c.message.push(clean_opt(message));
            }
            WriteOp::State(s) => {
                self.lazy_states.remove(&s.sensor_id);
                self.states.insert(s.sensor_id, clean_state(s));
            }
            WriteOp::StateLazy(s) => {
                // Steht schon ein Statuswechsel an, ersetzt ihn der neuere Zustand (bleibt sofort fällig)
                let map = if self.states.contains_key(&s.sensor_id) { &mut self.states } else { &mut self.lazy_states };
                map.insert(s.sensor_id, clean_state(s));
            }
            WriteOp::Flush(_) => unreachable!("handled in run loop"),
        }
    }

    /// Gesammelte Zustände für den nächsten Flush vormerken.
    fn promote_lazy(&mut self) {
        self.states.extend(self.lazy_states.drain());
    }

    /// Begrenzt den Puffer während eines DB-Ausfalls.
    fn enforce_limits(&mut self) {
        let mut dropped = 0;
        let m = trim_front(&mut self.m.time, MAX_BUFFERED_MEASUREMENTS);
        if m > 0 {
            self.m.channel.drain(..m);
            self.m.value.drain(..m);
            dropped += m;
        }
        let r = trim_front(&mut self.r.time, MAX_BUFFERED_RESULTS);
        if r > 0 {
            self.r.sensor.drain(..r);
            self.r.status.drain(..r);
            self.r.duration.drain(..r);
            self.r.message.drain(..r);
            dropped += r;
        }
        let c = trim_front(&mut self.c.time, MAX_BUFFERED_CHANGES);
        if c > 0 {
            self.c.sensor.drain(..c);
            self.c.old.drain(..c);
            self.c.new.drain(..c);
            self.c.message.drain(..c);
            dropped += c;
            tracing::error!(rows = c, "write buffer full: dropping oldest state changes");
        }
        if dropped > 0 {
            note_dropped(dropped);
            tracing::warn!(rows = dropped, "write buffer full while the database is unavailable: dropping oldest rows");
        }
    }
}

pub fn spawn(pool: PgPool) -> (mpsc::Sender<WriteOp>, tokio::task::JoinHandle<()>) {
    let (tx, rx) = mpsc::channel(QUEUE_CAPACITY);
    let handle = tokio::spawn(run(pool, rx));
    (tx, handle)
}

/// Wartezeit nach fehlgeschlagenen Schreibversuchen
struct Backoff {
    delay: Duration,
    until: Option<Instant>,
}

impl Backoff {
    fn ready(&self) -> bool {
        self.until.is_none_or(|u| Instant::now() >= u)
    }

    fn record(&mut self, ok: bool) {
        if ok {
            self.delay = RETRY_MIN;
            self.until = None;
        } else {
            self.until = Some(Instant::now() + self.delay);
            self.delay = (self.delay * 2).min(RETRY_MAX);
        }
    }
}

async fn run(pool: PgPool, mut rx: mpsc::Receiver<WriteOp>) {
    let mut batch = Batch::default();
    let mut tick = tokio::time::interval(FLUSH_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut backoff = Backoff { delay: RETRY_MIN, until: None };
    let mut lazy_due = Instant::now() + STATE_LAZY_EVERY;
    loop {
        tokio::select! {
            op = rx.recv() => match op {
                Some(WriteOp::Flush(done)) => {
                    // Beim Herunterfahren: ein letzter Versuch, unabhängig vom Backoff
                    batch.promote_lazy();
                    let ok = flush(&pool, &mut batch).await;
                    backoff.record(ok);
                    if !ok {
                        tracing::error!(rows = batch.len(), "final flush failed, buffered rows are lost");
                    }
                    let _ = done.send(());
                }
                Some(op) => {
                    batch.push(op);
                    if batch.len() >= MAX_BATCH && backoff.ready() {
                        let ok = flush(&pool, &mut batch).await;
                        backoff.record(ok);
                    }
                    if !backoff.ready() {
                        batch.enforce_limits();
                    }
                }
                None => {
                    // Kanal geschlossen: Rest schreiben und beenden
                    batch.promote_lazy();
                    flush(&pool, &mut batch).await;
                    return;
                }
            },
            _ = tick.tick() => {
                if Instant::now() >= lazy_due {
                    batch.promote_lazy();
                    lazy_due = Instant::now() + STATE_LAZY_EVERY;
                }
                if batch.len() > 0 && backoff.ready() {
                    let ok = flush(&pool, &mut batch).await;
                    backoff.record(ok);
                    if !ok {
                        tracing::warn!(rows = batch.len(), retry_in = ?backoff.delay, "database write failed, keeping rows for retry");
                    }
                }
            }
        }
        STATS.buffered.store(batch.len() as u64, Ordering::Relaxed);
    }
}

/// Vorübergehende Fehler: später erneut versuchen. Als endgültig gelten nur Fehler, die bei jeder
/// Wiederholung erneut scheitern würden (ungültige Daten, verletzte Constraints, fehlerhaftes SQL).
/// Alles andere (Verbindung, Timeout, abgebrochene Abfrage, Failover, Lock-Timeout …) wird wiederholt;
/// bei einem anhaltenden Fehler begrenzen die Obergrenzen des Puffers den Speicher.
fn is_transient(e: &sqlx::Error) -> bool {
    match e {
        sqlx::Error::Io(_)
        | sqlx::Error::Tls(_)
        | sqlx::Error::Protocol(_)
        | sqlx::Error::PoolTimedOut
        | sqlx::Error::PoolClosed
        | sqlx::Error::WorkerCrashed => true,
        // 22: ungültige Daten, 23: Constraint verletzt, 42: Syntax/unbekanntes Objekt
        sqlx::Error::Database(db) => !db.code().is_some_and(|c| ["22", "23", "42"].iter().any(|p| c.starts_with(p))),
        _ => false,
    }
}

/// Ergebnis eines Teil-Inserts
enum Part {
    Done,
    /// später erneut versuchen, Daten bleiben im Puffer
    Retry,
}

fn outcome(r: Result<sqlx::postgres::PgQueryResult, sqlx::Error>, what: &str, rows: usize) -> Part {
    match r {
        Ok(_) => Part::Done,
        Err(e) if is_transient(&e) => {
            tracing::warn!(error = %e, rows, "writing {what} failed (will retry)");
            Part::Retry
        }
        Err(e) => {
            tracing::error!(error = %e, rows, "writing {what} failed permanently, rows dropped");
            note_dropped(rows);
            Part::Done
        }
    }
}

/// Schreibt den Puffer. Erfolgreich geschriebene (oder endgültig fehlgeschlagene) Teile werden aus
/// `b` entfernt. `false` bei einem vorübergehenden Fehler; der Rest bleibt dann für den nächsten Versuch.
async fn flush(pool: &PgPool, b: &mut Batch) -> bool {
    if b.len() == 0 {
        return true;
    }
    let ok = flush_inner(pool, b).await;
    let now = Utc::now().timestamp_millis();
    if ok {
        STATS.last_ok.store(now, Ordering::Relaxed);
    } else {
        STATS.failed_flushes.fetch_add(1, Ordering::Relaxed);
        STATS.last_fail.store(now, Ordering::Relaxed);
    }
    ok
}

async fn flush_inner(pool: &PgPool, b: &mut Batch) -> bool {
    // Statuswechsel zuerst: sie sind am wichtigsten (Uptime, Verlauf) und klein
    if !b.c.time.is_empty() {
        match flush_changes(pool, &b.c).await {
            Part::Done => b.c = Changes::default(),
            Part::Retry => return false,
        }
    }
    if !b.states.is_empty() {
        match flush_states(pool, &b.states).await {
            Part::Done => b.states.clear(),
            Part::Retry => return false,
        }
    }
    if !b.r.time.is_empty() {
        let r = sqlx::query(
            "INSERT INTO sensor_results (time, sensor_id, status, duration_ms, message)
             SELECT t, s, st::object_status, d, m
             FROM unnest($1::timestamptz[], $2::bigint[], $3::text[], $4::int[], $5::text[]) AS x(t, s, st, d, m)",
        )
        .bind(&b.r.time)
        .bind(&b.r.sensor)
        .bind(&b.r.status)
        .bind(&b.r.duration)
        .bind(&b.r.message)
        .execute(pool)
        .await;
        match outcome(r, "sensor results", b.r.time.len()) {
            Part::Done => b.r = Results::default(),
            Part::Retry => return false,
        }
    }
    if !b.m.time.is_empty() {
        let r = sqlx::query(
            "INSERT INTO measurements (time, channel_id, value)
             SELECT * FROM unnest($1::timestamptz[], $2::bigint[], $3::float8[])",
        )
        .bind(&b.m.time)
        .bind(&b.m.channel)
        .bind(&b.m.value)
        .execute(pool)
        .await;
        match outcome(r, "measurements", b.m.time.len()) {
            Part::Done => b.m = Measurements::default(),
            Part::Retry => return false,
        }
    }
    true
}

const CHANGES_SQL: &str = "INSERT INTO state_changes (time, sensor_id, old_status, new_status, message)
     SELECT t, s, o::object_status, n::object_status, m
     FROM unnest($1::timestamptz[], $2::bigint[], $3::text[], $4::text[], $5::text[]) AS x(t, s, o, n, m)";

async fn flush_changes(pool: &PgPool, c: &Changes) -> Part {
    let r = sqlx::query(CHANGES_SQL)
        .bind(&c.time)
        .bind(&c.sensor)
        .bind(&c.old)
        .bind(&c.new)
        .bind(&c.message)
        .execute(pool)
        .await;
    match r {
        Ok(_) => Part::Done,
        Err(e) if is_transient(&e) => {
            tracing::warn!(error = %e, rows = c.time.len(), "writing state changes failed (will retry)");
            Part::Retry
        }
        Err(e) => {
            // Eine fehlerhafte Zeile soll nicht alle anderen Statuswechsel mitreissen: einzeln nachschreiben
            tracing::error!(error = %e, rows = c.time.len(), "writing state changes failed, retrying row by row");
            for i in 0..c.time.len() {
                let r = sqlx::query(CHANGES_SQL)
                    .bind(&c.time[i..=i])
                    .bind(&c.sensor[i..=i])
                    .bind(&c.old[i..=i])
                    .bind(&c.new[i..=i])
                    .bind(&c.message[i..=i])
                    .execute(pool)
                    .await;
                match r {
                    Ok(_) => {}
                    Err(e) if is_transient(&e) => return Part::Retry,
                    Err(e) => {
                        tracing::error!(error = %e, sensor = c.sensor[i], "state change dropped");
                        note_dropped(1);
                    }
                }
            }
            Part::Done
        }
    }
}

async fn flush_states(pool: &PgPool, states: &HashMap<i64, StateRow>) -> Part {
    let n = states.len();
    let mut ids = Vec::with_capacity(n);
    let mut status = Vec::with_capacity(n);
    let mut since = Vec::with_capacity(n);
    let mut message = Vec::with_capacity(n);
    let mut last_check = Vec::with_capacity(n);
    let mut last_up = Vec::with_capacity(n);
    let mut last_down = Vec::with_capacity(n);
    let mut fails = Vec::with_capacity(n);
    let mut ack_at = Vec::with_capacity(n);
    let mut ack_msg = Vec::with_capacity(n);
    let mut values = Vec::with_capacity(n);
    for s in states.values() {
        ids.push(s.sensor_id);
        status.push(s.status.as_str());
        since.push(s.status_since);
        message.push(s.message.as_deref());
        last_check.push(s.last_check_at);
        last_up.push(s.last_up_at);
        last_down.push(s.last_down_at);
        fails.push(s.consecutive_fail);
        ack_at.push(s.acknowledged_at);
        ack_msg.push(s.ack_message.as_deref());
        values.push(&s.last_values);
    }
    let r = sqlx::query(
        "INSERT INTO sensor_state (sensor_id, status, status_since, message, last_check_at, last_up_at,
                                   last_down_at, consecutive_fail, acknowledged_at, ack_message, last_values)
         SELECT x.id, x.st::object_status, x.since, x.msg, x.lc, x.lu, x.ld, x.f, x.aa, x.am, x.v
         FROM unnest($1::bigint[], $2::text[], $3::timestamptz[], $4::text[], $5::timestamptz[],
                     $6::timestamptz[], $7::timestamptz[], $8::int[], $9::timestamptz[], $10::text[], $11::jsonb[])
              AS x(id, st, since, msg, lc, lu, ld, f, aa, am, v)
         WHERE EXISTS (SELECT 1 FROM sensors WHERE sensors.id = x.id)
         ON CONFLICT (sensor_id) DO UPDATE SET
            status = EXCLUDED.status, status_since = EXCLUDED.status_since, message = EXCLUDED.message,
            last_check_at = EXCLUDED.last_check_at, last_up_at = EXCLUDED.last_up_at,
            last_down_at = EXCLUDED.last_down_at, consecutive_fail = EXCLUDED.consecutive_fail,
            acknowledged_at = EXCLUDED.acknowledged_at, ack_message = EXCLUDED.ack_message,
            last_values = EXCLUDED.last_values",
    )
    .bind(&ids)
    .bind(&status)
    .bind(&since)
    .bind(&message)
    .bind(&last_check)
    .bind(&last_up)
    .bind(&last_down)
    .bind(&fails)
    .bind(&ack_at)
    .bind(&ack_msg)
    .bind(&values)
    .execute(pool)
    .await;
    outcome(r, "sensor state", n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_removes_nul() {
        assert_eq!(clean("a\0b".into()), "ab");
        assert_eq!(clean("abc".into()), "abc");
    }

    #[test]
    fn trim_front_keeps_newest() {
        let mut v: Vec<i32> = (0..10).collect();
        assert_eq!(trim_front(&mut v, 4), 6);
        assert_eq!(v, vec![6, 7, 8, 9]);
        assert_eq!(trim_front(&mut v, 4), 0);
    }

    fn state(sensor_id: i64, status: Status, message: &str) -> StateRow {
        StateRow {
            sensor_id,
            status,
            status_since: Utc::now(),
            message: Some(message.into()),
            last_check_at: None,
            last_up_at: None,
            last_down_at: None,
            consecutive_fail: 0,
            acknowledged_at: None,
            ack_message: None,
            last_values: Value::Null,
        }
    }

    #[test]
    fn lazy_states_wait_until_promoted() {
        let mut b = Batch::default();
        b.push(WriteOp::StateLazy(state(1, Status::Up, "a")));
        b.push(WriteOp::StateLazy(state(1, Status::Up, "b")));
        assert_eq!(b.len(), 0, "ohne Statuswechsel ist nichts fällig");
        assert_eq!(b.lazy_states[&1].message.as_deref(), Some("b"));

        // Statuswechsel: sofort fällig, der gesammelte (ältere) Zustand entfällt
        b.push(WriteOp::State(state(1, Status::Down, "c")));
        assert_eq!(b.len(), 1);
        assert!(b.lazy_states.is_empty());

        // Neuerer Zustand vor dem Flush ersetzt den anstehenden, statt später einen älteren zu schreiben
        b.push(WriteOp::StateLazy(state(1, Status::Down, "d")));
        assert_eq!(b.states[&1].message.as_deref(), Some("d"));
        assert!(b.lazy_states.is_empty());

        b.push(WriteOp::StateLazy(state(2, Status::Up, "e")));
        assert_eq!(b.len(), 1);
        b.promote_lazy();
        assert_eq!(b.len(), 2);
        assert!(b.lazy_states.is_empty());
    }

    #[test]
    fn enforce_limits_keeps_columns_aligned() {
        let mut b = Batch::default();
        let now = Utc::now();
        for i in 0..(MAX_BUFFERED_RESULTS + 5) {
            b.push(WriteOp::Result { time: now, sensor_id: i as i64, status: Status::Up, duration_ms: 1, message: String::new() });
        }
        b.enforce_limits();
        assert_eq!(b.r.time.len(), MAX_BUFFERED_RESULTS);
        assert_eq!(b.r.sensor.len(), MAX_BUFFERED_RESULTS);
        assert_eq!(b.r.message.len(), MAX_BUFFERED_RESULTS);
        assert_eq!(b.r.sensor[0], 5);
    }
}
