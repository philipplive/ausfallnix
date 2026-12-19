//! Geräte

use super::*;

#[derive(Serialize, sqlx::FromRow, ToSchema)]
pub struct Device {
    id: i64,
    group_id: i64,
    name: String,
    host: String,
    #[serde(serialize_with = "crate::models::serialize_masked")]
    #[schema(value_type = SettingsPatch)]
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

#[derive(Deserialize, Default, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct DeviceFilter {
    /// Nur Geräte direkt in dieser Gruppe
    group_id: Option<i64>,
    /// Suchtext in Name oder Host
    q: Option<String>,
}

/// Geräte auflisten
#[utoipa::path(
    get,
    path = "/devices",
    tag = "Geräte",
    params(DeviceFilter),
    responses((status = 200, description = "Geräte, sortiert nach Name", body = Vec<Device>))
)]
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

/// Ein Gerät
#[utoipa::path(
    get,
    path = "/devices/{id}",
    tag = "Geräte",
    params(("id" = i64, Path, description = "ID des Geräts")),
    responses(
        (status = 200, description = "Das Gerät", body = Device),
        (status = 404, description = "Gerät nicht gefunden", body = ErrorBody),
    )
)]
pub async fn get_device(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Json<Device>> {
    let row = sqlx::query_as(&format!("SELECT {DEVICE_COLS} FROM devices WHERE id = $1"))
        .bind(id)
        .fetch_optional(&st.pool)
        .await?
        .ok_or(ApiError::not_found("Gerät"))?;
    Ok(Json(row))
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateDevice {
    group_id: i64,
    name: String,
    /// Hostname oder IP-Adresse; Sensoren verwenden ihn als `{host}`
    host: String,
    #[schema(value_type = Option<SettingsPatch>)]
    settings: Option<Value>,
}

/// Gerät anlegen
#[utoipa::path(
    post,
    path = "/devices",
    tag = "Geräte",
    request_body = CreateDevice,
    responses(
        (status = 201, description = "Das neue Gerät", body = Device),
        (status = 400, description = "Ungültige Angaben", body = ErrorBody),
        (status = 409, description = "In der Gruppe gibt es den Namen schon, oder die Gruppe existiert nicht", body = ErrorBody),
    )
)]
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

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateDevice {
    name: Option<String>,
    host: Option<String>,
    /// Gerät in eine andere Gruppe verschieben
    group_id: Option<i64>,
    /// Wird in die bestehenden Settings gemergt; `null`-Werte entfernen einen Schlüssel.
    #[schema(value_type = Option<SettingsPatch>)]
    settings: Option<Value>,
    /// Sensor dieses Geräts, von dem alle anderen abhängen; `null` hebt die Zuordnung auf
    #[serde(default)]
    #[schema(value_type = Option<i64>)]
    master_sensor_id: Patch<i64>,
}

/// Gerät ändern oder verschieben
///
/// Nur die gesendeten Felder ändern sich.
#[utoipa::path(
    patch,
    path = "/devices/{id}",
    tag = "Geräte",
    params(("id" = i64, Path, description = "ID des Geräts")),
    request_body = UpdateDevice,
    responses(
        (status = 200, description = "Das geänderte Gerät", body = Device),
        (status = 400, description = "Ungültige Angaben oder zyklische Abhängigkeit", body = ErrorBody),
        (status = 404, description = "Gerät nicht gefunden", body = ErrorBody),
        (status = 409, description = "In der Gruppe gibt es den Namen schon", body = ErrorBody),
    )
)]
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

/// Gerät löschen
///
/// Löscht auch alle Sensoren des Geräts samt Messdaten.
#[utoipa::path(
    delete,
    path = "/devices/{id}",
    tag = "Geräte",
    params(("id" = i64, Path, description = "ID des Geräts")),
    responses(
        (status = 204, description = "Gelöscht"),
        (status = 404, description = "Gerät nicht gefunden", body = ErrorBody),
    )
)]
pub async fn delete_device(State(st): State<AppState>, Extension(c): Extension<Caller>, Path(id): Path<i64>) -> ApiResult<StatusCode> {
    let r = sqlx::query("DELETE FROM devices WHERE id = $1").bind(id).execute(&st.pool).await?;
    if r.rows_affected() == 0 {
        return Err(ApiError::not_found("Gerät"));
    }
    audit(&st.pool, &c, "delete", "device", Some(id), Value::Null).await;
    st.engine.request_reload();
    Ok(StatusCode::NO_CONTENT)
}
