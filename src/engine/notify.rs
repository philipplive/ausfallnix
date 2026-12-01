//! Versand von Benachrichtigungen bei Statuswechseln.
//!
//! Ablauf: Statuswechsel -> `dispatch_notifications` -> geordnete Queue im Speicher -> `enqueue_loop`
//! schreibt in die Tabelle `notification_outbox` -> `outbox_loop` stellt zu.
//!
//! - Verzögerungen und Wiederholungen nach fehlgeschlagener Zustellung stehen in der Outbox und überstehen
//!   damit einen Neustart. Ist die DB nicht erreichbar, bleiben Meldungen in der Queue und werden wiederholt.
//! - Für welche (Trigger, Sensor) eine Problem-Meldung verschickt wurde, steht in `notification_sent`.
//!   Ob eine Entwarnung rausgeht, entscheidet sich erst bei ihrer Zustellung anhand dieser Tabelle. Da pro
//!   (Trigger, Sensor) strikt der Reihe nach zugestellt wird, ist die zugehörige Problem-Meldung dann schon
//!   verarbeitet: verschickt (Entwarnung folgt) oder verworfen (keine Entwarnung).

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::Engine;
use super::topology::{SensorDef, Target};
use crate::models::Status;

/// Zustellversuche pro Meldung (Abstände 30 s, 1, 2, 4, 8 min, ... höchstens 30 min)
const MAX_ATTEMPTS: i32 = 8;
const RETRY_BASE: Duration = Duration::from_secs(30);
const RETRY_MAX: Duration = Duration::from_secs(1800);
/// Gleichzeitige Zustellungen (ein hängendes Ziel soll die anderen nicht aufhalten)
const PARALLEL: usize = 16;
const BATCH: i64 = 200;
/// Spätestens so oft in die Warteschlange schauen (falls ein Wecksignal verloren ging)
const POLL_MAX: Duration = Duration::from_secs(60);

#[derive(sqlx::FromRow)]
struct OutboxRow {
    id: i64,
    trigger_id: i64,
    sensor_id: i64,
    event: String,
    expect_status: Option<String>,
    expect_since: Option<DateTime<Utc>>,
    payload: Value,
    attempts: i32,
    active: bool,
    target_id: i64,
    target_name: String,
    target_kind: String,
    target_config: Value,
}

/// Neuer Eintrag für die Warteschlange
pub(super) struct Pending {
    trigger_id: i64,
    sensor_id: i64,
    event: &'static str,
    due: DateTime<Utc>,
    expect: Option<(Status, DateTime<Utc>)>,
    payload: Value,
}

/// Vergleich mit Mikrosekunden-Genauigkeit (so speichert PostgreSQL Zeitstempel)
fn same_instant(a: DateTime<Utc>, b: DateTime<Utc>) -> bool {
    a.timestamp_micros() == b.timestamp_micros()
}

fn retry_delay(attempts: i32) -> Duration {
    let factor = 1u32 << (attempts.clamp(1, 16) - 1) as u32;
    (RETRY_BASE * factor).min(RETRY_MAX)
}

impl Engine {
    pub(super) fn dispatch_notifications(
        self: &Arc<Self>,
        def: &Arc<SensorDef>,
        old: Status,
        new: Status,
        message: &str,
        since: DateTime<Utc>,
    ) {
        if matches!(new, Status::Paused | Status::Unknown | Status::DownAck) {
            return;
        }
        let topo = self.topology();
        let mut seen = HashSet::new();
        for key in &def.path {
            for t in topo.triggers.get(key).into_iter().flatten() {
                if !seen.insert(t.id) {
                    continue;
                }
                let pending = if t.statuses.contains(&new) {
                    let delay = chrono::Duration::from_std(t.delay).unwrap_or_default();
                    Pending {
                        trigger_id: t.id,
                        sensor_id: def.id,
                        event: "status_change",
                        due: since + delay,
                        // Mit Verzögerung nur senden, wenn sich der Status bis dahin nicht geändert hat
                        expect: (!t.delay.is_zero()).then_some((new, since)),
                        payload: event_payload("status_change", def, old, new, message, since),
                    }
                } else if new == Status::Up && t.notify_recovery && old != Status::Unknown {
                    // Ob wirklich eine Problem-Meldung offen ist, prüft die Zustellung (notification_sent)
                    Pending {
                        trigger_id: t.id,
                        sensor_id: def.id,
                        event: "recovery",
                        due: since,
                        expect: None,
                        payload: event_payload("recovery", def, old, new, message, since),
                    }
                } else {
                    continue;
                };
                // Scheitert nur beim Herunterfahren (Empfänger beendet)
                let _ = self.notify_tx.send(pending);
            }
        }
    }

    /// Schreibt Meldungen in ihrer Reihenfolge in die Outbox. Bei DB-Problemen wird unbegrenzt wiederholt
    /// (wie beim Writer): ein Alarm darf nicht verloren gehen, nur weil die DB gerade neu startet.
    pub(super) async fn enqueue_loop(self: Arc<Self>, mut rx: mpsc::UnboundedReceiver<Pending>) {
        loop {
            let p = tokio::select! {
                p = rx.recv() => match p {
                    Some(p) => p,
                    None => return,
                },
                _ = self.shutdown.cancelled() => return,
            };
            let mut wait = Duration::from_secs(1);
            while let Err(e) = self.try_enqueue(&p).await {
                tracing::warn!(error = %e, trigger = p.trigger_id, sensor = p.sensor_id, "queueing notification failed, retrying");
                tokio::select! {
                    _ = tokio::time::sleep(wait) => {}
                    _ = self.shutdown.cancelled() => return,
                }
                wait = (wait * 2).min(Duration::from_secs(30));
            }
            self.outbox_wake.notify_one();
        }
    }

    async fn try_enqueue(&self, p: &Pending) -> sqlx::Result<()> {
        // Trigger oder Sensor inzwischen gelöscht: nichts einreihen (statt FK-Fehler)
        sqlx::query(
            "INSERT INTO notification_outbox (due_at, trigger_id, sensor_id, event, expect_status, expect_since, payload)
             SELECT $1, $2, $3, $4, $5::object_status, $6, $7
             WHERE EXISTS (SELECT 1 FROM notification_triggers WHERE id = $2)
               AND EXISTS (SELECT 1 FROM sensors WHERE id = $3)",
        )
        .bind(p.due)
        .bind(p.trigger_id)
        .bind(p.sensor_id)
        .bind(p.event)
        .bind(p.expect.map(|(s, _)| s.as_str()))
        .bind(p.expect.map(|(_, t)| t))
        .bind(&p.payload)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Stellt fällige Meldungen aus der Warteschlange zu.
    pub(super) async fn outbox_loop(self: Arc<Self>) {
        loop {
            let wait = match self.process_outbox().await {
                Ok(w) => w,
                Err(e) => {
                    tracing::error!(error = %e, "processing notification queue failed");
                    Duration::from_secs(10)
                }
            };
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = self.outbox_wake.notified() => {}
                _ = self.shutdown.cancelled() => return,
            }
        }
    }

    /// Bearbeitet einen Schub fälliger Meldungen und liefert die Wartezeit bis zur nächsten.
    async fn process_outbox(self: &Arc<Self>) -> anyhow::Result<Duration> {
        loop {
            // Pro (Trigger, Sensor) strikt der Reihe nach: eine Recovery-Meldung geht nie vor der
            // zugehörigen Problem-Meldung raus, auch wenn diese noch wiederholt wird.
            let rows: Vec<OutboxRow> = sqlx::query_as(
                "SELECT o.id, o.trigger_id, o.sensor_id, o.event, o.expect_status::text AS expect_status,
                        o.expect_since, o.payload, o.attempts, (tr.enabled AND t.enabled) AS active,
                        t.id AS target_id, t.name AS target_name, t.kind AS target_kind, t.config AS target_config
                 FROM notification_outbox o
                 JOIN notification_triggers tr ON tr.id = o.trigger_id
                 JOIN notification_targets t ON t.id = tr.target_id
                 WHERE o.due_at <= now()
                   AND NOT EXISTS (SELECT 1 FROM notification_outbox p
                                   WHERE p.trigger_id = o.trigger_id AND p.sensor_id = o.sensor_id AND p.id < o.id)
                 ORDER BY o.due_at, o.id
                 LIMIT $1",
            )
            .bind(BATCH)
            .fetch_all(&self.pool)
            .await?;
            let n = rows.len();
            futures_util::stream::iter(rows)
                .for_each_concurrent(PARALLEL, |row| {
                    let engine = Arc::clone(self);
                    async move {
                        let id = row.id;
                        if let Err(e) = engine.deliver_queued(row).await {
                            tracing::error!(error = %e, outbox_id = id, "notification queue entry failed");
                        }
                    }
                })
                .await;
            if (n as i64) < BATCH || self.shutdown.is_cancelled() {
                break;
            }
        }

        let next: Option<f64> = sqlx::query_scalar(
            "SELECT extract(epoch FROM min(o.due_at) - now())::float8 FROM notification_outbox o
             WHERE NOT EXISTS (SELECT 1 FROM notification_outbox p
                               WHERE p.trigger_id = o.trigger_id AND p.sensor_id = o.sensor_id AND p.id < o.id)",
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(match next {
            Some(secs) => Duration::from_secs_f64(secs.clamp(0.2, POLL_MAX.as_secs_f64())),
            None => POLL_MAX,
        })
    }

    async fn deliver_queued(&self, row: OutboxRow) -> sqlx::Result<()> {
        let delete = |id: i64| sqlx::query("DELETE FROM notification_outbox WHERE id = $1").bind(id).execute(&self.pool);
        // Offene Problem-Meldung dieses (Trigger, Sensor) abschliessen
        let clear_sent = || {
            sqlx::query("DELETE FROM notification_sent WHERE trigger_id = $1 AND sensor_id = $2")
                .bind(row.trigger_id)
                .bind(row.sensor_id)
                .execute(&self.pool)
        };
        let recovery = row.event == "recovery";

        // Trigger oder Ziel deaktiviert: verwerfen
        if !row.active {
            delete(row.id).await?;
            return Ok(());
        }
        if recovery {
            // Entwarnung nur, wenn eine Problem-Meldung verschickt wurde. Die Zeile bleibt bis zum Abschluss
            // stehen, damit ein Neustart zwischen zwei Zustellversuchen die Entwarnung nicht verliert.
            let open: bool =
                sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM notification_sent WHERE trigger_id = $1 AND sensor_id = $2)")
                    .bind(row.trigger_id)
                    .bind(row.sensor_id)
                    .fetch_one(&self.pool)
                    .await?;
            if !open {
                delete(row.id).await?;
                return Ok(());
            }
        } else if row.attempts == 0 {
            // Verzögerte Meldung: nur senden, wenn der Sensor noch im selben Zustand ist
            if let (Some(st), Some(since)) = (row.expect_status.as_deref().and_then(Status::parse), row.expect_since) {
                let unchanged = self
                    .runtime
                    .lock()
                    .unwrap()
                    .get(&row.sensor_id)
                    .is_some_and(|r| r.status == st && same_instant(r.status_since, since));
                if !unchanged {
                    delete(row.id).await?;
                    return Ok(());
                }
            }
            sqlx::query(
                "INSERT INTO notification_sent (trigger_id, sensor_id) SELECT $1, $2
                 WHERE EXISTS (SELECT 1 FROM sensors WHERE id = $2)
                 ON CONFLICT (trigger_id, sensor_id) DO UPDATE SET time = now()",
            )
            .bind(row.trigger_id)
            .bind(row.sensor_id)
            .execute(&self.pool)
            .await?;
        }

        let target = Target { id: row.target_id, name: row.target_name, kind: row.target_kind, config: row.target_config };
        let result = self.send_notification(Some(row.trigger_id), &target, Some(row.sensor_id), row.payload).await;
        let attempts = row.attempts + 1;
        match result {
            Ok(()) => {
                if recovery {
                    clear_sent().await?;
                }
                delete(row.id).await?;
            }
            Err(e) if attempts >= MAX_ATTEMPTS => {
                tracing::error!(target = %target.name, error = %e, attempts, "notification undeliverable, giving up");
                // Problem nie zugestellt: später auch keine Entwarnung. Entwarnung aufgegeben: Fall abschliessen.
                clear_sent().await?;
                delete(row.id).await?;
            }
            Err(e) => {
                let wait = chrono::Duration::from_std(retry_delay(attempts)).unwrap_or_default();
                // Ab dem ersten Versuch zählt der Zustand des Sensors nicht mehr: die Meldung wird zugestellt
                sqlx::query(
                    "UPDATE notification_outbox SET attempts = $2, last_error = $3, due_at = now() + $4,
                            expect_status = NULL, expect_since = NULL
                     WHERE id = $1",
                )
                .bind(row.id)
                .bind(attempts)
                .bind(&e)
                .bind(wait)
                .execute(&self.pool)
                .await?;
            }
        }
        Ok(())
    }

    pub async fn send_notification(
        &self,
        trigger_id: Option<i64>,
        target: &Target,
        sensor_id: Option<i64>,
        payload: Value,
    ) -> Result<(), String> {
        let result = self.deliver(target, &payload).await;
        if let Err(e) = &result {
            tracing::warn!(target = %target.name, error = %e, "notification failed");
        }
        let log = sqlx::query(
            "INSERT INTO notification_log (time, trigger_id, target_id, sensor_id, success, payload, error)
             VALUES (now(), $1, $2, $3, $4, $5, $6)",
        )
        .bind(trigger_id)
        .bind(target.id)
        .bind(sensor_id)
        .bind(result.is_ok())
        .bind(&payload)
        .bind(result.as_ref().err())
        .execute(&self.pool)
        .await;
        if let Err(e) = log {
            tracing::error!(error = %e, "writing notification log failed");
        }
        result
    }

    async fn deliver(&self, target: &Target, payload: &Value) -> Result<(), String> {
        let req = match target.kind.as_str() {
            "webhook" => {
                let url = target.config.get("url").and_then(Value::as_str).ok_or("webhook: url missing")?;
                let mut req = self.http.post(url).json(payload);
                if let Some(h) = target.config.get("headers").and_then(Value::as_object) {
                    for (k, v) in h {
                        if let Some(v) = v.as_str() {
                            req = req.header(k, v);
                        }
                    }
                }
                req
            }
            other => return Err(format!("unknown target kind '{other}'")),
        };
        // without_url: die URL ist bei vielen Webhooks selbst das Geheimnis und gehört nicht in Log und Protokoll
        let resp = req.send().await.map_err(|e| e.without_url().to_string())?;
        if !resp.status().is_success() {
            return Err(format!("HTTP {}", resp.status()));
        }
        Ok(())
    }
}

fn event_payload(event: &str, def: &SensorDef, old: Status, new: Status, message: &str, time: DateTime<Utc>) -> Value {
    let label = match event {
        "recovery" => "RECOVERED".to_string(),
        _ => new.as_str().to_uppercase(),
    };
    json!({
        "event": event,
        "text": format!("[{label}] {} / {}: {message}", def.device_name, def.name),
        "sensor": { "id": def.id, "name": def.name, "type": def.sensor_type },
        "device": { "id": def.device_id, "name": def.device_name, "host": def.host },
        "old_status": old,
        "new_status": new,
        "message": message,
        "time": time,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_delay_grows_and_caps() {
        assert_eq!(retry_delay(1), Duration::from_secs(30));
        assert_eq!(retry_delay(2), Duration::from_secs(60));
        assert_eq!(retry_delay(4), Duration::from_secs(240));
        assert_eq!(retry_delay(10), RETRY_MAX);
    }

    #[test]
    fn same_instant_ignores_nanoseconds() {
        let a = DateTime::from_timestamp(1_700_000_000, 123_456_789).unwrap();
        let b = DateTime::from_timestamp(1_700_000_000, 123_456_000).unwrap();
        assert!(same_instant(a, b));
        assert!(!same_instant(a, b + chrono::Duration::microseconds(1)));
    }
}
