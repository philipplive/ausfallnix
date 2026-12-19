//! `GET /health` (unter `/api/v1` bzw. `/ui/api`, mit Anmeldung): Zustand des Servers für die Seite
//! «Health». Nicht zu verwechseln mit dem öffentlichen `/health` ohne Anmeldung (nur «ok» und Version).
//!
//! Inhalt: CPU und Prozess, Festplatte, Grösse der Datenbank, Schreiben in die Datenbank, Webhooks
//! und Datenbank-Wartung.
//!
//! Die Wartung macht TimescaleDB mit Hintergrundjobs (Kompression, Löschfristen, Aggregate).
//! Geprüft wird zweifach: ob die Jobs laufen (Status, letzter Erfolg) und ob ihre Wirkung
//! eingetreten ist (Chunks komprimiert bzw. gelöscht, Aggregate aktuell). Hängen die
//! Hintergrundprozesse, bleibt der Job-Status auf «Success» stehen; nur das Alter des letzten
//! Erfolgs und die Wirkung zeigen das.
//!
//! Die Seite fragt alle 2 Sekunden ab, pro offenem Browser-Tab. Die Werte aus dem Speicher (CPU,
//! Prozess, Netzwerk, Schreiben) sind jedes Mal frisch. Was die Datenbank abfragt (Grösse,
//! Webhooks, Wartung), ändert sich nur im Minutentakt und wird deshalb höchstens alle
//! [`SLOW_TTL`] neu gelesen ([`HealthCache`]); `sampled_at` nennt den Stand.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use axum::{Extension, Json, extract::State};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::PgPool;

use super::auth::Role;
use super::{ApiResult, AppState, Caller};
use crate::sysmon::{CpuSample, NetSample};
use crate::engine::{WRITER_MAX_BUFFERED, WRITER_STATS};

/// Puffer, bevor ein Job oder seine Wirkung als überfällig gilt
const GRACE_SECS: f64 = 15.0 * 60.0;

#[derive(Serialize, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
enum Level {
    Unknown,
    Up,
    Warning,
    Down,
}

/// So lange gelten die Ergebnisse der Datenbankabfragen der Seite «Health»
pub const SLOW_TTL: Duration = Duration::from_secs(30);

/// Zwischenspeicher für die Teile der Seite «Health», die die Datenbank abfragen. Alle Betrachter
/// teilen ihn sich: die Last hängt nicht davon ab, wie viele Tabs offen sind.
#[derive(Default)]
pub struct HealthCache {
    database: Slot,
    maintenance: Slot,
    /// Webhooks mit Details (Namen, Fehlermeldungen) und ohne: getrennt, damit kein Leser die
    /// Fassung für Admins aus dem Zwischenspeicher bekommt
    webhooks_admin: Slot,
    webhooks_read: Slot,
}

#[derive(Default)]
struct Slot(tokio::sync::Mutex<Option<(Instant, Value)>>);

impl Slot {
    /// Der gespeicherte Wert, solange er jünger als `ttl` ist, sonst das Ergebnis von `load` (mit
    /// `sampled_at`). Fehler werden nicht gespeichert: der nächste Aufruf versucht es wieder.
    /// Gleichzeitige Aufrufe warten auf denselben Ladevorgang, statt selbst abzufragen.
    async fn get<F, Fut>(&self, ttl: Duration, load: F) -> Result<Value, sqlx::Error>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<Value, sqlx::Error>>,
    {
        let mut slot = self.0.lock().await;
        if let Some((_, v)) = slot.as_ref().filter(|(at, _)| at.elapsed() < ttl) {
            return Ok(v.clone());
        }
        let mut v = load().await?;
        if let Some(o) = v.as_object_mut() {
            o.insert("sampled_at".into(), json!(Utc::now()));
        }
        *slot = Some((Instant::now(), v.clone()));
        Ok(v)
    }
}

/// Antwort von `GET /health`. Die Abschnitte ohne festes Schema sind Diagnosedaten für die Seite «Health»
/// der Weboberfläche; ihr Aufbau kann sich zwischen Versionen ändern. Jeder hat ein Feld `status`
/// (`up`, `warning`, `down`, `unknown`) mit `message`, oder `error`, wenn er nicht lesbar war.
#[derive(utoipa::ToSchema)]
#[allow(dead_code)] // beschreibt die Antwort; gebaut wird sie abschnittsweise als JSON
pub struct Health {
    /// CPU-Last des Rechners und Anteil des Ausfallnix-Prozesses
    cpu: CpuSample,
    /// Speicher und offene Dateien des Prozesses: `memory_bytes`, `open_files`, `open_files_limit`,
    /// `open_files_needed`, `max_concurrent`, `status`, `message`
    #[schema(value_type = Object)]
    process: Value,
    /// Netzwerkverkehr des Rechners; `null`, solange noch keine zwei Messungen vorliegen
    network: Option<NetSample>,
    /// Festplatte des Prozesses (unter Docker die des Containers): `path`, `usage`, `status`, `message`
    #[schema(value_type = Object)]
    disk: Value,
    /// Eigene Datenbank: `name`, `size_bytes`, `sampled_at`
    #[schema(value_type = Object)]
    database: Value,
    /// Schreiben in die Datenbank: `buffered`, `buffer_max`, `queue`, `queue_max`, `failed_flushes`,
    /// `dropped_rows`, `last_ok`, `last_fail`, `status`, `message`
    #[schema(value_type = Object)]
    writer: Value,
    /// Webhooks: Zähler der letzten 24 Stunden und die Warteschlange (`outbox`). Namen und
    /// Fehlermeldungen (`targets`, `outbox.last_error`) nur mit Rolle `admin`.
    #[schema(value_type = Object)]
    webhooks: Value,
    /// Wartung durch TimescaleDB: `status`, `jobs`, `compression`, `retention`, `aggregates`
    #[schema(value_type = Object)]
    maintenance: Value,
}

/// Zustand von Ausfallnix
///
/// CPU, Speicher, Festplatte, Datenbank, Schreibpuffer, Webhooks und die Wartungsjobs von TimescaleDB.
/// Was die Datenbank abfragt, ist bis zu 30 Sekunden alt (`sampled_at`). Nicht zu verwechseln mit dem
/// öffentlichen `/health` ohne Anmeldung, das nur «ok» und die Version meldet.
#[utoipa::path(
    get,
    path = "/health",
    tag = "System",
    responses((status = 200, description = "Zustand aller Teile", body = Health))
)]
pub async fn health(State(st): State<AppState>, Extension(c): Extension<Caller>) -> ApiResult<Json<Value>> {
    let cache = &st.health_cache;
    let database = cache
        .database
        .get(SLOW_TTL, || async {
            let (name, size): (String, i64) =
                sqlx::query_as("SELECT current_database()::text, pg_database_size(current_database())").fetch_one(&st.pool).await?;
            Ok(json!({ "name": name, "size_bytes": size }))
        })
        .await?;
    // Fehlen Rechte oder ist TimescaleDB anders aufgebaut, soll der Rest der Seite trotzdem gehen
    let maintenance = match cache.maintenance.get(SLOW_TTL, || maintenance(&st.pool)).await {
        Ok(m) => m,
        Err(e) => json!({ "error": format!("TimescaleDB-Informationen nicht lesbar: {e}") }),
    };
    let details = c.role >= Role::Admin;
    let slot = if details { &cache.webhooks_admin } else { &cache.webhooks_read };
    let webhooks = match slot.get(SLOW_TTL, || webhooks(&st.pool, details)).await {
        Ok(w) => w,
        Err(e) => json!({ "error": format!("Benachrichtigungen nicht lesbar: {e}") }),
    };
    let disk = disk().await;
    let cpu = st.sysmon.cpu();
    let process = process(&cpu, st.engine.max_concurrent(), st.pool.options().get_max_connections() as u64);
    Ok(Json(json!({
        "cpu": cpu,
        "process": process,
        "network": st.sysmon.network(),
        "disk": disk,
        "database": database,
        "writer": writer(&st),
        "webhooks": webhooks,
        "maintenance": maintenance,
    })))
}

// ---------------------------------------------------------------------------------------------
// Prozess: offene Dateien

/// Offene Dateien: Auslastung des Limits, und ob das Limit für die eingestellte Parallelität reicht.
/// Jede laufende Prüfung braucht mindestens einen Socket, dazu kommen DB-Verbindungen und Reserve.
/// Ist das Limit erreicht, scheitern Prüfungen mit «Too many open files» (falsche Down-Meldungen).
fn process(cpu: &crate::sysmon::CpuSample, max_concurrent: usize, db_connections: u64) -> Value {
    let needed = max_concurrent as u64 + db_connections + 200;
    let (status, message) = match (cpu.open_files, cpu.open_files_limit) {
        (Some(open), Some(limit)) if limit > 0 => {
            let ratio = open as f64 / limit as f64;
            if ratio >= 0.9 {
                (Level::Down, "Fast alle Dateideskriptoren belegt".to_string())
            } else if ratio >= 0.7 {
                (Level::Warning, "Mehr als 70 % der Dateideskriptoren belegt".to_string())
            } else if needed > limit {
                (
                    Level::Warning,
                    format!(
                        "Limit {limit} ist knapp: bei MAX_CONCURRENT_CHECKS={max_concurrent} werden bis zu {needed} gebraucht"
                    ),
                )
            } else {
                (Level::Up, "OK".to_string())
            }
        }
        _ => (Level::Unknown, "Offene Dateien sind nur unter Linux messbar".to_string()),
    };
    json!({
        "memory_bytes": cpu.process_memory_bytes,
        "open_files": cpu.open_files,
        "open_files_limit": cpu.open_files_limit,
        "open_files_needed": needed,
        "max_concurrent": max_concurrent,
        "status": status,
        "message": message,
    })
}

// ---------------------------------------------------------------------------------------------
// Festplatte: die des Ausfallnix-Prozesses (unter Docker die des Containers), mit denselben
// Schwellen wie die Standard-Limits des Sensors `system`

async fn disk() -> Value {
    let measured = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        tokio::task::spawn_blocking(|| crate::sysmon::disk_usage(std::path::Path::new("/"))),
    )
    .await;
    match measured {
        Ok(Ok(Ok(u))) => {
            let (status, message) = disk_level(u.free_percent);
            json!({ "path": "/", "usage": u, "status": status, "message": message })
        }
        Ok(Ok(Err(e))) => json!({ "path": "/", "error": format!("Festplatte nicht messbar: {e}") }),
        Ok(Err(e)) => json!({ "path": "/", "error": format!("Festplatte nicht messbar: {e}") }),
        Err(_) => json!({ "path": "/", "error": "Festplatte nicht messbar: Zeitüberschreitung" }),
    }
}

fn disk_level(free_percent: f64) -> (Level, String) {
    use crate::sysmon::{DISK_FREE_ERROR_PERCENT as ERROR, DISK_FREE_WARNING_PERCENT as WARNING};
    if free_percent < ERROR {
        (Level::Down, format!("Weniger als {ERROR} % frei"))
    } else if free_percent < WARNING {
        (Level::Warning, format!("Weniger als {WARNING} % frei"))
    } else {
        (Level::Up, "OK".into())
    }
}

// ---------------------------------------------------------------------------------------------
// Schreiben in die Datenbank

fn writer(st: &AppState) -> Value {
    let s = &WRITER_STATS;
    let (queue, queue_max) = st.engine.writer_queue();
    let last_ok = s.last_ok.load(Ordering::Relaxed);
    let last_fail = s.last_fail.load(Ordering::Relaxed);
    let dropped = s.dropped_rows.load(Ordering::Relaxed);
    let ts = |ms: i64| (ms > 0).then(|| DateTime::from_timestamp_millis(ms)).flatten();
    let (status, message) = if last_fail > last_ok {
        (Level::Down, "Schreiben schlägt fehl, die Daten werden gepuffert und wiederholt".to_string())
    } else if dropped > 0 {
        (Level::Warning, format!("Seit dem Start {dropped} Zeilen verworfen (Puffer voll oder ungültige Daten)"))
    } else {
        (Level::Up, "OK".to_string())
    };
    json!({
        "buffered": s.buffered.load(Ordering::Relaxed),
        "buffer_max": WRITER_MAX_BUFFERED,
        "queue": queue,
        "queue_max": queue_max,
        "failed_flushes": s.failed_flushes.load(Ordering::Relaxed),
        "dropped_rows": dropped,
        "last_ok": ts(last_ok),
        "last_fail": ts(last_fail),
        "status": status,
        "message": message,
    })
}

// ---------------------------------------------------------------------------------------------
// Webhooks: schlägt der Versand fehl, kommen Alarme nicht an

#[derive(sqlx::FromRow)]
struct TargetRow {
    id: i64,
    name: String,
    enabled: bool,
    sent_24h: i64,
    failed_24h: i64,
    last_success: Option<DateTime<Utc>>,
    last_failure: Option<DateTime<Utc>>,
    last_error: Option<String>,
}

#[derive(sqlx::FromRow)]
struct OutboxRow {
    pending: i64,
    overdue: i64,
    retrying: i64,
    oldest_due: Option<DateTime<Utc>>,
    last_error: Option<String>,
}

fn judge_target(t: &TargetRow) -> (Level, String) {
    if !t.enabled {
        return (Level::Unknown, "Deaktiviert".into());
    }
    let failing = match (t.last_failure, t.last_success) {
        (Some(f), Some(s)) => f > s,
        (Some(_), None) => true,
        _ => false,
    };
    if failing {
        return match t.last_error.as_deref().map(str::trim) {
            Some(e) if !e.is_empty() => (Level::Down, format!("Letzter Versand fehlgeschlagen: {e}")),
            _ => (Level::Down, "Letzter Versand fehlgeschlagen".into()),
        };
    }
    if t.failed_24h > 0 {
        return (Level::Warning, format!("{} Fehlschläge in 24 h, danach wieder erfolgreich", t.failed_24h));
    }
    if t.last_success.is_none() {
        return (Level::Up, "Noch nichts versendet".into());
    }
    (Level::Up, "OK".into())
}

/// Details (Namen, Fehlermeldungen) nur für Admins, wie das Benachrichtigungs-Protokoll
async fn webhooks(pool: &PgPool, details: bool) -> Result<Value, sqlx::Error> {
    let targets: Vec<TargetRow> = sqlx::query_as(
        "SELECT t.id, t.name, t.enabled,
                count(l.time) FILTER (WHERE l.time > now() - interval '24 hours')::int8 AS sent_24h,
                count(l.time) FILTER (WHERE l.time > now() - interval '24 hours' AND NOT l.success)::int8 AS failed_24h,
                max(l.time) FILTER (WHERE l.success) AS last_success,
                max(l.time) FILTER (WHERE NOT l.success) AS last_failure,
                (SELECT e.error FROM notification_log e
                  WHERE e.target_id = t.id AND NOT e.success AND e.time > now() - interval '30 days'
                  ORDER BY e.time DESC LIMIT 1) AS last_error
           FROM notification_targets t
           LEFT JOIN notification_log l ON l.target_id = t.id AND l.time > now() - interval '30 days'
          GROUP BY t.id
          ORDER BY t.name",
    )
    .fetch_all(pool)
    .await?;
    // Ausstehende Meldungen: überfällig heisst, der Versand kommt nicht hinterher oder hängt
    let outbox: OutboxRow = sqlx::query_as(
        "SELECT count(*)::int8 AS pending,
                count(*) FILTER (WHERE due_at < now() - interval '2 minutes')::int8 AS overdue,
                count(*) FILTER (WHERE attempts > 0)::int8 AS retrying,
                min(due_at) AS oldest_due,
                (SELECT o.last_error FROM notification_outbox o WHERE o.last_error IS NOT NULL ORDER BY o.id DESC LIMIT 1) AS last_error
           FROM notification_outbox",
    )
    .fetch_one(pool)
    .await?;

    let judged: Vec<(Level, String)> = targets.iter().map(judge_target).collect();
    let (outbox_status, outbox_message) = if outbox.overdue > 0 {
        (Level::Down, format!("{} Meldungen sind überfällig", outbox.overdue))
    } else if outbox.retrying > 0 {
        (Level::Warning, format!("{} Meldungen werden nach Fehlern erneut versucht", outbox.retrying))
    } else {
        (Level::Up, "OK".into())
    };
    let status = judged.iter().map(|(l, _)| *l).chain([outbox_status]).max().unwrap_or(Level::Unknown);

    let mut out = json!({
        "status": status,
        "details": details,
        "targets_total": targets.len(),
        "targets_failing": judged.iter().filter(|(l, _)| *l == Level::Down).count(),
        "sent_24h": targets.iter().map(|t| t.sent_24h).sum::<i64>(),
        "failed_24h": targets.iter().map(|t| t.failed_24h).sum::<i64>(),
        "outbox": {
            "pending": outbox.pending,
            "overdue": outbox.overdue,
            "retrying": outbox.retrying,
            "oldest_due": outbox.oldest_due,
            "status": outbox_status,
            "message": outbox_message,
        },
    });
    if details {
        out["outbox"]["last_error"] = json!(outbox.last_error);
        out["targets"] = targets
            .iter()
            .zip(&judged)
            .map(|(t, (status, message))| {
                json!({
                    "id": t.id,
                    "name": t.name,
                    "enabled": t.enabled,
                    "sent_24h": t.sent_24h,
                    "failed_24h": t.failed_24h,
                    "last_success": t.last_success,
                    "last_failure": t.last_failure,
                    "status": status,
                    "message": message,
                })
            })
            .collect();
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// Jobs

#[derive(sqlx::FromRow)]
struct JobRow {
    job_id: i32,
    proc_name: String,
    table_name: String,
    interval_s: f64,
    scheduled: bool,
    job_status: Option<String>,
    last_run_status: Option<String>,
    last_run_started_at: Option<DateTime<Utc>>,
    last_successful_finish: Option<DateTime<Utc>>,
    next_start: Option<DateTime<Utc>>,
    total_runs: i64,
    total_failures: i64,
    last_error: Option<String>,
}

#[derive(Serialize)]
struct Job {
    id: i32,
    /// compression, retention oder refresh
    kind: &'static str,
    table: String,
    interval_seconds: f64,
    scheduled: bool,
    job_status: Option<String>,
    last_run_status: Option<String>,
    last_run_started_at: Option<DateTime<Utc>>,
    last_success_at: Option<DateTime<Utc>>,
    next_start: Option<DateTime<Utc>>,
    total_runs: i64,
    total_failures: i64,
    status: Level,
    message: String,
}

fn job_kind(proc_name: &str) -> &'static str {
    match proc_name {
        "policy_compression" => "compression",
        "policy_retention" => "retention",
        _ => "refresh",
    }
}

fn judge_job(r: &JobRow, now: DateTime<Utc>) -> (Level, String) {
    if !r.scheduled {
        return (Level::Warning, "Deaktiviert".into());
    }
    if r.last_run_status.as_deref() == Some("Failed") {
        let msg = match r.last_error.as_deref().map(str::trim) {
            Some(e) if !e.is_empty() => format!("Letzter Lauf fehlgeschlagen: {e}"),
            _ => "Letzter Lauf fehlgeschlagen".into(),
        };
        return (Level::Down, msg);
    }
    let Some(ok) = r.last_successful_finish else {
        return if r.total_runs == 0 {
            (Level::Unknown, "Noch nie gelaufen".into())
        } else {
            (Level::Down, "Noch nie erfolgreich gelaufen".into())
        };
    };
    let age = (now - ok).num_seconds() as f64;
    if age > 2.0 * r.interval_s + GRACE_SECS {
        return (Level::Down, "Seit mehr als zwei Intervallen kein erfolgreicher Lauf".into());
    }
    (Level::Up, "OK".into())
}

// ---------------------------------------------------------------------------------------------
// Wirkung: Chunks, Kompression, Aggregate

#[derive(sqlx::FromRow)]
struct ChunkRow {
    proc_name: String,
    table_name: String,
    after_s: Option<f64>,
    chunks: i64,
    compressed: i64,
    oldest: Option<DateTime<Utc>>,
    overdue: i64,
}

#[derive(sqlx::FromRow)]
struct SizeRow {
    table_name: String,
    before_bytes: Option<i64>,
    after_bytes: Option<i64>,
}

#[derive(Serialize)]
struct Compression {
    table: String,
    compress_after_seconds: Option<f64>,
    chunks: i64,
    compressed: i64,
    overdue: i64,
    before_bytes: Option<i64>,
    after_bytes: Option<i64>,
    status: Level,
    message: String,
}

#[derive(Serialize)]
struct Retention {
    table: String,
    drop_after_seconds: Option<f64>,
    chunks: i64,
    oldest: Option<DateTime<Utc>>,
    overdue: i64,
    status: Level,
    message: String,
}

#[derive(sqlx::FromRow)]
struct AggRow {
    view_name: String,
    source_schema: String,
    source_table: String,
    watermark: Option<DateTime<Utc>>,
    end_offset_s: Option<f64>,
    interval_s: Option<f64>,
}

#[derive(Serialize)]
struct Aggregate {
    view: String,
    source: String,
    watermark: Option<DateTime<Utc>>,
    source_newest: Option<DateTime<Utc>>,
    /// Rückstand des Aggregats gegenüber dem neuesten Messwert (nicht gegenüber jetzt:
    /// sind alle Sensoren pausiert, kommen keine Messwerte und das Aggregat ist trotzdem aktuell)
    lag_seconds: Option<f64>,
    status: Level,
    message: String,
}

fn judge_aggregate(r: &AggRow, newest: Option<DateTime<Utc>>) -> (Option<f64>, Level, String) {
    let Some(newest) = newest else {
        return (None, Level::Unknown, "Keine Messwerte vorhanden".into());
    };
    let Some(interval) = r.interval_s else {
        return (None, Level::Warning, "Kein Refresh-Job eingerichtet".into());
    };
    let Some(wm) = r.watermark else {
        return (None, Level::Warning, "Noch nichts aggregiert".into());
    };
    let lag = ((newest - wm).num_seconds() as f64).max(0.0);
    if lag > r.end_offset_s.unwrap_or(0.0) + 2.0 * interval + GRACE_SECS {
        (Some(lag), Level::Down, "Hinkt den Messwerten hinterher".into())
    } else {
        (Some(lag), Level::Up, "OK".into())
    }
}

/// Bezeichner für dynamisches SQL (Namen stammen aus dem TimescaleDB-Katalog)
fn ident(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

async fn maintenance(pool: &PgPool) -> Result<Value, sqlx::Error> {
    let now = Utc::now();

    let job_rows: Vec<JobRow> = sqlx::query_as(
        "SELECT j.job_id, j.proc_name, coalesce(j.hypertable_name::text, '') AS table_name,
                extract(epoch FROM j.schedule_interval)::float8 AS interval_s, j.scheduled,
                s.job_status::text, s.last_run_status::text, s.last_run_started_at, s.last_successful_finish, s.next_start,
                coalesce(s.total_runs, 0)::int8 AS total_runs, coalesce(s.total_failures, 0)::int8 AS total_failures,
                (SELECT e.err_message FROM timescaledb_information.job_errors e
                  WHERE e.job_id = j.job_id ORDER BY e.start_time DESC LIMIT 1) AS last_error
           FROM timescaledb_information.jobs j
           LEFT JOIN timescaledb_information.job_stats s USING (job_id)
          WHERE j.proc_name IN ('policy_compression', 'policy_retention', 'policy_refresh_continuous_aggregate')
          ORDER BY j.proc_name, j.hypertable_name",
    )
    .fetch_all(pool)
    .await?;
    let jobs: Vec<Job> = job_rows
        .iter()
        .map(|r| {
            let (status, message) = judge_job(r, now);
            Job {
                id: r.job_id,
                kind: job_kind(&r.proc_name),
                table: r.table_name.clone(),
                interval_seconds: r.interval_s,
                scheduled: r.scheduled,
                job_status: r.job_status.clone(),
                last_run_status: r.last_run_status.clone(),
                last_run_started_at: r.last_run_started_at,
                last_success_at: r.last_successful_finish,
                next_start: r.next_start,
                total_runs: r.total_runs,
                total_failures: r.total_failures,
                status,
                message,
            }
        })
        .collect();

    // Überfällig: Chunk ist älter als Frist + ein Job-Intervall + Puffer und trotzdem noch
    // unkomprimiert bzw. vorhanden. Aggregate liegen in eigenen (materialisierten) Hypertables.
    let chunk_rows: Vec<ChunkRow> = sqlx::query_as(
        "WITH j AS (
           SELECT j.proc_name, j.hypertable_name, j.schedule_interval,
                  (j.config->>CASE WHEN j.proc_name = 'policy_compression' THEN 'compress_after' ELSE 'drop_after' END)::interval AS after,
                  coalesce(ca.materialization_hypertable_schema, j.hypertable_schema) AS hs,
                  coalesce(ca.materialization_hypertable_name, j.hypertable_name) AS hn
             FROM timescaledb_information.jobs j
             LEFT JOIN timescaledb_information.continuous_aggregates ca
               ON ca.view_schema = j.hypertable_schema AND ca.view_name = j.hypertable_name
            WHERE j.proc_name IN ('policy_compression', 'policy_retention'))
         SELECT j.proc_name::text, j.hypertable_name::text AS table_name,
                extract(epoch FROM j.after)::float8 AS after_s,
                count(c.chunk_name)::int8 AS chunks,
                count(*) FILTER (WHERE c.is_compressed)::int8 AS compressed,
                min(c.range_start) AS oldest,
                count(*) FILTER (WHERE c.range_end < now() - j.after - j.schedule_interval - interval '15 minutes'
                                   AND (j.proc_name = 'policy_retention' OR NOT c.is_compressed))::int8 AS overdue
           FROM j
           LEFT JOIN timescaledb_information.chunks c ON c.hypertable_schema = j.hs AND c.hypertable_name = j.hn
          GROUP BY j.proc_name, j.hypertable_name, j.after, j.schedule_interval
          ORDER BY 1, 2",
    )
    .fetch_all(pool)
    .await?;

    let sizes: Vec<SizeRow> = sqlx::query_as(
        "SELECT h.hypertable_name::text AS table_name,
                s.before_compression_total_bytes AS before_bytes, s.after_compression_total_bytes AS after_bytes
           FROM timescaledb_information.hypertables h,
                LATERAL hypertable_compression_stats(format('%I.%I', h.hypertable_schema, h.hypertable_name)::regclass) s
          WHERE h.compression_enabled",
    )
    .fetch_all(pool)
    .await?;

    let mut compression = Vec::new();
    let mut retention = Vec::new();
    for r in chunk_rows {
        if r.proc_name == "policy_compression" {
            let size = sizes.iter().find(|s| s.table_name == r.table_name);
            let (status, message) = if r.overdue > 0 {
                (Level::Down, format!("{} Chunks hätten schon komprimiert sein sollen", r.overdue))
            } else {
                (Level::Up, "OK".into())
            };
            compression.push(Compression {
                table: r.table_name,
                compress_after_seconds: r.after_s,
                chunks: r.chunks,
                compressed: r.compressed,
                overdue: r.overdue,
                before_bytes: size.and_then(|s| s.before_bytes),
                after_bytes: size.and_then(|s| s.after_bytes),
                status,
                message,
            });
        } else {
            let (status, message) = if r.overdue > 0 {
                (Level::Down, format!("{} Chunks hätten schon gelöscht sein sollen", r.overdue))
            } else {
                (Level::Up, "OK".into())
            };
            retention.push(Retention {
                table: r.table_name,
                drop_after_seconds: r.after_s,
                chunks: r.chunks,
                oldest: r.oldest,
                overdue: r.overdue,
                status,
                message,
            });
        }
    }

    // Stand der Aggregate («Watermark»: bis wohin materialisiert ist). Leer = -infinity → NULL.
    let agg_rows: Vec<AggRow> = sqlx::query_as(
        "SELECT a.view_name, a.source_schema, a.source_table,
                CASE WHEN isfinite(a.wm) THEN a.wm END AS watermark, a.end_offset_s, a.interval_s
           FROM (
             SELECT ca.view_name::text, ca.hypertable_schema::text AS source_schema, ca.hypertable_name::text AS source_table,
                    _timescaledb_functions.to_timestamp(_timescaledb_functions.cagg_watermark(h.id)) AS wm,
                    extract(epoch FROM (j.config->>'end_offset')::interval)::float8 AS end_offset_s,
                    extract(epoch FROM j.schedule_interval)::float8 AS interval_s
               FROM timescaledb_information.continuous_aggregates ca
               JOIN _timescaledb_catalog.hypertable h
                 ON h.schema_name = ca.materialization_hypertable_schema AND h.table_name = ca.materialization_hypertable_name
               LEFT JOIN timescaledb_information.jobs j
                 ON j.proc_name = 'policy_refresh_continuous_aggregate'
                AND j.hypertable_schema = ca.view_schema AND j.hypertable_name = ca.view_name
           ) a
          ORDER BY a.view_name",
    )
    .fetch_all(pool)
    .await?;

    // Neuester Messwert je Quelltabelle (Zeitspalte aus dem Katalog)
    let mut newest: HashMap<(String, String), Option<DateTime<Utc>>> = HashMap::new();
    for r in &agg_rows {
        let key = (r.source_schema.clone(), r.source_table.clone());
        if newest.contains_key(&key) {
            continue;
        }
        let col: String = sqlx::query_scalar(
            "SELECT column_name::text FROM timescaledb_information.dimensions
              WHERE hypertable_schema = $1 AND hypertable_name = $2 ORDER BY dimension_number LIMIT 1",
        )
        .bind(&key.0)
        .bind(&key.1)
        .fetch_one(pool)
        .await?;
        let max: Option<DateTime<Utc>> =
            sqlx::query_scalar(&format!("SELECT max({}) FROM {}.{}", ident(&col), ident(&key.0), ident(&key.1)))
                .fetch_one(pool)
                .await?;
        newest.insert(key, max);
    }

    let aggregates: Vec<Aggregate> = agg_rows
        .iter()
        .map(|r| {
            let src = newest.get(&(r.source_schema.clone(), r.source_table.clone())).copied().flatten();
            let (lag, status, message) = judge_aggregate(r, src);
            Aggregate {
                view: r.view_name.clone(),
                source: r.source_table.clone(),
                watermark: r.watermark,
                source_newest: src,
                lag_seconds: lag,
                status,
                message,
            }
        })
        .collect();

    let worst = jobs
        .iter()
        .map(|j| j.status)
        .chain(compression.iter().map(|c| c.status))
        .chain(retention.iter().map(|r| r.status))
        .chain(aggregates.iter().map(|a| a.status))
        .max()
        .unwrap_or(Level::Unknown);

    Ok(json!({
        "status": worst,
        "jobs": jobs,
        "compression": compression,
        "retention": retention,
        "aggregates": aggregates,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(interval_s: f64, ok_ago_s: Option<i64>, last: Option<&str>, scheduled: bool, runs: i64) -> (JobRow, DateTime<Utc>) {
        let now = Utc::now();
        let row = JobRow {
            job_id: 1,
            proc_name: "policy_compression".into(),
            table_name: "measurements".into(),
            interval_s,
            scheduled,
            job_status: None,
            last_run_status: last.map(Into::into),
            last_run_started_at: None,
            last_successful_finish: ok_ago_s.map(|s| now - chrono::Duration::seconds(s)),
            next_start: None,
            total_runs: runs,
            total_failures: 0,
            last_error: Some("disk full".into()),
        };
        (row, now)
    }

    fn target(enabled: bool, ok: Option<i64>, fail: Option<i64>, failed_24h: i64) -> TargetRow {
        let now = Utc::now();
        TargetRow {
            id: 1,
            name: "Slack".into(),
            enabled,
            sent_24h: 10,
            failed_24h,
            last_success: ok.map(|s| now - chrono::Duration::seconds(s)),
            last_failure: fail.map(|s| now - chrono::Duration::seconds(s)),
            last_error: Some("HTTP 500".into()),
        }
    }

    #[test]
    fn webhook_bewertung() {
        assert!(judge_target(&target(true, Some(60), None, 0)).0 == Level::Up);
        // Fehler nach dem letzten Erfolg: Alarme kommen gerade nicht an
        assert_eq!(judge_target(&target(true, Some(600), Some(60), 1)).1, "Letzter Versand fehlgeschlagen: HTTP 500");
        assert!(judge_target(&target(true, None, Some(60), 1)).0 == Level::Down);
        // Fehler, danach wieder erfolgreich
        assert!(judge_target(&target(true, Some(60), Some(600), 2)).0 == Level::Warning);
        assert!(judge_target(&target(false, None, Some(60), 1)).0 == Level::Unknown);
    }

    #[test]
    fn offene_dateien() {
        let cpu = |open, limit| crate::sysmon::CpuSample { open_files: Some(open), open_files_limit: Some(limit), ..Default::default() };
        // Docker: hohes Limit
        assert_eq!(process(&cpu(80, 1_048_576), 500, 20)["status"], "up");
        // Viele Linux-Systeme: 1024 reicht für 500 parallele Prüfungen, nicht aber für 1000
        assert_eq!(process(&cpu(80, 1024), 500, 20)["status"], "up");
        assert_eq!(process(&cpu(80, 1024), 1000, 20)["status"], "warning");
        assert_eq!(process(&cpu(950, 1024), 500, 20)["status"], "down");
        assert_eq!(process(&crate::sysmon::CpuSample::default(), 500, 20)["status"], "unknown");
    }

    #[tokio::test]
    async fn zwischenspeicher() {
        use std::sync::atomic::AtomicU32;
        let calls = AtomicU32::new(0);
        let load = || async { Ok(json!({ "n": calls.fetch_add(1, Ordering::Relaxed) + 1 })) };
        let slot = Slot::default();
        // Innerhalb der Gültigkeit: einmal laden, danach derselbe Wert samt Zeitstempel
        let a = slot.get(Duration::from_secs(60), load).await.unwrap();
        let b = slot.get(Duration::from_secs(60), load).await.unwrap();
        assert_eq!((a["n"].as_u64(), calls.load(Ordering::Relaxed)), (Some(1), 1));
        assert!(a["sampled_at"].is_string() && a == b);
        // Abgelaufen: neu laden
        assert_eq!(slot.get(Duration::ZERO, load).await.unwrap()["n"], 2);
        // Fehler werden nicht gespeichert, der alte Wert bleibt für spätere Aufrufe
        assert!(slot.get(Duration::ZERO, || async { Err(sqlx::Error::PoolClosed) }).await.is_err());
        assert_eq!(slot.get(Duration::from_secs(60), load).await.unwrap()["n"], 2);
    }

    #[test]
    fn festplatte() {
        // Dieselben Schwellen wie die Standard-Limits des Sensors `system`
        assert!(disk_level(50.0).0 == Level::Up);
        assert!(disk_level(15.0).0 == Level::Up);
        assert!(disk_level(14.9).0 == Level::Warning);
        assert!(disk_level(4.9).0 == Level::Down);
        assert_eq!(disk_level(10.0).1, "Weniger als 15 % frei");
    }

    #[test]
    fn job_bewertung() {
        let (r, now) = job(3600.0, Some(1800), Some("Success"), true, 5);
        assert!(judge_job(&r, now).0 == Level::Up);
        // Zwei Intervalle + Puffer ohne Erfolg: hängt, obwohl der Status «Success» sagt
        let (r, now) = job(3600.0, Some(3 * 3600), Some("Success"), true, 5);
        assert!(judge_job(&r, now).0 == Level::Down);
        let (r, now) = job(3600.0, Some(60), Some("Failed"), true, 5);
        assert_eq!(judge_job(&r, now).1, "Letzter Lauf fehlgeschlagen: disk full");
        let (r, now) = job(3600.0, Some(60), Some("Success"), false, 5);
        assert!(judge_job(&r, now).0 == Level::Warning);
        let (r, now) = job(3600.0, None, None, true, 0);
        assert!(judge_job(&r, now).0 == Level::Unknown);
    }

    #[test]
    fn aggregat_rueckstand_relativ_zum_neuesten_messwert() {
        let t = Utc::now() - chrono::Duration::days(2);
        let r = AggRow {
            view_name: "measurements_5m".into(),
            source_schema: "public".into(),
            source_table: "measurements".into(),
            watermark: Some(t - chrono::Duration::minutes(5)),
            end_offset_s: Some(300.0),
            interval_s: Some(300.0),
        };
        // Seit zwei Tagen keine Messwerte (alles pausiert): Aggregat ist trotzdem aktuell
        assert!(judge_aggregate(&r, Some(t)).1 == Level::Up);
        assert!(judge_aggregate(&r, Some(t + chrono::Duration::hours(2))).1 == Level::Down);
        assert!(judge_aggregate(&r, None).1 == Level::Unknown);
    }
}
