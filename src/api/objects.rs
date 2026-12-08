//! Gruppen, Geräte, Sensoren, Kanäle, Pausen, Tags, Abhängigkeiten, Baum und Import.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Extension, Path, Query, State};
use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};

use super::{ApiError, ApiResult, AppState, Caller, audit, ensure_object, json_or_default};
use crate::engine::{LiveState, topology};
use crate::models::{ObjectKind, Patch, SettingsPatch, Status};
use crate::sensors::{self, Limits};

fn validate_settings(v: &Option<Value>) -> ApiResult<()> {
    if let Some(v) = v {
        SettingsPatch::validate(v).map_err(ApiError::bad)?;
    }
    Ok(())
}

/// Formulare schicken maskierte SNMP-Geheimnisse (`********`) unverändert zurück.
/// Diese werden durch den gespeicherten Wert derselben Ebene ersetzt, damit ein PATCH
/// (der das `snmp`-Objekt der Ebene komplett ersetzt) keine Passwörter verliert.
async fn restore_secrets(pool: &PgPool, kind: ObjectKind, id: i64, settings: &mut Option<Value>) -> ApiResult<()> {
    let Some(snmp) = settings.as_mut().and_then(|s| s.get_mut("snmp")).and_then(Value::as_object_mut) else {
        return Ok(());
    };
    let masked: Vec<String> = snmp
        .iter()
        .filter(|(_, v)| v.as_str() == Some(crate::models::SECRET_MASK))
        .map(|(k, _)| k.clone())
        .collect();
    if masked.is_empty() {
        return Ok(());
    }
    let current: Option<Value> = sqlx::query_scalar(&format!("SELECT settings->'snmp' FROM {} WHERE id = $1", kind.table()))
        .bind(id)
        .fetch_optional(pool)
        .await?
        .flatten();
    for k in masked {
        match current.as_ref().and_then(|c| c.get(&k)).filter(|v| v.is_string()) {
            Some(v) => {
                snmp.insert(k, v.clone());
            }
            None => return Err(ApiError::bad(format!("snmp.{k}: kein gespeicherter Wert vorhanden; bitte den echten Wert senden"))),
        }
    }
    Ok(())
}

/// Lehnt die Maske als Passwort ab (beim Anlegen gibt es keinen gespeicherten Wert).
fn reject_masked_config(config: &Value) -> ApiResult<()> {
    crate::models::unmask_config(&mut config.clone(), None).map_err(ApiError::bad)
}

fn non_empty(name: &str, field: &str) -> ApiResult<()> {
    if name.trim().is_empty() {
        return Err(ApiError::bad(format!("{field} darf nicht leer sein")));
    }
    Ok(())
}

async fn root_group(pool: &PgPool) -> ApiResult<i64> {
    Ok(sqlx::query_scalar("SELECT id FROM groups WHERE parent_id IS NULL").fetch_one(pool).await?)
}

/// Prüft, ob der effektive Abhängigkeitsgraph nach einer Änderung (in `conn`, uncommitted) zyklenfrei ist.
async fn check_cycles(conn: &mut PgConnection) -> ApiResult<()> {
    let topo = topology::load(conn).await?;
    if let Some(cycle) = topo.find_cycle() {
        return Err(ApiError::bad(format!("Zyklische Abhängigkeit zwischen den Sensoren {cycle:?}")));
    }
    Ok(())
}

// ---------------------------------------------------------------
// Gruppen
// ---------------------------------------------------------------

#[derive(Serialize, sqlx::FromRow)]
pub struct Group {
    id: i64,
    parent_id: Option<i64>,
    name: String,
    #[serde(serialize_with = "crate::models::serialize_masked")]
    settings: Value,
    paused: bool,
    paused_until: Option<DateTime<Utc>>,
    pause_reason: Option<String>,
    position: i32,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

const GROUP_COLS: &str = "id, parent_id, name, settings, paused, paused_until, pause_reason, position, created_at, updated_at";

#[derive(Deserialize, Default)]
pub struct GroupFilter {
    parent_id: Option<i64>,
}

pub async fn list_groups(State(st): State<AppState>, Query(f): Query<GroupFilter>) -> ApiResult<Json<Vec<Group>>> {
    let rows = sqlx::query_as(&format!(
        "SELECT {GROUP_COLS} FROM groups WHERE ($1::bigint IS NULL OR parent_id = $1) ORDER BY parent_id NULLS FIRST, position, name"
    ))
    .bind(f.parent_id)
    .fetch_all(&st.pool)
    .await?;
    Ok(Json(rows))
}

pub async fn get_group(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Json<Group>> {
    let row = sqlx::query_as(&format!("SELECT {GROUP_COLS} FROM groups WHERE id = $1"))
        .bind(id)
        .fetch_optional(&st.pool)
        .await?
        .ok_or(ApiError::not_found("Gruppe"))?;
    Ok(Json(row))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateGroup {
    parent_id: Option<i64>,
    name: String,
    settings: Option<Value>,
    #[serde(default)]
    position: i32,
}

pub async fn create_group(
    State(st): State<AppState>,
    Extension(c): Extension<Caller>,
    Json(b): Json<CreateGroup>,
) -> ApiResult<(StatusCode, Json<Group>)> {
    non_empty(&b.name, "name")?;
    validate_settings(&b.settings)?;
    let parent = match b.parent_id {
        Some(p) => p,
        None => root_group(&st.pool).await?,
    };
    let row: Group = sqlx::query_as(&format!(
        "INSERT INTO groups (parent_id, name, settings, position) VALUES ($1, $2, jsonb_strip_nulls($3), $4) RETURNING {GROUP_COLS}"
    ))
    .bind(parent)
    .bind(&b.name)
    .bind(b.settings.unwrap_or(json!({})))
    .bind(b.position)
    .fetch_one(&st.pool)
    .await?;
    audit(&st.pool, &c, "create", "group", Some(row.id), json!({ "name": row.name, "parent_id": parent })).await;
    st.engine.request_reload();
    Ok((StatusCode::CREATED, Json(row)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateGroup {
    name: Option<String>,
    parent_id: Option<i64>,
    /// Wird in die bestehenden Settings gemergt; `null`-Werte entfernen einen Schlüssel.
    settings: Option<Value>,
    position: Option<i32>,
}

pub async fn update_group(
    State(st): State<AppState>,
    Extension(c): Extension<Caller>,
    Path(id): Path<i64>,
    Json(mut b): Json<UpdateGroup>,
) -> ApiResult<Json<Group>> {
    if let Some(n) = &b.name {
        non_empty(n, "name")?;
    }
    restore_secrets(&st.pool, ObjectKind::Group, id, &mut b.settings).await?;
    validate_settings(&b.settings)?;
    if let Some(p) = b.parent_id {
        let is_root: bool = sqlx::query_scalar("SELECT parent_id IS NULL FROM groups WHERE id = $1")
            .bind(id)
            .fetch_optional(&st.pool)
            .await?
            .ok_or(ApiError::not_found("Gruppe"))?;
        if is_root {
            return Err(ApiError::bad("Die Root-Gruppe kann nicht verschoben werden"));
        }
        // Neuer Parent darf nicht die Gruppe selbst oder ein Nachfahre sein
        let descendant: bool = sqlx::query_scalar(
            "WITH RECURSIVE d AS (SELECT id FROM groups WHERE id = $1
                                  UNION ALL SELECT g.id FROM groups g JOIN d ON g.parent_id = d.id)
             SELECT EXISTS (SELECT 1 FROM d WHERE id = $2)",
        )
        .bind(id)
        .bind(p)
        .fetch_one(&st.pool)
        .await?;
        if descendant {
            return Err(ApiError::bad("Eine Gruppe kann nicht in sich selbst oder eine ihrer Untergruppen verschoben werden"));
        }
    }
    let mut tx = st.pool.begin().await?;
    let row: Group = sqlx::query_as(&format!(
        "UPDATE groups SET
            name = coalesce($2, name),
            parent_id = coalesce($3, parent_id),
            settings = CASE WHEN $4::jsonb IS NULL THEN settings ELSE jsonb_strip_nulls(settings || $4::jsonb) END,
            position = coalesce($5, position),
            updated_at = now()
         WHERE id = $1 RETURNING {GROUP_COLS}"
    ))
    .bind(id)
    .bind(&b.name)
    .bind(b.parent_id)
    .bind(&b.settings)
    .bind(b.position)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(ApiError::not_found("Gruppe"))?;
    if b.parent_id.is_some() {
        // Verschieben ändert die geerbten Abhängigkeiten aller Sensoren darunter
        check_cycles(&mut tx).await?;
    }
    tx.commit().await?;
    audit(&st.pool, &c, "update", "group", Some(id), json!({ "name": b.name, "parent_id": b.parent_id, "settings": b.settings })).await;
    st.engine.request_reload();
    Ok(Json(row))
}

pub async fn delete_group(State(st): State<AppState>, Extension(c): Extension<Caller>, Path(id): Path<i64>) -> ApiResult<StatusCode> {
    let r = sqlx::query("DELETE FROM groups WHERE id = $1 AND parent_id IS NOT NULL")
        .bind(id)
        .execute(&st.pool)
        .await?;
    if r.rows_affected() == 0 {
        return Err(ApiError::bad("Gruppe nicht gefunden oder Root-Gruppe"));
    }
    audit(&st.pool, &c, "delete", "group", Some(id), Value::Null).await;
    st.engine.request_reload();
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------
// Geräte
// ---------------------------------------------------------------

#[derive(Serialize, sqlx::FromRow)]
pub struct Device {
    id: i64,
    group_id: i64,
    name: String,
    host: String,
    #[serde(serialize_with = "crate::models::serialize_masked")]
    settings: Value,
    master_sensor_id: Option<i64>,
    paused: bool,
    paused_until: Option<DateTime<Utc>>,
    pause_reason: Option<String>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

const DEVICE_COLS: &str =
    "id, group_id, name, host, settings, master_sensor_id, paused, paused_until, pause_reason, created_at, updated_at";

#[derive(Deserialize, Default)]
pub struct DeviceFilter {
    group_id: Option<i64>,
    q: Option<String>,
}

pub async fn list_devices(State(st): State<AppState>, Query(f): Query<DeviceFilter>) -> ApiResult<Json<Vec<Device>>> {
    let rows = sqlx::query_as(&format!(
        "SELECT {DEVICE_COLS} FROM devices
         WHERE ($1::bigint IS NULL OR group_id = $1)
           AND ($2::text IS NULL OR name ILIKE '%' || $2 || '%' OR host ILIKE '%' || $2 || '%')
         ORDER BY name, id"
    ))
    .bind(f.group_id)
    .bind(f.q)
    .fetch_all(&st.pool)
    .await?;
    Ok(Json(rows))
}

pub async fn get_device(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Json<Device>> {
    let row = sqlx::query_as(&format!("SELECT {DEVICE_COLS} FROM devices WHERE id = $1"))
        .bind(id)
        .fetch_optional(&st.pool)
        .await?
        .ok_or(ApiError::not_found("Gerät"))?;
    Ok(Json(row))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateDevice {
    group_id: i64,
    name: String,
    host: String,
    settings: Option<Value>,
}

pub async fn create_device(
    State(st): State<AppState>,
    Extension(c): Extension<Caller>,
    Json(b): Json<CreateDevice>,
) -> ApiResult<(StatusCode, Json<Device>)> {
    non_empty(&b.name, "name")?;
    non_empty(&b.host, "host")?;
    validate_settings(&b.settings)?;
    let row: Device = sqlx::query_as(&format!(
        "INSERT INTO devices (group_id, name, host, settings) VALUES ($1, $2, $3, jsonb_strip_nulls($4)) RETURNING {DEVICE_COLS}"
    ))
    .bind(b.group_id)
    .bind(&b.name)
    .bind(b.host.trim())
    .bind(b.settings.unwrap_or(json!({})))
    .fetch_one(&st.pool)
    .await?;
    audit(&st.pool, &c, "create", "device", Some(row.id), json!({ "name": row.name, "host": row.host })).await;
    st.engine.request_reload();
    Ok((StatusCode::CREATED, Json(row)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateDevice {
    name: Option<String>,
    host: Option<String>,
    group_id: Option<i64>,
    settings: Option<Value>,
    #[serde(default)]
    master_sensor_id: Patch<i64>,
}

pub async fn update_device(
    State(st): State<AppState>,
    Extension(c): Extension<Caller>,
    Path(id): Path<i64>,
    Json(mut b): Json<UpdateDevice>,
) -> ApiResult<Json<Device>> {
    if let Some(n) = &b.name {
        non_empty(n, "name")?;
    }
    if let Some(h) = &b.host {
        non_empty(h, "host")?;
    }
    restore_secrets(&st.pool, ObjectKind::Device, id, &mut b.settings).await?;
    validate_settings(&b.settings)?;

    let mut tx = st.pool.begin().await?;
    if let Patch::Value(m) = &b.master_sensor_id {
        let ok: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM sensors WHERE id = $1 AND device_id = $2)")
            .bind(m)
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
        if !ok {
            return Err(ApiError::bad("master_sensor_id muss ein Sensor dieses Geräts sein"));
        }
    }
    let row: Device = sqlx::query_as(&format!(
        "UPDATE devices SET
            name = coalesce($2, name),
            host = coalesce($3, host),
            group_id = coalesce($4, group_id),
            settings = CASE WHEN $5::jsonb IS NULL THEN settings ELSE jsonb_strip_nulls(settings || $5::jsonb) END,
            master_sensor_id = CASE WHEN $6 THEN $7 ELSE master_sensor_id END,
            updated_at = now()
         WHERE id = $1 RETURNING {DEVICE_COLS}"
    ))
    .bind(id)
    .bind(&b.name)
    .bind(b.host.as_deref().map(str::trim))
    .bind(b.group_id)
    .bind(&b.settings)
    .bind(b.master_sensor_id.is_present())
    .bind(b.master_sensor_id.clone().value())
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(ApiError::not_found("Gerät"))?;
    // Master-Sensor oder Verschieben in eine andere Gruppe ändern die effektiven Abhängigkeiten
    if b.master_sensor_id.is_present() || b.group_id.is_some() {
        check_cycles(&mut tx).await?;
    }
    tx.commit().await?;

    audit(
        &st.pool,
        &c,
        "update",
        "device",
        Some(id),
        json!({ "name": b.name, "host": b.host, "group_id": b.group_id, "settings": b.settings }),
    )
    .await;
    st.engine.request_reload();
    Ok(Json(row))
}

pub async fn delete_device(State(st): State<AppState>, Extension(c): Extension<Caller>, Path(id): Path<i64>) -> ApiResult<StatusCode> {
    let r = sqlx::query("DELETE FROM devices WHERE id = $1").bind(id).execute(&st.pool).await?;
    if r.rows_affected() == 0 {
        return Err(ApiError::not_found("Gerät"));
    }
    audit(&st.pool, &c, "delete", "device", Some(id), Value::Null).await;
    st.engine.request_reload();
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------
// Sensoren
// ---------------------------------------------------------------

#[derive(Serialize, sqlx::FromRow)]
pub struct Sensor {
    id: i64,
    device_id: i64,
    device_name: String,
    host: String,
    name: String,
    sensor_type: String,
    #[serde(serialize_with = "crate::models::serialize_config_masked")]
    config: Value,
    #[serde(serialize_with = "crate::models::serialize_masked")]
    settings: Value,
    priority: i16,
    paused: bool,
    paused_until: Option<DateTime<Utc>>,
    pause_reason: Option<String>,
    // Laufzeitzustand: aus dem Speicher der Engine (wie in der UI), nicht aus sensor_state,
    // das der Writer gebündelt und damit verzögert schreibt
    #[sqlx(skip)]
    status: Status,
    #[sqlx(skip)]
    status_since: Option<DateTime<Utc>>,
    #[sqlx(skip)]
    message: Option<String>,
    #[sqlx(skip)]
    last_check_at: Option<DateTime<Utc>>,
    #[sqlx(skip)]
    last_values: Option<Value>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

impl Sensor {
    fn apply_live(&mut self, live: Option<LiveState>) {
        if let Some(l) = live {
            self.status = l.status;
            self.status_since = Some(l.status_since);
            self.message = l.message;
            self.last_check_at = l.last_check_at;
            self.last_values = Some(Value::Object(l.last_values));
        }
    }
}

const SENSOR_SELECT: &str = "
    SELECT s.id, s.device_id, d.name AS device_name, d.host, s.name, s.sensor_type, s.config, s.settings,
           s.priority, s.paused, s.paused_until, s.pause_reason, s.created_at, s.updated_at
    FROM sensors s
    JOIN devices d ON d.id = s.device_id";

/// Parst einen kommaseparierten Statusfilter (z.B. `down,warning`).
fn parse_statuses(s: &str) -> ApiResult<Vec<Status>> {
    s.split(',')
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(|x| Status::parse(x).ok_or_else(|| ApiError::bad(format!("Ungültiger Status '{x}'"))))
        .collect()
}

#[derive(Deserialize, Default)]
pub struct SensorFilter {
    device_id: Option<i64>,
    /// inkl. Untergruppen
    group_id: Option<i64>,
    /// kommasepariert, z.B. `down,warning`
    status: Option<String>,
    #[serde(rename = "type")]
    sensor_type: Option<String>,
    tag: Option<String>,
    q: Option<String>,
    limit: Option<i64>,
    offset: Option<i64>,
}

pub async fn list_sensors(State(st): State<AppState>, Query(f): Query<SensorFilter>) -> ApiResult<Json<Vec<Sensor>>> {
    // Statusfilter über den Speicher der Engine: passende IDs; bei `unknown` zusätzlich alle Sensoren
    // ohne Laufzeitzustand (noch nie geprüft)
    let (status_ids, unknown_except): (Option<Vec<i64>>, Option<Vec<i64>>) = match f.status.as_deref() {
        None => (None, None),
        Some(s) => {
            let wanted = parse_statuses(s)?;
            let live = st.engine.live_statuses();
            let matching = live.iter().filter(|(_, s)| wanted.contains(s)).map(|(id, _)| *id).collect();
            let known = wanted.contains(&Status::Unknown).then(|| live.keys().copied().collect());
            (Some(matching), known)
        }
    };
    let mut rows: Vec<Sensor> = sqlx::query_as(&format!(
        "{SENSOR_SELECT}
         WHERE ($1::bigint IS NULL OR s.device_id = $1)
           AND ($2::bigint IS NULL OR d.group_id IN (
                WITH RECURSIVE g AS (SELECT id FROM groups WHERE id = $2
                                     UNION ALL SELECT c.id FROM groups c JOIN g ON c.parent_id = g.id)
                SELECT id FROM g))
           AND ($3::bigint[] IS NULL OR s.id = ANY($3) OR ($9::bigint[] IS NOT NULL AND s.id <> ALL($9)))
           AND ($4::text IS NULL OR s.sensor_type = $4)
           AND ($5::text IS NULL OR EXISTS (
                SELECT 1 FROM tags t WHERE t.tag = $5
                  AND ((t.object_kind = 'sensor' AND t.object_id = s.id) OR (t.object_kind = 'device' AND t.object_id = d.id))))
           AND ($6::text IS NULL OR s.name ILIKE '%' || $6 || '%' OR d.name ILIKE '%' || $6 || '%' OR d.host ILIKE '%' || $6 || '%')
         ORDER BY d.name, s.name, s.id
         LIMIT $7 OFFSET $8"
    ))
    .bind(f.device_id)
    .bind(f.group_id)
    .bind(status_ids)
    .bind(f.sensor_type)
    .bind(f.tag)
    .bind(f.q)
    .bind(f.limit.unwrap_or(1000).clamp(1, 10_000))
    .bind(f.offset.unwrap_or(0).max(0))
    .bind(unknown_except)
    .fetch_all(&st.pool)
    .await?;
    let mut live = st.engine.live_states(rows.iter().map(|r| r.id));
    for r in &mut rows {
        r.apply_live(live.remove(&r.id));
    }
    Ok(Json(rows))
}

pub async fn get_sensor(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Json<Sensor>> {
    Ok(Json(fetch_sensor(&st, id).await?))
}

async fn fetch_sensor(st: &AppState, id: i64) -> ApiResult<Sensor> {
    let mut s: Sensor = sqlx::query_as(&format!("{SENSOR_SELECT} WHERE s.id = $1"))
        .bind(id)
        .fetch_optional(&st.pool)
        .await?
        .ok_or(ApiError::not_found("Sensor"))?;
    s.apply_live(st.engine.live_state(id));
    Ok(s)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateSensor {
    device_id: i64,
    name: String,
    sensor_type: String,
    #[serde(default = "empty_object")]
    config: Value,
    settings: Option<Value>,
    priority: Option<i16>,
}

fn empty_object() -> Value {
    json!({})
}

pub async fn create_sensor(
    State(st): State<AppState>,
    Extension(c): Extension<Caller>,
    Json(mut b): Json<CreateSensor>,
) -> ApiResult<(StatusCode, Json<Sensor>)> {
    non_empty(&b.name, "name")?;
    validate_settings(&b.settings)?;
    reject_masked_config(&b.config)?;
    sensors::prepare(&b.sensor_type, &mut b.config, None);
    sensors::validate(&b.sensor_type, &b.config).map_err(ApiError::bad)?;
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO sensors (device_id, name, sensor_type, config, settings, priority)
         VALUES ($1, $2, $3, $4, jsonb_strip_nulls($5), coalesce($6, 3)) RETURNING id",
    )
    .bind(b.device_id)
    .bind(&b.name)
    .bind(&b.sensor_type)
    .bind(&b.config)
    .bind(b.settings.unwrap_or(json!({})))
    .bind(b.priority)
    .fetch_one(&st.pool)
    .await?;
    audit(&st.pool, &c, "create", "sensor", Some(id), json!({ "name": b.name, "type": b.sensor_type, "config": b.config })).await;
    st.engine.request_reload();
    Ok((StatusCode::CREATED, Json(fetch_sensor(&st, id).await?)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateSensor {
    name: Option<String>,
    /// Sensor auf ein anderes Gerät verschieben (Messdaten und Verlauf bleiben erhalten)
    device_id: Option<i64>,
    /// Ersetzt die Config vollständig.
    config: Option<Value>,
    settings: Option<Value>,
    priority: Option<i16>,
}

pub async fn update_sensor(
    State(st): State<AppState>,
    Extension(c): Extension<Caller>,
    Path(id): Path<i64>,
    Json(mut b): Json<UpdateSensor>,
) -> ApiResult<Json<Sensor>> {
    if let Some(n) = &b.name {
        non_empty(n, "name")?;
    }
    restore_secrets(&st.pool, ObjectKind::Sensor, id, &mut b.settings).await?;
    validate_settings(&b.settings)?;
    if let Some(cfg) = b.config.as_mut() {
        let (t, stored): (String, Value) = sqlx::query_as("SELECT sensor_type, config FROM sensors WHERE id = $1")
            .bind(id)
            .fetch_optional(&st.pool)
            .await?
            .ok_or(ApiError::not_found("Sensor"))?;
        // Formulare schicken maskierte Passwörter (`********`) unverändert zurück
        crate::models::unmask_config(cfg, Some(&stored)).map_err(ApiError::bad)?;
        sensors::prepare(&t, cfg, Some(&stored));
        sensors::validate(&t, cfg).map_err(ApiError::bad)?;
    }
    let mut tx = st.pool.begin().await?;
    if let Some(dev) = b.device_id {
        let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM devices WHERE id = $1)")
            .bind(dev)
            .fetch_one(&mut *tx)
            .await?;
        if !exists {
            return Err(ApiError::bad(format!("Gerät {dev} nicht gefunden")));
        }
        // War der Sensor Master-Sensor seines bisherigen Geräts, dort aufheben
        sqlx::query("UPDATE devices SET master_sensor_id = NULL, updated_at = now() WHERE master_sensor_id = $1 AND id <> $2")
            .bind(id)
            .bind(dev)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE sensors SET device_id = $2, updated_at = now() WHERE id = $1")
            .bind(id)
            .bind(dev)
            .execute(&mut *tx)
            .await?;
    }
    let r = sqlx::query(
        "UPDATE sensors SET
            name = coalesce($2, name),
            config = coalesce($3, config),
            settings = CASE WHEN $4::jsonb IS NULL THEN settings ELSE jsonb_strip_nulls(settings || $4::jsonb) END,
            priority = coalesce($5, priority),
            updated_at = now()
         WHERE id = $1",
    )
    .bind(id)
    .bind(&b.name)
    .bind(&b.config)
    .bind(&b.settings)
    .bind(b.priority)
    .execute(&mut *tx)
    .await?;
    if r.rows_affected() == 0 {
        return Err(ApiError::not_found("Sensor"));
    }
    if b.device_id.is_some() {
        // Auf dem neuen Gerät erbt der Sensor dessen Abhängigkeiten und Master-Sensor
        check_cycles(&mut tx).await?;
    }
    tx.commit().await?;
    audit(&st.pool, &c, "update", "sensor", Some(id), json!({ "name": b.name, "device_id": b.device_id, "config": b.config, "settings": b.settings })).await;
    st.engine.request_reload();
    Ok(Json(fetch_sensor(&st, id).await?))
}

pub async fn delete_sensor(State(st): State<AppState>, Extension(c): Extension<Caller>, Path(id): Path<i64>) -> ApiResult<StatusCode> {
    let r = sqlx::query("DELETE FROM sensors WHERE id = $1").bind(id).execute(&st.pool).await?;
    if r.rows_affected() == 0 {
        return Err(ApiError::not_found("Sensor"));
    }
    audit(&st.pool, &c, "delete", "sensor", Some(id), Value::Null).await;
    st.engine.request_reload();
    Ok(StatusCode::NO_CONTENT)
}

pub async fn check_now(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<StatusCode> {
    if st.engine.check_now(id) { Ok(StatusCode::ACCEPTED) } else { Err(ApiError::not_found("Sensor")) }
}

#[derive(Deserialize, Default)]
pub struct AckReq {
    message: Option<String>,
}

pub async fn acknowledge(
    State(st): State<AppState>,
    Extension(c): Extension<Caller>,
    Path(id): Path<i64>,
    body: Bytes,
) -> ApiResult<Json<Sensor>> {
    let b: AckReq = json_or_default(&body)?;
    st.engine.acknowledge(id, b.message.clone()).await.map_err(ApiError::conflict)?;
    audit(&st.pool, &c, "acknowledge", "sensor", Some(id), json!({ "message": b.message })).await;
    // Zustand kommt aus dem Speicher der Engine und ist sofort aktuell
    Ok(Json(fetch_sensor(&st, id).await?))
}

pub async fn sensor_types() -> Json<Value> {
    Json(sensors::catalog())
}

// ---------------------------------------------------------------
// Kanäle
// ---------------------------------------------------------------

#[derive(Serialize, sqlx::FromRow)]
pub struct Channel {
    id: i64,
    sensor_id: i64,
    key: String,
    name: String,
    unit: Option<String>,
    is_primary: bool,
    hidden: bool,
    limits_enabled: bool,
    limit_max_error: Option<f64>,
    limit_max_warning: Option<f64>,
    limit_min_warning: Option<f64>,
    limit_min_error: Option<f64>,
    limit_message: Option<String>,
}

const CHANNEL_COLS: &str = "id, sensor_id, key, name, unit, is_primary, hidden, limits_enabled, limit_max_error,
                            limit_max_warning, limit_min_warning, limit_min_error, limit_message";

pub async fn list_channels(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Json<Vec<Channel>>> {
    ensure_object(&st.pool, ObjectKind::Sensor, id).await?;
    let rows = sqlx::query_as(&format!(
        "SELECT {CHANNEL_COLS} FROM channels WHERE sensor_id = $1 ORDER BY is_primary DESC, id"
    ))
    .bind(id)
    .fetch_all(&st.pool)
    .await?;
    Ok(Json(rows))
}

pub async fn get_channel(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Json<Channel>> {
    let row = sqlx::query_as(&format!("SELECT {CHANNEL_COLS} FROM channels WHERE id = $1"))
        .bind(id)
        .fetch_optional(&st.pool)
        .await?
        .ok_or(ApiError::not_found("Kanal"))?;
    Ok(Json(row))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateChannel {
    name: Option<String>,
    #[serde(default)]
    unit: Patch<String>,
    hidden: Option<bool>,
    /// Ersetzt alle Limits.
    limits: Option<Limits>,
}

pub async fn update_channel(
    State(st): State<AppState>,
    Extension(c): Extension<Caller>,
    Path(id): Path<i64>,
    Json(b): Json<UpdateChannel>,
) -> ApiResult<Json<Channel>> {
    let l = b.limits.clone();
    let row: Channel = sqlx::query_as(&format!(
        "UPDATE channels SET
            name = coalesce($2, name),
            unit = CASE WHEN $3 THEN $4 ELSE unit END,
            hidden = coalesce($5, hidden),
            limits_enabled    = CASE WHEN $6 THEN $7 ELSE limits_enabled END,
            limit_max_error   = CASE WHEN $6 THEN $8 ELSE limit_max_error END,
            limit_max_warning = CASE WHEN $6 THEN $9 ELSE limit_max_warning END,
            limit_min_warning = CASE WHEN $6 THEN $10 ELSE limit_min_warning END,
            limit_min_error   = CASE WHEN $6 THEN $11 ELSE limit_min_error END,
            limit_message     = CASE WHEN $6 THEN $12 ELSE limit_message END
         WHERE id = $1 RETURNING {CHANNEL_COLS}"
    ))
    .bind(id)
    .bind(&b.name)
    .bind(b.unit.is_present())
    .bind(b.unit.clone().value())
    .bind(b.hidden)
    .bind(l.is_some())
    .bind(l.as_ref().map(|l| l.enabled).unwrap_or(false))
    .bind(l.as_ref().and_then(|l| l.max_error))
    .bind(l.as_ref().and_then(|l| l.max_warning))
    .bind(l.as_ref().and_then(|l| l.min_warning))
    .bind(l.as_ref().and_then(|l| l.min_error))
    .bind(l.as_ref().and_then(|l| l.message.clone()))
    .fetch_optional(&st.pool)
    .await?
    .ok_or(ApiError::not_found("Kanal"))?;
    audit(&st.pool, &c, "update", "channel", Some(id), json!({ "name": b.name, "limits": b.limits })).await;
    st.engine.request_reload();
    Ok(Json(row))
}

// ---------------------------------------------------------------
// Pause / Resume (Gruppe, Gerät, Sensor)
// ---------------------------------------------------------------

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct PauseReq {
    reason: Option<String>,
    until: Option<DateTime<Utc>>,
    /// Alternative zu `until`: Dauer in Sekunden ab jetzt
    duration_seconds: Option<i64>,
}

pub async fn pause(
    State(st): State<AppState>,
    Extension(c): Extension<Caller>,
    Path(id): Path<i64>,
    body: Bytes,
    kind: ObjectKind,
) -> ApiResult<StatusCode> {
    let b: PauseReq = json_or_default(&body)?;
    let until = match (b.until, b.duration_seconds) {
        (Some(u), _) => Some(u),
        (None, Some(d)) if d > 0 => Some(
            chrono::Duration::try_seconds(d)
                .and_then(|d| Utc::now().checked_add_signed(d))
                .ok_or_else(|| ApiError::bad("duration_seconds liegt ausserhalb des gültigen Bereichs"))?,
        ),
        _ => None,
    };
    let r = sqlx::query(&format!(
        "UPDATE {} SET paused = true, paused_until = $2, pause_reason = $3, updated_at = now() WHERE id = $1",
        kind.table()
    ))
    .bind(id)
    .bind(until)
    .bind(&b.reason)
    .execute(&st.pool)
    .await?;
    if r.rows_affected() == 0 {
        return Err(ApiError::not_found(kind.as_str()));
    }
    audit(&st.pool, &c, "pause", kind.as_str(), Some(id), json!({ "reason": b.reason, "until": until })).await;
    st.engine.request_reload();
    Ok(StatusCode::NO_CONTENT)
}

pub async fn resume(
    State(st): State<AppState>,
    Extension(c): Extension<Caller>,
    Path(id): Path<i64>,
    kind: ObjectKind,
) -> ApiResult<StatusCode> {
    let r = sqlx::query(&format!(
        "UPDATE {} SET paused = false, paused_until = NULL, pause_reason = NULL, updated_at = now() WHERE id = $1",
        kind.table()
    ))
    .bind(id)
    .execute(&st.pool)
    .await?;
    if r.rows_affected() == 0 {
        return Err(ApiError::not_found(kind.as_str()));
    }
    audit(&st.pool, &c, "resume", kind.as_str(), Some(id), Value::Null).await;
    st.engine.request_reload();
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------
// Tags
// ---------------------------------------------------------------

pub async fn get_tags(State(st): State<AppState>, Path(id): Path<i64>, kind: ObjectKind) -> ApiResult<Json<Vec<String>>> {
    ensure_object(&st.pool, kind, id).await?;
    let tags = sqlx::query_scalar("SELECT tag FROM tags WHERE object_kind = $1::object_kind AND object_id = $2 ORDER BY tag")
        .bind(kind.as_str())
        .bind(id)
        .fetch_all(&st.pool)
        .await?;
    Ok(Json(tags))
}

pub async fn put_tags(
    State(st): State<AppState>,
    Extension(c): Extension<Caller>,
    Path(id): Path<i64>,
    Json(tags): Json<Vec<String>>,
    kind: ObjectKind,
) -> ApiResult<Json<Vec<String>>> {
    ensure_object(&st.pool, kind, id).await?;
    let mut tags: Vec<String> = tags.into_iter().map(|t| t.trim().to_lowercase()).filter(|t| !t.is_empty()).collect();
    tags.sort();
    tags.dedup();
    let mut tx = st.pool.begin().await?;
    sqlx::query("DELETE FROM tags WHERE object_kind = $1::object_kind AND object_id = $2")
        .bind(kind.as_str())
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO tags (object_kind, object_id, tag) SELECT $1::object_kind, $2, unnest($3::text[])")
        .bind(kind.as_str())
        .bind(id)
        .bind(&tags)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    audit(&st.pool, &c, "tags", kind.as_str(), Some(id), json!(tags)).await;
    Ok(Json(tags))
}

// ---------------------------------------------------------------
// Abhängigkeiten
// ---------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DependenciesReq {
    sensor_ids: Vec<i64>,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct DependencyInfo {
    sensor_id: i64,
    sensor_name: String,
    device_id: i64,
    device_name: String,
    #[sqlx(skip)]
    status: Status,
}

pub async fn get_dependencies(State(st): State<AppState>, Path(id): Path<i64>, kind: ObjectKind) -> ApiResult<Json<Value>> {
    ensure_object(&st.pool, kind, id).await?;
    let mut direct: Vec<DependencyInfo> = sqlx::query_as(
        "SELECT s.id AS sensor_id, s.name AS sensor_name, d.id AS device_id, d.name AS device_name
         FROM dependencies dep
         JOIN sensors s ON s.id = dep.depends_on
         JOIN devices d ON d.id = s.device_id
         WHERE dep.object_kind = $1::object_kind AND dep.object_id = $2
         ORDER BY d.name, s.name",
    )
    .bind(kind.as_str())
    .bind(id)
    .fetch_all(&st.pool)
    .await?;
    let statuses = st.engine.live_statuses();
    for d in &mut direct {
        d.status = statuses.get(&d.sensor_id).copied().unwrap_or(Status::Unknown);
    }
    // Für Sensoren zusätzlich die effektiven (vererbten) Abhängigkeiten
    let effective = if kind == ObjectKind::Sensor {
        st.engine.topology().sensors.get(&id).map(|d| d.deps.clone())
    } else {
        None
    };
    Ok(Json(json!({ "direct": direct, "effective_sensor_ids": effective })))
}

pub async fn put_dependencies(
    State(st): State<AppState>,
    Extension(c): Extension<Caller>,
    Path(id): Path<i64>,
    Json(b): Json<DependenciesReq>,
    kind: ObjectKind,
) -> ApiResult<StatusCode> {
    ensure_object(&st.pool, kind, id).await?;
    if kind == ObjectKind::Sensor && b.sensor_ids.contains(&id) {
        return Err(ApiError::bad("Ein Sensor kann nicht von sich selbst abhängen"));
    }
    let mut tx = st.pool.begin().await?;
    sqlx::query("DELETE FROM dependencies WHERE object_kind = $1::object_kind AND object_id = $2")
        .bind(kind.as_str())
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO dependencies (object_kind, object_id, depends_on)
         SELECT DISTINCT $1::object_kind, $2, unnest($3::bigint[])",
    )
    .bind(kind.as_str())
    .bind(id)
    .bind(&b.sensor_ids)
    .execute(&mut *tx)
    .await?;
    check_cycles(&mut tx).await?;
    tx.commit().await?;
    audit(&st.pool, &c, "dependencies", kind.as_str(), Some(id), json!(b.sensor_ids)).await;
    st.engine.request_reload();
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------
// Baum mit aggregiertem Status
// ---------------------------------------------------------------

#[derive(Deserialize, Default)]
pub struct TreeQuery {
    /// Sensoren in der Ausgabe weglassen (nur Zähler)
    #[serde(default)]
    compact: bool,
    /// Startgruppe (Standard: Root)
    group_id: Option<i64>,
}

#[derive(Default, Clone)]
struct Counts(HashMap<Status, u32>);

impl Counts {
    fn add(&mut self, s: Status, n: u32) {
        *self.0.entry(s).or_default() += n;
    }

    fn merge(&mut self, o: &Counts) {
        for (s, n) in &o.0 {
            self.add(*s, *n);
        }
    }

    fn worst(&self) -> Status {
        self.0.keys().copied().max_by_key(|s| s.severity()).unwrap_or(Status::Unknown)
    }

    fn json(&self) -> Value {
        Value::Object(self.0.iter().map(|(s, n)| (s.as_str().to_string(), json!(n))).collect())
    }
}

pub async fn tree(State(st): State<AppState>, Query(q): Query<TreeQuery>) -> ApiResult<Json<Value>> {
    let groups: Vec<(i64, Option<i64>, String, bool, i32)> =
        sqlx::query_as("SELECT id, parent_id, name, paused, position FROM groups ORDER BY position, name")
            .fetch_all(&st.pool)
            .await?;
    let devices: Vec<(i64, i64, String, String, bool)> =
        sqlx::query_as("SELECT id, group_id, name, host, paused FROM devices ORDER BY name, id")
            .fetch_all(&st.pool)
            .await?;
    let sensors: Vec<(i64, i64, String, String)> =
        sqlx::query_as("SELECT s.id, s.device_id, s.name, s.sensor_type FROM sensors s ORDER BY s.name, s.id")
            .fetch_all(&st.pool)
            .await?;
    // Status aus dem Speicher der Engine (wie in der UI)
    let live = st.engine.live_states(sensors.iter().map(|s| s.0));

    let mut sensors_by_dev: HashMap<i64, Vec<_>> = HashMap::new();
    for s in &sensors {
        sensors_by_dev.entry(s.1).or_default().push(s);
    }
    let mut devs_by_group: HashMap<i64, Vec<_>> = HashMap::new();
    for d in &devices {
        devs_by_group.entry(d.1).or_default().push(d);
    }
    let mut children: HashMap<Option<i64>, Vec<_>> = HashMap::new();
    for g in &groups {
        children.entry(g.1).or_default().push(g);
    }

    let start = match q.group_id {
        Some(id) => groups.iter().find(|g| g.0 == id).ok_or(ApiError::not_found("Gruppe"))?,
        None => groups.iter().find(|g| g.1.is_none()).ok_or(ApiError::not_found("Root-Gruppe"))?,
    };

    fn build_group(
        g: &(i64, Option<i64>, String, bool, i32),
        children: &HashMap<Option<i64>, Vec<&(i64, Option<i64>, String, bool, i32)>>,
        devs_by_group: &HashMap<i64, Vec<&(i64, i64, String, String, bool)>>,
        sensors_by_dev: &HashMap<i64, Vec<&(i64, i64, String, String)>>,
        live: &HashMap<i64, LiveState>,
        compact: bool,
    ) -> (Value, Counts) {
        let mut counts = Counts::default();
        let mut sub = Vec::new();
        for c in children.get(&Some(g.0)).into_iter().flatten() {
            let (v, cc) = build_group(c, children, devs_by_group, sensors_by_dev, live, compact);
            counts.merge(&cc);
            sub.push(v);
        }
        let mut devs = Vec::new();
        for d in devs_by_group.get(&g.0).into_iter().flatten() {
            let mut dc = Counts::default();
            let mut ss = Vec::new();
            for s in sensors_by_dev.get(&d.0).into_iter().flatten() {
                let l = live.get(&s.0);
                let status = l.map_or(Status::Unknown, |l| l.status);
                dc.add(status, 1);
                if !compact {
                    ss.push(json!({
                        "id": s.0, "name": s.2, "type": s.3, "status": status,
                        "message": l.and_then(|l| l.message.as_deref()),
                        "last_values": l.map(|l| &l.last_values),
                    }));
                }
            }
            counts.merge(&dc);
            let mut dv = json!({ "id": d.0, "name": d.2, "host": d.3, "paused": d.4, "status": dc.worst(), "counts": dc.json() });
            if !compact {
                dv["sensors"] = Value::Array(ss);
            }
            devs.push(dv);
        }
        let v = json!({
            "id": g.0, "name": g.2, "paused": g.3,
            "status": counts.worst(), "counts": counts.json(),
            "groups": sub, "devices": devs,
        });
        (v, counts)
    }

    let (v, _) = build_group(start, &children, &devs_by_group, &sensors_by_dev, &live, q.compact);
    Ok(Json(v))
}

// ---------------------------------------------------------------
// Import (idempotent, deklarativ)
// ---------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportReq {
    parent_group_id: Option<i64>,
    groups: Vec<ImportGroup>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportGroup {
    name: String,
    settings: Option<Value>,
    #[serde(default)]
    groups: Vec<ImportGroup>,
    #[serde(default)]
    devices: Vec<ImportDevice>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportDevice {
    name: String,
    host: String,
    settings: Option<Value>,
    #[serde(default)]
    tags: Vec<String>,
    /// Name eines der Sensoren dieses Geräts
    master_sensor: Option<String>,
    #[serde(default)]
    sensors: Vec<ImportSensor>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportSensor {
    name: String,
    sensor_type: String,
    #[serde(default = "empty_object")]
    config: Value,
    settings: Option<Value>,
    priority: Option<i16>,
}

#[derive(Default, Serialize)]
pub struct ImportStats {
    groups_created: u32,
    groups_updated: u32,
    devices_created: u32,
    devices_updated: u32,
    sensors_created: u32,
    sensors_updated: u32,
}

/// Namen sind pro Ebene eindeutig (DB-Constraint); doppelte Namen im Request würden sich gegenseitig überschreiben.
fn unique_names<'a>(names: impl IntoIterator<Item = &'a str>, what: &str, parent: &str) -> ApiResult<()> {
    let mut seen = std::collections::HashSet::new();
    for n in names {
        if !seen.insert(n) {
            return Err(ApiError::bad(format!("{parent}: {what} '{n}' kommt mehrfach vor")));
        }
    }
    Ok(())
}

fn validate_import(g: &ImportGroup) -> ApiResult<()> {
    non_empty(&g.name, "Gruppenname")?;
    validate_settings(&g.settings)?;
    unique_names(g.devices.iter().map(|d| d.name.as_str()), "Gerätename", &g.name)?;
    unique_names(g.groups.iter().map(|x| x.name.as_str()), "Gruppenname", &g.name)?;
    for d in &g.devices {
        unique_names(d.sensors.iter().map(|s| s.name.as_str()), "Sensorname", &d.name)?;
        non_empty(&d.name, "Gerätename")?;
        non_empty(&d.host, "Geräte-Host")?;
        validate_settings(&d.settings)?;
        for s in &d.sensors {
            non_empty(&s.name, "Sensorname")?;
            validate_settings(&s.settings)?;
            // Mit ergänztem Token prüfen (ein Heartbeat-Sensor darf ohne Token importiert werden)
            let mut cfg = s.config.clone();
            sensors::prepare(&s.sensor_type, &mut cfg, None);
            sensors::validate(&s.sensor_type, &cfg)
                .map_err(|e| ApiError::bad(format!("{} / {}: {e}", d.name, s.name)))?;
            reject_masked_config(&s.config)?;
        }
        if let Some(m) = &d.master_sensor {
            if !d.sensors.iter().any(|s| &s.name == m) {
                return Err(ApiError::bad(format!("{}: master_sensor '{m}' ist nicht unter sensors", d.name)));
            }
        }
    }
    g.groups.iter().try_for_each(validate_import)
}

pub async fn import(
    State(st): State<AppState>,
    Extension(c): Extension<Caller>,
    Json(b): Json<ImportReq>,
) -> ApiResult<Json<ImportStats>> {
    unique_names(b.groups.iter().map(|g| g.name.as_str()), "Gruppenname", "import")?;
    b.groups.iter().try_for_each(validate_import)?;
    let parent = match b.parent_group_id {
        Some(p) => {
            ensure_object(&st.pool, ObjectKind::Group, p).await?;
            p
        }
        None => root_group(&st.pool).await?,
    };
    let mut stats = ImportStats::default();
    let mut tx = st.pool.begin().await?;
    for g in &b.groups {
        import_group(&mut tx, parent, g, &mut stats).await?;
    }
    check_cycles(&mut tx).await?;
    tx.commit().await?;
    audit(&st.pool, &c, "import", "group", Some(parent), json!(stats)).await;
    st.engine.request_reload();
    Ok(Json(stats))
}

fn import_group<'a>(
    conn: &'a mut PgConnection,
    parent: i64,
    g: &'a ImportGroup,
    stats: &'a mut ImportStats,
) -> Pin<Box<dyn Future<Output = ApiResult<()>> + Send + 'a>> {
    Box::pin(async move {
        let settings = g.settings.clone().unwrap_or(json!({}));
        let existing: Option<i64> = sqlx::query_scalar("SELECT id FROM groups WHERE parent_id = $1 AND name = $2")
            .bind(parent)
            .bind(&g.name)
            .fetch_optional(&mut *conn)
            .await?;
        let gid = match existing {
            Some(id) => {
                sqlx::query("UPDATE groups SET settings = jsonb_strip_nulls($2), updated_at = now() WHERE id = $1")
                    .bind(id)
                    .bind(&settings)
                    .execute(&mut *conn)
                    .await?;
                stats.groups_updated += 1;
                id
            }
            None => {
                stats.groups_created += 1;
                sqlx::query_scalar("INSERT INTO groups (parent_id, name, settings) VALUES ($1, $2, jsonb_strip_nulls($3)) RETURNING id")
                    .bind(parent)
                    .bind(&g.name)
                    .bind(&settings)
                    .fetch_one(&mut *conn)
                    .await?
            }
        };

        for d in &g.devices {
            let settings = d.settings.clone().unwrap_or(json!({}));
            let existing: Option<i64> =
                sqlx::query_scalar("SELECT id FROM devices WHERE group_id = $1 AND name = $2")
                    .bind(gid)
                    .bind(&d.name)
                    .fetch_optional(&mut *conn)
                    .await?;
            let did = match existing {
                Some(id) => {
                    sqlx::query("UPDATE devices SET host = $2, settings = jsonb_strip_nulls($3), updated_at = now() WHERE id = $1")
                        .bind(id)
                        .bind(d.host.trim())
                        .bind(&settings)
                        .execute(&mut *conn)
                        .await?;
                    stats.devices_updated += 1;
                    id
                }
                None => {
                    stats.devices_created += 1;
                    sqlx::query_scalar(
                        "INSERT INTO devices (group_id, name, host, settings) VALUES ($1, $2, $3, jsonb_strip_nulls($4)) RETURNING id",
                    )
                    .bind(gid)
                    .bind(&d.name)
                    .bind(d.host.trim())
                    .bind(&settings)
                    .fetch_one(&mut *conn)
                    .await?
                }
            };

            let mut ids_by_name = HashMap::new();
            for s in &d.sensors {
                let settings = s.settings.clone().unwrap_or(json!({}));
                let existing: Option<(i64, Value)> =
                    sqlx::query_as("SELECT id, config FROM sensors WHERE device_id = $1 AND name = $2")
                        .bind(did)
                        .bind(&s.name)
                        .fetch_optional(&mut *conn)
                        .await?;
                // Ein bestehender Heartbeat-Sensor behält sein Token, wenn der Import keines nennt
                let mut config = s.config.clone();
                sensors::prepare(&s.sensor_type, &mut config, existing.as_ref().map(|(_, c)| c));
                let sid: i64 = match existing {
                    Some((id, _)) => {
                        sqlx::query(
                            "UPDATE sensors SET sensor_type = $2, config = $3, settings = jsonb_strip_nulls($4),
                                    priority = coalesce($5, priority), updated_at = now()
                             WHERE id = $1",
                        )
                        .bind(id)
                        .bind(&s.sensor_type)
                        .bind(&config)
                        .bind(&settings)
                        .bind(s.priority)
                        .execute(&mut *conn)
                        .await?;
                        stats.sensors_updated += 1;
                        id
                    }
                    None => {
                        stats.sensors_created += 1;
                        sqlx::query_scalar(
                            "INSERT INTO sensors (device_id, name, sensor_type, config, settings, priority)
                             VALUES ($1, $2, $3, $4, jsonb_strip_nulls($5), coalesce($6, 3)) RETURNING id",
                        )
                        .bind(did)
                        .bind(&s.name)
                        .bind(&s.sensor_type)
                        .bind(&config)
                        .bind(&settings)
                        .bind(s.priority)
                        .fetch_one(&mut *conn)
                        .await?
                    }
                };
                ids_by_name.insert(s.name.as_str(), sid);
            }

            let master = d.master_sensor.as_deref().and_then(|m| ids_by_name.get(m).copied());
            sqlx::query("UPDATE devices SET master_sensor_id = $2 WHERE id = $1")
                .bind(did)
                .bind(master)
                .execute(&mut *conn)
                .await?;

            if !d.tags.is_empty() {
                sqlx::query(
                    "INSERT INTO tags (object_kind, object_id, tag)
                     SELECT 'device', $1, lower(unnest($2::text[])) ON CONFLICT DO NOTHING",
                )
                .bind(did)
                .bind(&d.tags)
                .execute(&mut *conn)
                .await?;
            }
        }

        for sub in &g.groups {
            import_group(&mut *conn, gid, sub, &mut *stats).await?;
        }
        Ok(())
    })
}
