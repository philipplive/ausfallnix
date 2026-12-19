//! Import (idempotent, deklarativ)

use super::*;

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ImportReq {
    /// Gruppe, unter der importiert wird (Standard: Root-Gruppe)
    parent_group_id: Option<i64>,
    groups: Vec<ImportGroup>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ImportGroup {
    name: String,
    #[schema(value_type = Option<SettingsPatch>)]
    settings: Option<Value>,
    #[serde(default)]
    #[schema(no_recursion)]
    groups: Vec<ImportGroup>,
    #[serde(default)]
    devices: Vec<ImportDevice>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ImportDevice {
    name: String,
    host: String,
    #[schema(value_type = Option<SettingsPatch>)]
    settings: Option<Value>,
    #[serde(default)]
    tags: Vec<String>,
    /// Name eines der Sensoren dieses Geräts
    master_sensor: Option<String>,
    #[serde(default)]
    sensors: Vec<ImportSensor>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ImportSensor {
    name: String,
    sensor_type: String,
    #[serde(default = "empty_object")]
    #[schema(value_type = Object)]
    config: Value,
    #[schema(value_type = Option<SettingsPatch>)]
    settings: Option<Value>,
    priority: Option<i16>,
}

#[derive(Default, Serialize, ToSchema)]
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
            crate::sensors::prepare(&s.sensor_type, &mut cfg, None);
            crate::sensors::validate(&s.sensor_type, &cfg)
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

/// Gruppen, Geräte und Sensoren importieren
///
/// Deklarativ und wiederholbar: Objekte werden über ihren Namen innerhalb der Ebene erkannt, vorhandene
/// aktualisiert, fehlende angelegt. Gelöscht wird nichts. Der ganze Import läuft in einer Transaktion.
#[utoipa::path(
    post,
    path = "/import",
    tag = "Übersicht",
    request_body = ImportReq,
    responses(
        (status = 200, description = "Was angelegt und was aktualisiert wurde", body = ImportStats),
        (status = 400, description = "Ungültige Angaben, doppelte Namen oder zyklische Abhängigkeit", body = ErrorBody),
        (status = 404, description = "`parent_group_id` nicht gefunden", body = ErrorBody),
    )
)]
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
                crate::sensors::prepare(&s.sensor_type, &mut config, existing.as_ref().map(|(_, c)| c));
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
