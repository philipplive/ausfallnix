//! Gruppen

use super::*;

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
