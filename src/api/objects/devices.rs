//! Geräte

use super::*;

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
