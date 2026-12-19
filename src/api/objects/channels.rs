//! Kanäle

use super::*;

#[derive(Serialize, sqlx::FromRow, ToSchema)]
pub struct Channel {
    id: i64,
    sensor_id: i64,
    /// Fester Schlüssel des Kanals innerhalb des Sensors, z.B. `ping_time`
    key: String,
    name: String,
    unit: Option<String>,
    /// Hauptkanal: sein Wert steht in Listen und Sparklines
    is_primary: bool,
    /// In Diagrammen und `/sensors/{id}/data` ausgeblendet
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

/// Kanäle eines Sensors
#[utoipa::path(
    get,
    path = "/sensors/{id}/channels",
    tag = "Kanäle",
    params(("id" = i64, Path, description = "ID des Sensors")),
    responses(
        (status = 200, description = "Kanäle, der Hauptkanal zuerst", body = Vec<Channel>),
        (status = 404, description = "Sensor nicht gefunden", body = ErrorBody),
    )
)]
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

/// Ein Kanal
#[utoipa::path(
    get,
    path = "/channels/{id}",
    tag = "Kanäle",
    params(("id" = i64, Path, description = "ID des Kanals")),
    responses(
        (status = 200, description = "Der Kanal", body = Channel),
        (status = 404, description = "Kanal nicht gefunden", body = ErrorBody),
    )
)]
pub async fn get_channel(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Json<Channel>> {
    let row = sqlx::query_as(&format!("SELECT {CHANNEL_COLS} FROM channels WHERE id = $1"))
        .bind(id)
        .fetch_optional(&st.pool)
        .await?
        .ok_or(ApiError::not_found("Kanal"))?;
    Ok(Json(row))
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateChannel {
    name: Option<String>,
    /// `null` entfernt die Einheit
    #[serde(default)]
    #[schema(value_type = Option<String>)]
    unit: Patch<String>,
    hidden: Option<bool>,
    /// Ersetzt alle Limits.
    limits: Option<Limits>,
}

/// Kanal ändern (Name, Einheit, Limits)
///
/// Nur die gesendeten Felder ändern sich. `limits` ersetzt alle Limits des Kanals.
#[utoipa::path(
    patch,
    path = "/channels/{id}",
    tag = "Kanäle",
    params(("id" = i64, Path, description = "ID des Kanals")),
    request_body = UpdateChannel,
    responses(
        (status = 200, description = "Der geänderte Kanal", body = Channel),
        (status = 404, description = "Kanal nicht gefunden", body = ErrorBody),
    )
)]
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
