//! Abhängigkeiten

use super::*;

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DependenciesReq {
    /// Sensoren, von denen das Objekt abhängt; ersetzt die bisherige Liste
    sensor_ids: Vec<i64>,
}

#[derive(Serialize, sqlx::FromRow, ToSchema)]
pub struct DependencyInfo {
    sensor_id: i64,
    sensor_name: String,
    device_id: i64,
    device_name: String,
    #[sqlx(skip)]
    status: Status,
}

#[derive(Serialize, ToSchema)]
pub struct Dependencies {
    /// Direkt an diesem Objekt gesetzte Abhängigkeiten
    direct: Vec<DependencyInfo>,
    /// Nur bei Sensoren: alle wirksamen Abhängigkeiten, auch die von Gerät und Gruppen geerbten und der
    /// Master-Sensor. `null` bei Gruppen und Geräten.
    effective_sensor_ids: Option<Vec<i64>>,
}

pub async fn get_dependencies(State(st): State<AppState>, Path(id): Path<i64>, kind: ObjectKind) -> ApiResult<Json<Dependencies>> {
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
    Ok(Json(Dependencies { direct, effective_sensor_ids: effective }))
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
