//! Monitoring-Engine: hält die Topologie im Speicher, plant Sensoren (ein tokio-Task pro Sensor),
//! wertet Ergebnisse aus und schreibt über den Writer in die DB.

mod channels;
mod cleanup;
mod notify;
mod process;
mod reload;
pub mod topology;
mod sched;
mod tasks;
mod ui;
mod writer;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use rand::Rng;
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use tokio::sync::{Notify, Semaphore, mpsc};
use tokio_util::sync::CancellationToken;

use crate::models::Status;
use crate::sensors::{ChannelSpec, Limits, Outcome, Probe, heartbeat};
use topology::{ChannelDef, SensorDef, Topology};
use writer::{StateRow, WriteOp};
pub use writer::{MAX_BUFFERED as WRITER_MAX_BUFFERED, STATS as WRITER_STATS};
pub use sched::SchedulerOverview;

const DEPENDENCY_PAUSE: &str = "Pausiert wegen Abhängigkeit: ";
/// Früherer Text; kann nach einem Update noch im gespeicherten Status stehen
const DEPENDENCY_PAUSE_OLD: &str = "Paused by dependency: ";
/// Bis zu so vielen neuen Sensoren pro Reload werden sofort geprüft
const QUICK_START_MAX: usize = 10;
/// Mehr neue Sensoren: Erstchecks über das Intervall verteilen, aber höchstens über diese Zeit
const START_SPREAD_MAX: Duration = Duration::from_secs(300);
/// Voller Reload aus der DB ohne Anlass (fängt Änderungen ab, die nicht über die API kamen)
const FULL_RELOAD_EVERY: Duration = Duration::from_secs(300);
/// Abgelaufene Pausen aufheben, Wartungsfenster und Pausenenden erkennen
const HOUSEKEEPING_EVERY: Duration = Duration::from_secs(30);
/// Neu angelegte Kanäle gesammelt in die Topologie übernehmen
const CHANNEL_MERGE_EVERY: Duration = Duration::from_secs(2);
/// Reload erst, wenn so lange keine weitere Änderung kam ...
const RELOAD_QUIET: Duration = Duration::from_millis(300);
/// ... aber spätestens nach dieser Zeit (Massenaktionen aus der UI)
const RELOAD_MAX_DELAY: Duration = Duration::from_secs(2);

/// Laufzeitzustand eines Sensors aus dem Speicher der Engine (für die REST-API).
#[derive(Debug, Clone)]
pub struct LiveState {
    pub status: Status,
    pub status_since: DateTime<Utc>,
    pub message: Option<String>,
    pub last_check_at: Option<DateTime<Utc>>,
    pub last_values: Map<String, Value>,
}

#[derive(Debug, Clone)]
struct Runtime {
    status: Status,
    status_since: DateTime<Utc>,
    message: Option<String>,
    last_check_at: Option<DateTime<Utc>>,
    last_up_at: Option<DateTime<Utc>>,
    last_down_at: Option<DateTime<Utc>>,
    consecutive_fail: i32,
    acknowledged_at: Option<DateTime<Utc>>,
    ack_message: Option<String>,
    last_values: Map<String, Value>,
    /// Von der Engine angelegte Kanäle (bis sie in der Topologie stehen)
    channel_ids: HashMap<String, i64>,
}

impl Runtime {
    fn new() -> Self {
        Self {
            status: Status::Unknown,
            status_since: Utc::now(),
            message: None,
            last_check_at: None,
            last_up_at: None,
            last_down_at: None,
            consecutive_fail: 0,
            acknowledged_at: None,
            ack_message: None,
            last_values: Map::new(),
            channel_ids: HashMap::new(),
        }
    }

    fn live(&self) -> LiveState {
        LiveState {
            status: self.status,
            status_since: self.status_since,
            message: self.message.clone(),
            last_check_at: self.last_check_at,
            last_values: self.last_values.clone(),
        }
    }

    fn to_row(&self, sensor_id: i64) -> StateRow {
        StateRow {
            sensor_id,
            status: self.status,
            status_since: self.status_since,
            message: self.message.clone(),
            last_check_at: self.last_check_at,
            last_up_at: self.last_up_at,
            last_down_at: self.last_down_at,
            consecutive_fail: self.consecutive_fail,
            acknowledged_at: self.acknowledged_at,
            ack_message: self.ack_message.clone(),
            last_values: Value::Object(self.last_values.clone()),
        }
    }
}

struct TaskHandle {
    fingerprint: String,
    cancel: CancellationToken,
    wake: Arc<Notify>,
}

pub struct Engine {
    pool: PgPool,
    topology: RwLock<Arc<Topology>>,
    /// Serialisiert das Ersetzen der Topologie (voller Reload und Einpflegen neuer Kanäle)
    topo_lock: tokio::sync::Mutex<()>,
    /// Neu angelegte Kanäle, die noch in die Topologie übernommen werden müssen
    new_channels: Mutex<Vec<(i64, String, ChannelDef)>>,
    runtime: Mutex<HashMap<i64, Runtime>>,
    tasks: Mutex<HashMap<i64, TaskHandle>>,
    writer: mpsc::Sender<WriteOp>,
    writer_handle: Mutex<Option<tokio::task::JoinHandle<()>>>,
    reload: Notify,
    semaphore: Arc<Semaphore>,
    shutdown: CancellationToken,
    http: reqwest::Client,
    /// Meldungen auf dem Weg in die Tabelle notification_outbox (in Reihenfolge, siehe notify::enqueue_loop)
    notify_tx: mpsc::UnboundedSender<notify::Pending>,
    /// Weckt die Zustellung der Benachrichtigungen (neuer Eintrag in notification_outbox)
    outbox_wake: Notify,
    /// Live-Daten für die Weboberfläche
    ui: ui::UiHub,
    /// Scheduler-Zustand pro Sensor (für die Übersicht)
    sched: sched::SchedState,
    max_concurrent: usize,
}

#[derive(sqlx::FromRow)]
struct StateDbRow {
    sensor_id: i64,
    status: String,
    status_since: DateTime<Utc>,
    message: Option<String>,
    last_check_at: Option<DateTime<Utc>>,
    last_up_at: Option<DateTime<Utc>>,
    last_down_at: Option<DateTime<Utc>>,
    consecutive_fail: i32,
    acknowledged_at: Option<DateTime<Utc>>,
    ack_message: Option<String>,
    last_values: Option<Value>,
}

impl Engine {
    pub async fn start(pool: PgPool, max_concurrent_checks: usize) -> anyhow::Result<Arc<Self>> {
        let (writer, writer_handle) = writer::spawn(pool.clone());

        let rows: Vec<StateDbRow> = sqlx::query_as(
            "SELECT sensor_id, status::text AS status, status_since, message, last_check_at, last_up_at,
                    last_down_at, consecutive_fail, acknowledged_at, ack_message, last_values
             FROM sensor_state",
        )
        .fetch_all(&pool)
        .await?;
        let runtime = rows
            .into_iter()
            .map(|r| {
                let rt = Runtime {
                    status: Status::parse(&r.status).unwrap_or(Status::Unknown),
                    status_since: r.status_since,
                    message: r.message,
                    last_check_at: r.last_check_at,
                    last_up_at: r.last_up_at,
                    last_down_at: r.last_down_at,
                    consecutive_fail: r.consecutive_fail,
                    acknowledged_at: r.acknowledged_at,
                    ack_message: r.ack_message,
                    last_values: match r.last_values {
                        Some(Value::Object(m)) => m,
                        _ => Map::new(),
                    },
                    channel_ids: HashMap::new(),
                };
                (r.sensor_id, rt)
            })
            .collect();

        // Heartbeats: verwaiste Einträge (Sensor gelöscht, Token geändert) entfernen, letzte Signale laden
        sqlx::query(
            "DELETE FROM heartbeats h WHERE NOT EXISTS (
                 SELECT 1 FROM sensors s WHERE s.sensor_type = 'heartbeat' AND s.config->>'token' = h.token)",
        )
        .execute(&pool)
        .await?;
        let beats: Vec<(String, DateTime<Utc>, bool, Option<String>)> =
            sqlx::query_as("SELECT token, time, ok, message FROM heartbeats").fetch_all(&pool).await?;
        for (token, at, ok, message) in beats {
            heartbeat::record(&token, heartbeat::Beat { at, ok, message });
        }

        let (notify_tx, notify_rx) = mpsc::unbounded_channel();

        let engine = Arc::new(Self {
            pool,
            topology: RwLock::new(Arc::new(Topology::default())),
            topo_lock: tokio::sync::Mutex::new(()),
            new_channels: Mutex::new(Vec::new()),
            runtime: Mutex::new(runtime),
            tasks: Mutex::new(HashMap::new()),
            writer,
            writer_handle: Mutex::new(Some(writer_handle)),
            reload: Notify::new(),
            semaphore: Arc::new(Semaphore::new(max_concurrent_checks)),
            shutdown: CancellationToken::new(),
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(15))
                .dns_resolver(crate::sensors::net::reqwest_resolver())
                .build()?,
            notify_tx,
            outbox_wake: Notify::new(),
            ui: ui::UiHub::new(),
            sched: sched::SchedState::new(),
            max_concurrent: max_concurrent_checks,
        });

        engine.reload_now().await?;
        tokio::spawn(Arc::clone(&engine).reload_loop());
        tokio::spawn(Arc::clone(&engine).ui_loop());
        tokio::spawn(Arc::clone(&engine).enqueue_loop(notify_rx));
        tokio::spawn(Arc::clone(&engine).outbox_loop());
        tokio::spawn(Arc::clone(&engine).cleanup_loop());
        Ok(engine)
    }

    pub async fn shutdown(&self) {
        self.shutdown.cancel();
        for (_, t) in self.tasks.lock().unwrap().drain() {
            t.cancel.cancel();
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        if self.writer.send(WriteOp::Flush(tx)).await.is_ok() {
            let _ = tokio::time::timeout(Duration::from_secs(10), rx).await;
        }
        if let Some(h) = self.writer_handle.lock().unwrap().take() {
            h.abort();
        }
    }

    /// Wird beim Herunterfahren ausgelöst (stoppt Checks, beendet Live-Verbindungen der UI).
    pub fn shutdown_token(&self) -> CancellationToken {
        self.shutdown.clone()
    }

    pub fn topology(&self) -> Arc<Topology> {
        self.topology.read().unwrap().clone()
    }

    /// Fordert einen (entprellten) Reload der Konfiguration an. Wird nach jeder API-Änderung aufgerufen.
    pub fn request_reload(&self) {
        self.reload.notify_one();
    }

    /// Löst einen sofortigen Check aus. `false`, wenn der Sensor nicht läuft.
    pub fn check_now(&self, sensor_id: i64) -> bool {
        match self.tasks.lock().unwrap().get(&sensor_id) {
            Some(t) => {
                t.wake.notify_one();
                true
            }
            None => false,
        }
    }

    /// Signal eines Jobs (`/heartbeat/{token}`): merken, speichern und die Sensoren mit diesem Token sofort
    /// auswerten lassen. `false`, wenn kein Sensor das Token hat.
    pub async fn heartbeat(&self, token: &str, ok: bool, message: Option<String>) -> bool {
        let Some(ids) = self.topology().heartbeat_tokens.get(token).cloned() else { return false };
        let beat = heartbeat::Beat { at: Utc::now(), ok, message };
        heartbeat::record(token, beat.clone());
        // Die Tabelle braucht es nur für den Neustart; der laufende Betrieb liest aus dem Speicher.
        // Ein Schreibfehler darf den Job deshalb nicht scheitern lassen.
        let saved = sqlx::query(
            "INSERT INTO heartbeats (token, time, ok, message) VALUES ($1, $2, $3, $4)
             ON CONFLICT (token) DO UPDATE SET time = EXCLUDED.time, ok = EXCLUDED.ok, message = EXCLUDED.message",
        )
        .bind(token)
        .bind(beat.at)
        .bind(beat.ok)
        .bind(&beat.message)
        .execute(&self.pool)
        .await;
        if let Err(e) = saved {
            tracing::error!(error = %e, "storing heartbeat failed");
        }
        for id in ids {
            self.check_now(id);
        }
        true
    }

    /// Aktueller Zustand eines Sensors aus dem Speicher (`None`: noch nie geprüft / unbekannt).
    pub fn live_state(&self, sensor_id: i64) -> Option<LiveState> {
        self.runtime.lock().unwrap().get(&sensor_id).map(Runtime::live)
    }

    /// Zustand mehrerer Sensoren aus dem Speicher.
    pub fn live_states(&self, ids: impl IntoIterator<Item = i64>) -> HashMap<i64, LiveState> {
        let rt = self.runtime.lock().unwrap();
        ids.into_iter().filter_map(|id| rt.get(&id).map(|r| (id, r.live()))).collect()
    }

    /// Status aller Sensoren mit Laufzeitzustand. Fehlt ein Sensor, ist er `unknown`.
    pub fn live_statuses(&self) -> HashMap<i64, Status> {
        self.runtime.lock().unwrap().iter().map(|(id, r)| (*id, r.status)).collect()
    }

    pub async fn acknowledge(&self, sensor_id: i64, message: Option<String>) -> Result<(), String> {
        let now = Utc::now();
        let row = {
            let mut rt = self.runtime.lock().unwrap();
            let r = rt.get_mut(&sensor_id).ok_or("Sensor hat noch keinen Zustand")?;
            if r.status != Status::Down {
                return Err(format!("Sensor ist {}, nur 'down' kann bestätigt werden", r.status.as_str()));
            }
            r.status = Status::DownAck;
            r.status_since = now;
            r.acknowledged_at = Some(now);
            r.ack_message = message.clone();
            r.to_row(sensor_id)
        };
        self.write(WriteOp::Change {
            time: now,
            sensor_id,
            old: Status::Down,
            new: Status::DownAck,
            message: message.map(|m| format!("Bestätigt: {m}")),
        })
        .await;
        self.write(WriteOp::State(row)).await;
        Ok(())
    }

    /// Einträge im Kanal zum Writer (noch nicht übernommen) und dessen Grösse
    pub fn writer_queue(&self) -> (usize, usize) {
        let max = self.writer.max_capacity();
        (max - self.writer.capacity(), max)
    }

    pub fn max_concurrent(&self) -> usize {
        self.max_concurrent
    }

    async fn write(&self, op: WriteOp) {
        if let WriteOp::State(row) | WriteOp::StateLazy(row) = &op {
            self.ui.record(row);
        }
        if self.writer.send(op).await.is_err() {
            tracing::error!("writer channel closed");
        }
    }
}
