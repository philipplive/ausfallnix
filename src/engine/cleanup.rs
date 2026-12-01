//! Entfernt Zeitreihen gelöschter Sensoren und Kanäle.
//!
//! Die Hypertables haben keinen Fremdschlüssel auf `sensors`/`channels`. Beim Löschen merkt sich ein
//! DB-Trigger die IDs in `deleted_objects`; dieser Job löscht danach Messwerte, Aggregate,
//! Einzelergebnisse und Statuswechsel im Hintergrund (in komprimierten Chunks kann das dauern).

use std::sync::Arc;
use std::time::Duration;

use super::Engine;

const FIRST_RUN_AFTER: Duration = Duration::from_secs(120);
const RUN_EVERY: Duration = Duration::from_secs(600);
const BATCH: i64 = 500;
/// Continuous Aggregates über measurements; ihre Materialisierung wird direkt bereinigt
const AGGREGATES: [&str; 2] = ["measurements_5m", "measurements_1h"];

impl Engine {
    pub(super) async fn cleanup_loop(self: Arc<Self>) {
        let mut wait = FIRST_RUN_AFTER;
        loop {
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = self.shutdown.cancelled() => return,
            }
            wait = RUN_EVERY;
            match self.cleanup_deleted().await {
                Ok(0) => {}
                Ok(n) => tracing::info!(objects = n, "removed time series of deleted sensors/channels"),
                Err(e) => tracing::warn!(error = %e, "cleaning up time series of deleted objects failed, will retry"),
            }
        }
    }

    /// Arbeitet die Liste gelöschter Objekte ab. Gibt die Anzahl bereinigter Objekte zurück.
    async fn cleanup_deleted(&self) -> anyhow::Result<usize> {
        let aggregates = self.aggregate_tables().await;
        let mut total = 0;
        loop {
            if self.shutdown.is_cancelled() {
                return Ok(total);
            }
            let rows: Vec<(String, i64)> =
                sqlx::query_as("SELECT kind, id FROM deleted_objects ORDER BY deleted_at, kind, id LIMIT $1")
                    .bind(BATCH)
                    .fetch_all(&self.pool)
                    .await?;
            if rows.is_empty() {
                return Ok(total);
            }
            let channels: Vec<i64> = rows.iter().filter(|(k, _)| k == "channel").map(|(_, id)| *id).collect();
            let sensors: Vec<i64> = rows.iter().filter(|(k, _)| k == "sensor").map(|(_, id)| *id).collect();

            if !channels.is_empty() {
                sqlx::query("DELETE FROM measurements WHERE channel_id = ANY($1)")
                    .bind(&channels)
                    .execute(&self.pool)
                    .await?;
                // Erst nach den Rohdaten: ein Refresh rechnet die Buckets sonst wieder aus den Rohdaten nach
                for table in &aggregates {
                    let r = sqlx::query(&format!("DELETE FROM {table} WHERE channel_id = ANY($1)"))
                        .bind(&channels)
                        .execute(&self.pool)
                        .await;
                    if let Err(e) = r {
                        // Nicht blockieren: Aggregate laufen ohnehin über ihre Retention aus
                        tracing::warn!(error = %e, table, "removing aggregates of deleted channels failed");
                    }
                }
            }
            if !sensors.is_empty() {
                for table in ["sensor_results", "state_changes"] {
                    sqlx::query(&format!("DELETE FROM {table} WHERE sensor_id = ANY($1)"))
                        .bind(&sensors)
                        .execute(&self.pool)
                        .await?;
                }
            }

            let kinds: Vec<&str> = rows.iter().map(|(k, _)| k.as_str()).collect();
            let ids: Vec<i64> = rows.iter().map(|(_, id)| *id).collect();
            sqlx::query("DELETE FROM deleted_objects WHERE (kind, id) IN (SELECT * FROM unnest($1::text[], $2::bigint[]))")
                .bind(&kinds)
                .bind(&ids)
                .execute(&self.pool)
                .await?;
            total += rows.len();
            if (rows.len() as i64) < BATCH {
                return Ok(total);
            }
        }
    }

    /// Namen der Materialisierungs-Hypertables der Continuous Aggregates (Views selbst sind nicht löschbar).
    async fn aggregate_tables(&self) -> Vec<String> {
        let r: Result<Vec<String>, _> = sqlx::query_scalar(
            "SELECT format('%I.%I', materialization_hypertable_schema, materialization_hypertable_name)
             FROM timescaledb_information.continuous_aggregates
             WHERE view_name = ANY($1)",
        )
        .bind(AGGREGATES)
        .fetch_all(&self.pool)
        .await;
        r.unwrap_or_else(|e| {
            tracing::warn!(error = %e, "looking up continuous aggregates failed");
            Vec::new()
        })
    }
}
