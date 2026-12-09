//! Monitoring-Engine: hält die Topologie im Speicher, plant Sensoren (ein tokio-Task pro Sensor),
//! wertet Ergebnisse aus und schreibt über den Writer in die DB.

mod cleanup;
mod notify;
pub mod topology;
mod sched;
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

    async fn reload_loop(self: Arc<Self>) {
        use tokio::time::{Instant, MissedTickBehavior, interval, interval_at};
        let mut full = interval_at(Instant::now() + FULL_RELOAD_EVERY, FULL_RELOAD_EVERY);
        let mut house = interval_at(Instant::now() + HOUSEKEEPING_EVERY, HOUSEKEEPING_EVERY);
        let mut merge = interval(CHANNEL_MERGE_EVERY);
        for t in [&mut full, &mut house, &mut merge] {
            t.set_missed_tick_behavior(MissedTickBehavior::Delay);
        }
        loop {
            let reload = tokio::select! {
                _ = self.reload.notified() => {
                    self.debounce_reload().await;
                    true
                }
                _ = full.tick() => true,
                _ = house.tick() => match self.housekeeping().await {
                    Ok(changed) => changed,
                    Err(e) => {
                        tracing::error!(error = %e, "housekeeping failed");
                        false
                    }
                },
                _ = merge.tick() => {
                    self.merge_new_channels().await;
                    false
                }
                _ = self.shutdown.cancelled() => return,
            };
            if reload {
                if let Err(e) = self.reload_now().await {
                    tracing::error!(error = %e, "reloading configuration failed");
                }
                full.reset();
            }
        }
    }

    /// Entprellen: viele API-Änderungen kurz hintereinander ergeben einen Reload. Gewartet wird, bis
    /// `RELOAD_QUIET` lang nichts mehr kam, höchstens aber `RELOAD_MAX_DELAY`.
    async fn debounce_reload(&self) {
        let deadline = tokio::time::Instant::now() + RELOAD_MAX_DELAY;
        loop {
            tokio::select! {
                _ = self.reload.notified() => {}
                _ = tokio::time::sleep(RELOAD_QUIET) => return,
                _ = tokio::time::sleep_until(deadline) => return,
                _ = self.shutdown.cancelled() => return,
            }
        }
    }

    /// Hebt abgelaufene Pausen in der DB auf. Gibt die Anzahl geänderter Objekte zurück.
    async fn clear_expired_pauses(&self) -> anyhow::Result<u64> {
        let mut n = 0;
        for table in ["groups", "devices", "sensors"] {
            n += sqlx::query(&format!(
                "UPDATE {table} SET paused = false, paused_until = NULL, pause_reason = NULL
                 WHERE paused AND paused_until <= now()"
            ))
            .execute(&self.pool)
            .await?
            .rows_affected();
        }
        Ok(n)
    }

    /// Zeitgesteuerte Arbeit ohne DB-Reload. `true`, wenn ein Reload nötig ist.
    async fn housekeeping(&self) -> anyhow::Result<bool> {
        if self.clear_expired_pauses().await? > 0 {
            return Ok(true);
        }
        // Beginn/Ende von Wartungsfenstern und zeitlich begrenzten Pausen sofort umsetzen
        self.wake_pause_changes(&self.topology());
        Ok(false)
    }

    /// Weckt Sensoren, deren Pausenzustand sich geändert hat (Pause/Resume/Wartung),
    /// statt bis zum nächsten Intervall zu warten.
    fn wake_pause_changes(&self, topo: &Topology) {
        let now = Utc::now();
        let to_wake: Vec<i64> = {
            let rt = self.runtime.lock().unwrap();
            topo.sensors
                .values()
                .filter(|def| {
                    let paused_manually = rt.get(&def.id).is_some_and(|r| {
                        r.status == Status::Paused
                            && !r
                                .message
                                .as_deref()
                                .is_some_and(|m| m.starts_with(DEPENDENCY_PAUSE) || m.starts_with(DEPENDENCY_PAUSE_OLD))
                    });
                    def.active_pause(now).is_some() != paused_manually
                })
                .map(|def| def.id)
                .collect()
        };
        if to_wake.is_empty() {
            return;
        }
        let tasks = self.tasks.lock().unwrap();
        for id in to_wake {
            if let Some(t) = tasks.get(&id) {
                t.wake.notify_one();
            }
        }
    }

    /// Übernimmt von der Engine angelegte Kanäle in die Topologie, ohne alles aus der DB neu zu laden.
    async fn merge_new_channels(&self) {
        let _guard = self.topo_lock.lock().await;
        let pending = std::mem::take(&mut *self.new_channels.lock().unwrap());
        if pending.is_empty() {
            return;
        }
        let current = self.topology();
        if let Some(topo) = current.with_new_channels(pending) {
            *self.topology.write().unwrap() = Arc::new(topo);
        }
    }

    async fn reload_now(self: &Arc<Self>) -> anyhow::Result<()> {
        self.clear_expired_pauses().await?;
        self.ensure_declared_channels().await?;

        let topo = {
            let _guard = self.topo_lock.lock().await;
            let mut conn = self.pool.acquire().await?;
            let topo = Arc::new(topology::load(&mut conn).await?);
            drop(conn);
            *self.topology.write().unwrap() = Arc::clone(&topo);
            topo
        };
        if let Some(cycle) = topo.find_cycle() {
            // Die API lehnt Zyklen ab; das hier fängt Altbestand und direkte DB-Änderungen ab
            tracing::error!(sensors = ?cycle, "dependency cycle: these sensors stay 'paused by dependency' until it is removed");
        }

        let (mut started, mut stopped) = (0usize, 0usize);
        {
            let mut tasks = self.tasks.lock().unwrap();
            tasks.retain(|id, h| {
                let keep = topo.sensors.get(id).is_some_and(|d| d.fingerprint == h.fingerprint);
                if !keep {
                    h.cancel.cancel();
                    stopped += 1;
                }
                keep
            });
            // Neu zu startende Sensoren (Neustart, Import, geänderte Konfiguration)
            let mut new_ids: Vec<i64> = topo.sensors.keys().filter(|id| !tasks.contains_key(id)).copied().collect();
            new_ids.sort_unstable();
            let n = new_ids.len();
            let mut rng = rand::thread_rng();
            for (k, id) in new_ids.iter().enumerate() {
                let def = &topo.sensors[id];
                let cancel = self.shutdown.child_token();
                let wake = Arc::new(Notify::new());
                let delay = if n <= QUICK_START_MAX {
                    // Einzelne neue/geänderte Sensoren sofort prüfen
                    Duration::from_millis(rng.gen_range(0..=1000))
                } else {
                    // Viele auf einmal: Erstchecks gleichmässig über das Intervall (max. START_SPREAD_MAX)
                    // verteilen, damit nicht alle gleichzeitig Ziele, DNS-Resolver und Slots belasten.
                    let spread = def.settings.interval.min(START_SPREAD_MAX).as_secs_f64();
                    let jitter: f64 = rng.gen_range(0.0..1.0);
                    Duration::from_secs_f64(spread * (k as f64 + jitter) / n as f64)
                };
                tokio::spawn(Arc::clone(self).supervise_sensor(*id, cancel.clone(), Arc::clone(&wake), delay));
                tasks.insert(*id, TaskHandle { fingerprint: def.fingerprint.clone(), cancel, wake });
                started += 1;
            }
        }
        self.runtime.lock().unwrap().retain(|id, _| topo.sensors.contains_key(id));
        self.sched_retain(|id| topo.sensors.contains_key(id));
        self.wake_pause_changes(&topo);

        if started > 0 || stopped > 0 {
            tracing::info!(sensors = topo.sensors.len(), started, stopped, "configuration reloaded");
        } else {
            tracing::debug!(sensors = topo.sensors.len(), "configuration reloaded (no task changes)");
        }
        Ok(())
    }

    async fn run_sensor(self: Arc<Self>, id: i64, cancel: CancellationToken, wake: Arc<Notify>, delay: Duration) {
        self.sched_waiting(id, delay);
        tokio::select! {
            _ = tokio::time::sleep(delay) => {}
            _ = wake.notified() => {}
            _ = cancel.cancelled() => return,
        }
        let Some(def) = self.topology().sensors.get(&id).cloned() else { return };
        // Probe einmal pro Task bauen (HTTP-Client, Resolver, ...). Config-Änderungen starten den Task neu.
        let probe = Probe::build(&def.sensor_type, &def.config, &def.host, &def.settings);

        // Fester Takt: der nächste Termin ist der letzte Termin plus Intervall, nicht das Ende des Checks
        // plus Intervall. Sonst wäre die Periode Intervall + Checkdauer (ein Sensor im Timeout liefe
        // z.B. alle 80 s statt alle 60 s).
        let mut due = tokio::time::Instant::now();
        loop {
            // Immer die aktuelle Definition verwenden (Pausen, Limits, Abhängigkeiten ändern sich ohne Neustart)
            let Some(def) = self.topology().sensors.get(&id).cloned() else { return };
            tokio::select! {
                _ = self.check_once(&def, &probe) => {}
                _ = cancel.cancelled() => return,
            }
            let now = tokio::time::Instant::now();
            due = next_due(due, def.settings.interval, now);
            self.sched_waiting(id, due - now);
            tokio::select! {
                _ = tokio::time::sleep_until(due) => {}
                // Ausserplanmässiger Check (Jetzt prüfen, Abhängigkeit, Pause): Takt ab jetzt neu ausrichten
                _ = wake.notified() => due = tokio::time::Instant::now(),
                _ = cancel.cancelled() => return,
            }
        }
    }

    async fn check_once(self: &Arc<Self>, def: &Arc<SensorDef>, probe: &Result<Probe, String>) {
        if let Some(msg) = def.active_pause(Utc::now()) {
            return self.set_paused(def, msg).await;
        }
        if let Some(blocker) = self.blocking_dependency(def) {
            return self.set_paused(def, format!("{DEPENDENCY_PAUSE}{blocker}")).await;
        }
        let probe = match probe {
            Ok(p) => p,
            Err(e) => return self.process(def, Outcome::down(format!("Konfigurationsfehler: {e}")), Duration::ZERO).await,
        };

        let outcome;
        let elapsed;
        {
            self.sched_phase(def.id, sched::Phase::Queued);
            let Ok(_permit) = self.semaphore.acquire().await else { return };
            self.sched_phase(def.id, sched::Phase::Running);
            // Dauer erst ab freiem Slot messen (Wartezeit auf den Slot gehört nicht zur Antwortzeit)
            let start = Instant::now();
            // Probes halten ihr Timeout selbst ein; das hier ist nur das Sicherheitsnetz
            outcome = match tokio::time::timeout(def.settings.timeout + Duration::from_secs(5), probe.run()).await {
                Ok(o) => o,
                Err(_) => Outcome::down("Zeitüberschreitung"),
            };
            elapsed = start.elapsed();
        }
        self.sched_done(def.id, elapsed);
        self.process(def, outcome, elapsed).await;
    }

    /// Startet den Sensor-Task und startet ihn nach einem Panic neu. Ohne das bliebe der Sensor
    /// still auf seinem letzten Status stehen (der Task stünde weiter in `tasks`).
    async fn supervise_sensor(self: Arc<Self>, id: i64, cancel: CancellationToken, wake: Arc<Notify>, delay: Duration) {
        use futures_util::FutureExt;
        let mut delay = delay;
        loop {
            let run = Arc::clone(&self).run_sensor(id, cancel.clone(), Arc::clone(&wake), delay);
            if std::panic::AssertUnwindSafe(run).catch_unwind().await.is_ok() || cancel.is_cancelled() {
                return;
            }
            tracing::error!(sensor = id, "sensor task panicked, restarting in 30 s");
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(30)) => {}
                _ = cancel.cancelled() => return,
            }
            delay = Duration::ZERO;
        }
    }

    fn blocking_dependency(&self, def: &SensorDef) -> Option<String> {
        if def.deps.is_empty() {
            return None;
        }
        let rt = self.runtime.lock().unwrap();
        let blocker = def.deps.iter().find(|d| {
            // Auch während der Wiederholungsversuche (consecutive_fail > 0, Status noch `warning`): sonst gehen
            // abhängige Sensoren vor dem Master auf `down` und lösen eigene Meldungen aus.
            rt.get(d).is_some_and(|r| r.status.is_down() || r.status == Status::Paused || r.consecutive_fail > 0)
        })?;
        let topo = self.topology();
        Some(match topo.sensors.get(blocker) {
            Some(s) => format!("{} / {} (#{})", s.device_name, s.name, s.id),
            None => format!("#{blocker}"),
        })
    }

    async fn set_paused(self: &Arc<Self>, def: &Arc<SensorDef>, msg: String) {
        let now = Utc::now();
        let (old, row) = {
            let mut rt = self.runtime.lock().unwrap();
            let r = rt.entry(def.id).or_insert_with(Runtime::new);
            if r.status == Status::Paused && r.message.as_deref() == Some(msg.as_str()) {
                return;
            }
            let old = r.status;
            if old != Status::Paused {
                r.status_since = now;
            }
            r.status = Status::Paused;
            r.message = Some(msg.clone());
            r.consecutive_fail = 0;
            r.acknowledged_at = None;
            r.ack_message = None;
            (old, r.to_row(def.id))
        };
        if old != Status::Paused {
            self.write(WriteOp::Change { time: now, sensor_id: def.id, old, new: Status::Paused, message: Some(msg) })
                .await;
            self.wake_dependents(def.id);
        }
        self.write(WriteOp::State(row)).await;
    }

    async fn process(self: &Arc<Self>, def: &Arc<SensorDef>, outcome: Outcome, elapsed: Duration) {
        let now = Utc::now();

        // Neue Kanäle anlegen (ausserhalb des Locks)
        let missing: Vec<ChannelSpec> = {
            let rt = self.runtime.lock().unwrap();
            let known = rt.get(&def.id).map(|r| &r.channel_ids);
            outcome
                .values
                .iter()
                .filter(|v| {
                    !def.channels.contains_key(v.spec.key.as_ref())
                        && !known.is_some_and(|k| k.contains_key(v.spec.key.as_ref()))
                })
                .map(|v| v.spec.clone())
                .collect()
        };
        let mut created = Vec::new();
        for spec in missing {
            match self.ensure_channel(def.id, &spec).await {
                Ok(c) => created.push((spec.key.to_string(), c)),
                Err(e) => tracing::error!(sensor = def.id, channel = %spec.key, error = %e, "creating channel failed"),
            }
        }
        if !created.is_empty() {
            // Neue Kanäle gesammelt in die Topologie übernehmen (Limits, UI-Anzeige von Wert und Einheit).
            // Kein voller Reload: nach einem grossen Import legt fast jeder Erstcheck Kanäle an.
            self.new_channels
                .lock()
                .unwrap()
                .extend(created.iter().map(|(k, c)| (def.id, k.clone(), c.clone())));
        }

        let mut measurements = Vec::new();
        let (old, new, message, row, was_failing, is_failing) = {
            let mut rt = self.runtime.lock().unwrap();
            let r = rt.entry(def.id).or_insert_with(Runtime::new);
            r.channel_ids.extend(created.into_iter().map(|(k, c)| (k, c.id)));
            let was_failing = r.consecutive_fail > 0;

            let mut values = Map::new();
            let mut limit_status = Status::Up;
            let mut limit_msg: Option<String> = None;
            for v in &outcome.values {
                let key = v.spec.key.as_ref();
                let (cid, limits) = match def.channels.get(key) {
                    Some(c) => (Some(c.id), Some(c.limits.clone())),
                    None => (r.channel_ids.get(key).copied(), v.spec.default_limits.clone()),
                };
                if let Some(cid) = cid {
                    measurements.push((cid, v.value));
                }
                values.insert(key.to_string(), json!(v.value));
                if let Some(l) = limits.filter(|l| l.enabled) {
                    if let Some((st, m)) = eval_limits(&l, v.value, &v.spec) {
                        if st.severity() > limit_status.severity() {
                            limit_status = st;
                            limit_msg = Some(m);
                        }
                    }
                }
            }

            let (mut new, message) = if outcome.ok {
                r.consecutive_fail = 0;
                match limit_msg {
                    Some(m) => (limit_status, format!("{m} ({})", outcome.message)),
                    None => (Status::Up, outcome.message.clone()),
                }
            } else {
                r.consecutive_fail += 1;
                let retries = i32::try_from(def.settings.retries).unwrap_or(i32::MAX);
                if r.consecutive_fail > retries {
                    (Status::Down, outcome.message.clone())
                } else {
                    (Status::Warning, format!("{} (Wiederholung {}/{})", outcome.message, r.consecutive_fail, retries))
                }
            };
            // Bestätigung bleibt bestehen, solange der Sensor down ist
            if new == Status::Down && r.status == Status::DownAck {
                new = Status::DownAck;
            }

            let old = r.status;
            if new != old {
                r.status_since = now;
                if new != Status::DownAck {
                    r.acknowledged_at = None;
                    r.ack_message = None;
                }
            }
            r.status = new;
            r.message = Some(message.clone());
            r.last_check_at = Some(now);
            if new == Status::Up {
                r.last_up_at = Some(now);
            }
            if new.is_down() {
                r.last_down_at = Some(now);
            }
            r.last_values = values;
            (old, new, message, r.to_row(def.id), was_failing, r.consecutive_fail > 0)
        };

        for (channel_id, value) in measurements {
            self.write(WriteOp::Measurement { time: now, channel_id, value }).await;
        }
        self.write(WriteOp::Result {
            time: now,
            sensor_id: def.id,
            status: new,
            duration_ms: elapsed.as_millis().min(i32::MAX as u128) as i32,
            message: message.clone(),
        })
        .await;
        if old != new {
            self.write(WriteOp::Change { time: now, sensor_id: def.id, old, new, message: Some(message.clone()) })
                .await;
            self.dispatch_notifications(def, old, new, &message, now);
        }
        // Abhängige sofort prüfen lassen, wenn dieser Sensor sie neu blockiert (down/paused) oder wieder
        // freigibt. Blockiert sind sie schon während der Wiederholungsversuche (siehe blocking_dependency);
        // dann warten sie aber ihren eigenen Takt ab, damit ein einzelner Aussetzer nicht alle umschaltet.
        let blocking = |s: Status| s.is_down() || s == Status::Paused;
        let released = (blocking(old) || was_failing) && !(blocking(new) || is_failing);
        if blocking(old) != blocking(new) || released {
            self.wake_dependents(def.id);
        }
        // Ohne Statuswechsel reicht es, den Zustand gelegentlich in die DB zu schreiben (siehe writer)
        self.write(if old != new { WriteOp::State(row) } else { WriteOp::StateLazy(row) }).await;
    }

    /// Feste Kanäle aller Sensoren anlegen, die noch fehlen (neue, pausierte, nie gemessene Sensoren).
    /// Ein einziges INSERT; bestehende Kanäle und ihre Limits bleiben unverändert.
    async fn ensure_declared_channels(&self) -> sqlx::Result<()> {
        let mut types = Vec::new();
        let mut keys = Vec::new();
        let mut names = Vec::new();
        let mut units: Vec<Option<String>> = Vec::new();
        let mut primary = Vec::new();
        let mut enabled = Vec::new();
        let (mut max_err, mut max_warn, mut min_warn, mut min_err): (Vec<Option<f64>>, Vec<_>, Vec<_>, Vec<_>) =
            Default::default();
        for t in crate::sensors::TYPES_WITH_DECLARED_CHANNELS {
            for spec in crate::sensors::declared_channels(t) {
                let l = spec.default_limits.clone().unwrap_or_default();
                types.push(t.to_string());
                keys.push(spec.key.to_string());
                names.push(spec.name.to_string());
                units.push(spec.unit.as_deref().map(str::to_string));
                primary.push(spec.primary);
                enabled.push(l.enabled);
                max_err.push(l.max_error);
                max_warn.push(l.max_warning);
                min_warn.push(l.min_warning);
                min_err.push(l.min_error);
            }
        }
        let n = sqlx::query(
            "INSERT INTO channels (sensor_id, key, name, unit, is_primary, limits_enabled,
                                   limit_max_error, limit_max_warning, limit_min_warning, limit_min_error)
             SELECT s.id, d.key, d.name, d.unit, d.is_primary, d.enabled, d.max_err, d.max_warn, d.min_warn, d.min_err
             FROM sensors s
             JOIN unnest($1::text[], $2::text[], $3::text[], $4::text[], $5::bool[], $6::bool[],
                         $7::float8[], $8::float8[], $9::float8[], $10::float8[]) WITH ORDINALITY
                  AS d(sensor_type, key, name, unit, is_primary, enabled, max_err, max_warn, min_warn, min_err, ord)
               ON d.sensor_type = s.sensor_type
             WHERE NOT EXISTS (SELECT 1 FROM channels c WHERE c.sensor_id = s.id AND c.key = d.key)
             ORDER BY s.id, d.ord
             ON CONFLICT (sensor_id, key) DO NOTHING",
        )
        .bind(&types)
        .bind(&keys)
        .bind(&names)
        .bind(&units)
        .bind(&primary)
        .bind(&enabled)
        .bind(&max_err)
        .bind(&max_warn)
        .bind(&min_warn)
        .bind(&min_err)
        .execute(&self.pool)
        .await?
        .rows_affected();
        if n > 0 {
            tracing::info!(channels = n, "declared channels created");
        }
        Ok(())
    }

    async fn ensure_channel(&self, sensor_id: i64, spec: &ChannelSpec) -> sqlx::Result<ChannelDef> {
        let l = spec.default_limits.clone().unwrap_or_default();
        #[allow(clippy::type_complexity)]
        let row: (i64, String, Option<String>, bool, bool, Option<f64>, Option<f64>, Option<f64>, Option<f64>, Option<String>) =
            sqlx::query_as(
                "INSERT INTO channels (sensor_id, key, name, unit, is_primary, limits_enabled,
                                       limit_max_error, limit_max_warning, limit_min_warning, limit_min_error)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
                 ON CONFLICT (sensor_id, key) DO UPDATE SET unit = EXCLUDED.unit
                 RETURNING id, name, unit, is_primary, limits_enabled, limit_max_error, limit_max_warning,
                           limit_min_warning, limit_min_error, limit_message",
            )
            .bind(sensor_id)
            .bind(spec.key.as_ref())
            .bind(spec.name.as_ref())
            .bind(spec.unit.as_deref())
            .bind(spec.primary)
            .bind(l.enabled)
            .bind(l.max_error)
            .bind(l.max_warning)
            .bind(l.min_warning)
            .bind(l.min_error)
            .fetch_one(&self.pool)
            .await?;
        Ok(ChannelDef {
            id: row.0,
            name: row.1,
            unit: row.2,
            is_primary: row.3,
            limits: Limits {
                enabled: row.4,
                max_error: row.5,
                max_warning: row.6,
                min_warning: row.7,
                min_error: row.8,
                message: row.9,
            },
        })
    }

    fn wake_dependents(&self, sensor_id: i64) {
        let topo = self.topology();
        let Some(deps) = topo.dependents.get(&sensor_id) else { return };
        let tasks = self.tasks.lock().unwrap();
        for d in deps {
            if let Some(t) = tasks.get(d) {
                t.wake.notify_one();
            }
        }
    }
}

/// Nächster Termin im festen Takt ab `prev`. Hat ein Check länger als ein Intervall gedauert,
/// werden verpasste Termine übersprungen statt im Schnellfeuer nachgeholt.
fn next_due(prev: tokio::time::Instant, interval: Duration, now: tokio::time::Instant) -> tokio::time::Instant {
    let interval = interval.max(Duration::from_secs(1));
    // checked_add: ein absurd grosses Intervall darf den Task nicht per Überlauf abstürzen lassen
    let Some(next) = prev.checked_add(interval) else {
        return now + Duration::from_secs(crate::models::MAX_INTERVAL_SECS);
    };
    if next > now {
        return next;
    }
    let behind = now.duration_since(prev).as_nanos();
    let steps = behind / interval.as_nanos() + 1;
    prev + Duration::from_nanos((interval.as_nanos() * steps).min(u64::MAX as u128) as u64)
}

fn eval_limits(l: &Limits, v: f64, spec: &ChannelSpec) -> Option<(Status, String)> {
    let checks = [
        (l.max_error, Status::Down, true),
        (l.min_error, Status::Down, false),
        (l.max_warning, Status::Warning, true),
        (l.min_warning, Status::Warning, false),
    ];
    for (limit, status, is_max) in checks {
        let Some(x) = limit else { continue };
        let violated = if is_max { v > x } else { v < x };
        if violated {
            let msg = l.message.clone().unwrap_or_else(|| {
                let unit = spec.unit.as_deref().unwrap_or("");
                let kind = if status == Status::Down { "Fehlerlimit" } else { "Warnlimit" };
                let dir = if is_max { "über" } else { "unter" };
                format!("{}: {v} {unit} {dir} dem {kind} {x}", spec.name)
            });
            return Some((status, msg));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::Instant;

    #[test]
    fn next_due_keeps_fixed_cadence() {
        let t0 = Instant::now();
        let i = Duration::from_secs(60);
        // Check dauerte 20 s (z.B. Timeout): nächster Termin trotzdem t0 + 60 s
        assert_eq!(next_due(t0, i, t0 + Duration::from_secs(20)), t0 + i);
        // Check dauerte 130 s: verpasste Termine (60, 120) überspringen, nächster 180
        assert_eq!(next_due(t0, i, t0 + Duration::from_secs(130)), t0 + Duration::from_secs(180));
        // Genau auf dem Termin fertig: nächster Termin, nicht sofort
        assert_eq!(next_due(t0, i, t0 + i), t0 + 2 * i);
    }
}
