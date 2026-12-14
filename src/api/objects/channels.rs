//! Kanäle

use super::*;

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
