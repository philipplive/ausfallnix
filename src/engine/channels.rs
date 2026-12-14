//! Kanäle anlegen: die festen eines Sensortyps und neue aus einem Messwert.

use super::*;

impl Engine {
    /// Feste Kanäle aller Sensoren anlegen, die noch fehlen (neue, pausierte, nie gemessene Sensoren).
    /// Ein einziges INSERT; bestehende Kanäle und ihre Limits bleiben unverändert.
    pub(super) async fn ensure_declared_channels(&self) -> sqlx::Result<()> {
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

    pub(super) async fn ensure_channel(&self, sensor_id: i64, spec: &ChannelSpec) -> sqlx::Result<ChannelDef> {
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
}
