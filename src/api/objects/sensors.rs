//! Sensoren

use super::*;

#[derive(Serialize, sqlx::FromRow, ToSchema)]
pub struct Sensor {
    id: i64,
    device_id: i64,
    device_name: String,
    host: String,
    name: String,
    sensor_type: String,
    /// Konfiguration des Sensortyps; Geheimnisse sind maskiert
    #[serde(serialize_with = "crate::models::serialize_config_masked")]
    #[schema(value_type = Object)]
    config: Value,
    #[serde(serialize_with = "crate::models::serialize_masked")]
    #[schema(value_type = SettingsPatch)]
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
    /// Letzter Wert pro Kanal, z.B. `{"ping_time": 3.2}`
    #[sqlx(skip)]
    #[schema(value_type = Option<Object>)]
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

#[derive(Deserialize, Default, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct SensorFilter {
    /// Nur Sensoren dieses Geräts
    device_id: Option<i64>,
    /// inkl. Untergruppen
    group_id: Option<i64>,
    /// kommasepariert, z.B. `down,warning`
    status: Option<String>,
    /// Sensortyp, z.B. `ping`
    #[serde(rename = "type")]
    sensor_type: Option<String>,
    /// Tag am Sensor oder an seinem Gerät
    tag: Option<String>,
    /// Suchtext in Sensorname, Gerätename oder Host
    q: Option<String>,
    /// Höchstzahl Einträge, 1 bis 10000 (Standard 1000)
    limit: Option<i64>,
    offset: Option<i64>,
}

/// Sensoren auflisten
///
/// Alle Filter lassen sich kombinieren. Status, Meldung und letzte Werte sind der aktuelle Stand aus dem Speicher.
#[utoipa::path(
    get,
    path = "/sensors",
    tag = "Sensoren",
    params(SensorFilter),
    responses(
        (status = 200, description = "Sensoren, sortiert nach Gerät und Name", body = Vec<Sensor>),
        (status = 400, description = "Ungültiger Statusfilter", body = ErrorBody),
    )
)]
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

/// Ein Sensor mit aktuellem Status
#[utoipa::path(
    get,
    path = "/sensors/{id}",
    tag = "Sensoren",
    params(("id" = i64, Path, description = "ID des Sensors")),
    responses(
        (status = 200, description = "Der Sensor", body = Sensor),
        (status = 404, description = "Sensor nicht gefunden", body = ErrorBody),
    )
)]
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

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateSensor {
    device_id: i64,
    name: String,
    /// Einer der Typen aus `GET /sensor-types`, z.B. `ping`
    sensor_type: String,
    /// Konfiguration des Sensortyps, siehe `GET /sensor-types`
    #[serde(default = "empty_object")]
    #[schema(value_type = Object)]
    config: Value,
    #[schema(value_type = Option<SettingsPatch>)]
    settings: Option<Value>,
    /// 1 (tief) bis 5 (hoch), Standard 3; sortiert die Problemliste
    priority: Option<i16>,
}

pub(super) fn empty_object() -> Value {
    json!({})
}

/// Sensor anlegen
///
/// Welche Felder `config` je Sensortyp kennt, liefert `GET /sensor-types`.
#[utoipa::path(
    post,
    path = "/sensors",
    tag = "Sensoren",
    request_body = CreateSensor,
    responses(
        (status = 201, description = "Der neue Sensor", body = Sensor),
        (status = 400, description = "Unbekannter Sensortyp oder ungültige Konfiguration", body = ErrorBody),
        (status = 409, description = "Auf dem Gerät gibt es den Namen schon, oder das Gerät existiert nicht", body = ErrorBody),
    )
)]
pub async fn create_sensor(
    State(st): State<AppState>,
    Extension(c): Extension<Caller>,
    Json(mut b): Json<CreateSensor>,
) -> ApiResult<(StatusCode, Json<Sensor>)> {
    non_empty(&b.name, "name")?;
    validate_settings(&b.settings)?;
    reject_masked_config(&b.config)?;
    crate::sensors::prepare(&b.sensor_type, &mut b.config, None);
    crate::sensors::validate(&b.sensor_type, &b.config).map_err(ApiError::bad)?;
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

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateSensor {
    name: Option<String>,
    /// Sensor auf ein anderes Gerät verschieben (Messdaten und Verlauf bleiben erhalten)
    device_id: Option<i64>,
    /// Ersetzt die Config vollständig.
    #[schema(value_type = Option<Object>)]
    config: Option<Value>,
    #[schema(value_type = Option<SettingsPatch>)]
    settings: Option<Value>,
    priority: Option<i16>,
}

/// Sensor ändern oder verschieben
///
/// Nur die gesendeten Felder ändern sich. `config` wird als Ganzes ersetzt, `settings` wird zusammengeführt.
#[utoipa::path(
    patch,
    path = "/sensors/{id}",
    tag = "Sensoren",
    params(("id" = i64, Path, description = "ID des Sensors")),
    request_body = UpdateSensor,
    responses(
        (status = 200, description = "Der geänderte Sensor", body = Sensor),
        (status = 400, description = "Ungültige Angaben, unbekanntes Gerät oder zyklische Abhängigkeit", body = ErrorBody),
        (status = 404, description = "Sensor nicht gefunden", body = ErrorBody),
        (status = 409, description = "Auf dem Gerät gibt es den Namen schon", body = ErrorBody),
    )
)]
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
        crate::sensors::prepare(&t, cfg, Some(&stored));
        crate::sensors::validate(&t, cfg).map_err(ApiError::bad)?;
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

/// Sensor löschen
///
/// Die Messdaten des Sensors werden danach im Hintergrund entfernt.
#[utoipa::path(
    delete,
    path = "/sensors/{id}",
    tag = "Sensoren",
    params(("id" = i64, Path, description = "ID des Sensors")),
    responses(
        (status = 204, description = "Gelöscht"),
        (status = 404, description = "Sensor nicht gefunden", body = ErrorBody),
    )
)]
pub async fn delete_sensor(State(st): State<AppState>, Extension(c): Extension<Caller>, Path(id): Path<i64>) -> ApiResult<StatusCode> {
    let r = sqlx::query("DELETE FROM sensors WHERE id = $1").bind(id).execute(&st.pool).await?;
    if r.rows_affected() == 0 {
        return Err(ApiError::not_found("Sensor"));
    }
    audit(&st.pool, &c, "delete", "sensor", Some(id), Value::Null).await;
    st.engine.request_reload();
    Ok(StatusCode::NO_CONTENT)
}

/// Sensor sofort prüfen
///
/// Löst eine Prüfung ausserhalb des Takts aus; das Ergebnis steht kurz danach im Sensor.
#[utoipa::path(
    post,
    path = "/sensors/{id}/check-now",
    tag = "Sensoren",
    params(("id" = i64, Path, description = "ID des Sensors")),
    responses(
        (status = 202, description = "Prüfung ausgelöst"),
        (status = 404, description = "Sensor nicht gefunden oder noch nicht geladen", body = ErrorBody),
    )
)]
pub async fn check_now(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<StatusCode> {
    if st.engine.check_now(id) { Ok(StatusCode::ACCEPTED) } else { Err(ApiError::not_found("Sensor")) }
}

#[derive(Deserialize, Default, ToSchema)]
pub struct AckReq {
    /// Notiz zur Bestätigung
    message: Option<String>,
}

/// Ausfall bestätigen
///
/// Setzt einen Sensor von `down` auf `down_ack`. Die Bestätigung gilt, bis der Sensor den Status wechselt.
#[utoipa::path(
    post,
    path = "/sensors/{id}/acknowledge",
    tag = "Sensoren",
    params(("id" = i64, Path, description = "ID des Sensors")),
    request_body(content = Option<AckReq>, description = "Optional; ein leerer Body bestätigt ohne Meldung"),
    responses(
        (status = 200, description = "Der Sensor im Status `down_ack`", body = Sensor),
        (status = 404, description = "Sensor nicht gefunden", body = ErrorBody),
        (status = 409, description = "Der Sensor ist nicht `down`", body = ErrorBody),
    )
)]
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

/// Verfügbare Sensortypen
///
/// Beschreibt jeden Typ, seine Kanäle und die Felder seiner `config`.
#[utoipa::path(
    get,
    path = "/sensor-types",
    tag = "Sensoren",
    responses((status = 200, description = "Alle Sensortypen", body = Vec<SensorTypeInfo>))
)]
pub async fn sensor_types() -> Json<Value> {
    Json(crate::sensors::catalog())
}

/// Ein Eintrag von `GET /sensor-types`
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)] // beschreibt die Antwort; der Katalog selbst entsteht in `sensors::catalog`
pub struct SensorTypeInfo {
    /// Wert für `sensor_type`
    #[serde(rename = "type")]
    sensor_type: String,
    /// Was der Typ prüft und welche Kanäle er liefert
    description: String,
    /// Felder der `config` mit einer kurzen Erklärung
    config: HashMap<String, String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Der Katalog wird frei gebaut; die Beschreibung der Antwort muss dazu passen.
    #[test]
    fn katalog_passt_zur_beschreibung() {
        let types: Vec<SensorTypeInfo> = serde_json::from_value(crate::sensors::catalog()).unwrap();
        assert!(types.iter().any(|t| t.sensor_type == "ping"));
        assert!(types.iter().all(|t| !t.description.is_empty()));
    }
}
