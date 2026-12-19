//! Gruppen

use super::*;

#[derive(Serialize, sqlx::FromRow, ToSchema)]
pub struct Group {
    id: i64,
    parent_id: Option<i64>,
    name: String,
    #[serde(serialize_with = "crate::models::serialize_masked")]
    #[schema(value_type = SettingsPatch)]
    settings: Value,
    paused: bool,
    paused_until: Option<DateTime<Utc>>,
    pause_reason: Option<String>,
    position: i32,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

const GROUP_COLS: &str = "id, parent_id, name, settings, paused, paused_until, pause_reason, position, created_at, updated_at";

#[derive(Deserialize, Default, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct GroupFilter {
    /// Nur direkte Untergruppen dieser Gruppe
    parent_id: Option<i64>,
}

/// Gruppen auflisten
#[utoipa::path(
    get,
    path = "/groups",
    tag = "Gruppen",
    params(GroupFilter),
    responses((status = 200, description = "Gruppen, sortiert nach übergeordneter Gruppe, Position und Name", body = Vec<Group>))
)]
pub async fn list_groups(State(st): State<AppState>, Query(f): Query<GroupFilter>) -> ApiResult<Json<Vec<Group>>> {
    let rows = sqlx::query_as(&format!(
        "SELECT {GROUP_COLS} FROM groups WHERE ($1::bigint IS NULL OR parent_id = $1) ORDER BY parent_id NULLS FIRST, position, name"
    ))
    .bind(f.parent_id)
    .fetch_all(&st.pool)
    .await?;
    Ok(Json(rows))
}

/// Eine Gruppe
#[utoipa::path(
    get,
    path = "/groups/{id}",
    tag = "Gruppen",
    params(("id" = i64, Path, description = "ID der Gruppe")),
    responses(
        (status = 200, description = "Die Gruppe", body = Group),
        (status = 404, description = "Gruppe nicht gefunden", body = ErrorBody),
    )
)]
pub async fn get_group(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Json<Group>> {
    let row = sqlx::query_as(&format!("SELECT {GROUP_COLS} FROM groups WHERE id = $1"))
        .bind(id)
        .fetch_optional(&st.pool)
        .await?
        .ok_or(ApiError::not_found("Gruppe"))?;
    Ok(Json(row))
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateGroup {
    /// Übergeordnete Gruppe (Standard: Root-Gruppe)
    parent_id: Option<i64>,
    name: String,
    #[schema(value_type = Option<SettingsPatch>)]
    settings: Option<Value>,
    /// Reihenfolge unter den Geschwistern (Standard 0)
    #[serde(default)]
    position: i32,
}

/// Gruppe anlegen
#[utoipa::path(
    post,
    path = "/groups",
    tag = "Gruppen",
    request_body = CreateGroup,
    responses(
        (status = 201, description = "Die neue Gruppe", body = Group),
        (status = 400, description = "Ungültige Angaben", body = ErrorBody),
        (status = 409, description = "In der übergeordneten Gruppe gibt es den Namen schon", body = ErrorBody),
    )
)]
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

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateGroup {
    name: Option<String>,
    /// Gruppe in eine andere verschieben
    parent_id: Option<i64>,
    /// Wird in die bestehenden Settings gemergt; `null`-Werte entfernen einen Schlüssel.
    #[schema(value_type = Option<SettingsPatch>)]
    settings: Option<Value>,
    position: Option<i32>,
}

/// Gruppe ändern oder verschieben
///
/// Nur die gesendeten Felder ändern sich.
#[utoipa::path(
    patch,
    path = "/groups/{id}",
    tag = "Gruppen",
    params(("id" = i64, Path, description = "ID der Gruppe")),
    request_body = UpdateGroup,
    responses(
        (status = 200, description = "Die geänderte Gruppe", body = Group),
        (status = 400, description = "Ungültige Angaben, Root-Gruppe verschoben oder zyklische Abhängigkeit", body = ErrorBody),
        (status = 404, description = "Gruppe nicht gefunden", body = ErrorBody),
        (status = 409, description = "In der übergeordneten Gruppe gibt es den Namen schon", body = ErrorBody),
    )
)]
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

/// Gruppe löschen
///
/// Löscht auch alle Untergruppen, Geräte und Sensoren darunter samt Messdaten. Die Root-Gruppe lässt sich nicht löschen.
#[utoipa::path(
    delete,
    path = "/groups/{id}",
    tag = "Gruppen",
    params(("id" = i64, Path, description = "ID der Gruppe")),
    responses(
        (status = 204, description = "Gelöscht"),
        (status = 400, description = "Gruppe nicht gefunden oder Root-Gruppe", body = ErrorBody),
    )
)]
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
