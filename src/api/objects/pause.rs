//! Pause und Resume (Gruppe, Gerät, Sensor)

use super::*;

#[derive(Deserialize, Default, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PauseReq {
    /// Grund, erscheint als Statusmeldung
    reason: Option<String>,
    /// Ende der Pause; ohne `until` und `duration_seconds` gilt sie, bis sie aufgehoben wird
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
