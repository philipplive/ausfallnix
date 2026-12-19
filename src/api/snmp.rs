//! SNMP-Discovery pro Gerät: Systeminfo, Interfaces, Speicher, Walk und automatisches Anlegen von Sensoren.

use std::collections::HashSet;

use axum::Json;
use axum::extract::{Extension, Path, Query, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::{IntoParams, ToSchema};

use super::{ApiError, ApiResult, AppState, Caller, ErrorBody, audit, json_or_default};
use crate::engine::topology;
use crate::models::Settings;
use crate::sensors::snmp::{self, Client, Creds, InterfaceInfo, StorageInfo, SystemInfo, Val};

async fn device_client(st: &AppState, id: i64) -> ApiResult<Client> {
    let topo = st.engine.topology();
    let (host, settings): (String, Settings) = match topo.devices.get(&id) {
        Some(d) => d.clone(),
        // Gerät eben erst angelegt und noch nicht in der Topologie
        None => {
            let mut conn = st.pool.acquire().await?;
            topology::load(&mut conn).await?.devices.remove(&id).ok_or(ApiError::not_found("Gerät"))?
        }
    };
    let creds = Creds::from_settings(&settings.snmp).map_err(ApiError::bad)?;
    Client::connect(&host, &creds, settings.timeout)
        .await
        .map_err(|e| ApiError(StatusCode::BAD_GATEWAY, e))
}

fn upstream(e: String) -> ApiError {
    ApiError(StatusCode::BAD_GATEWAY, e)
}

/// SNMP: Systeminformationen des Geräts
#[utoipa::path(
    get,
    path = "/devices/{id}/snmp/system",
    tag = "SNMP",
    params(("id" = i64, Path, description = "ID des Geräts")),
    responses(
        (status = 200, description = "sysDescr, sysName, Standort und Uptime des Agenten", body = SystemInfo),
        (status = 400, description = "SNMP-Zugangsdaten fehlen oder sind ungültig", body = ErrorBody),
        (status = 404, description = "Gerät nicht gefunden", body = ErrorBody),
        (status = 502, description = "Das Gerät antwortet nicht oder lehnt die Abfrage ab", body = ErrorBody),
    )
)]
pub async fn system(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Json<SystemInfo>> {
    let mut c = device_client(&st, id).await?;
    Ok(Json(snmp::system_info(&mut c).await.map_err(upstream)?))
}

/// SNMP: Interfaces des Geräts
#[utoipa::path(
    get,
    path = "/devices/{id}/snmp/interfaces",
    tag = "SNMP",
    params(("id" = i64, Path, description = "ID des Geräts")),
    responses(
        (status = 200, description = "Interfaces aus ifTable und ifXTable, sortiert nach ifIndex", body = Vec<InterfaceInfo>),
        (status = 400, description = "SNMP-Zugangsdaten fehlen oder sind ungültig", body = ErrorBody),
        (status = 404, description = "Gerät nicht gefunden", body = ErrorBody),
        (status = 502, description = "Das Gerät antwortet nicht oder lehnt die Abfrage ab", body = ErrorBody),
    )
)]
pub async fn interfaces(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Json<Vec<InterfaceInfo>>> {
    let mut c = device_client(&st, id).await?;
    Ok(Json(snmp::interfaces(&mut c).await.map_err(upstream)?))
}

/// SNMP: Speicher und Laufwerke des Geräts
#[utoipa::path(
    get,
    path = "/devices/{id}/snmp/storage",
    tag = "SNMP",
    params(("id" = i64, Path, description = "ID des Geräts")),
    responses(
        (status = 200, description = "Einträge aus hrStorageTable", body = Vec<StorageInfo>),
        (status = 400, description = "SNMP-Zugangsdaten fehlen oder sind ungültig", body = ErrorBody),
        (status = 404, description = "Gerät nicht gefunden", body = ErrorBody),
        (status = 502, description = "Das Gerät antwortet nicht oder lehnt die Abfrage ab", body = ErrorBody),
    )
)]
pub async fn storage(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Json<Vec<StorageInfo>>> {
    let mut c = device_client(&st, id).await?;
    Ok(Json(snmp::storages(&mut c).await.map_err(upstream)?))
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct WalkQuery {
    /// Start-OID in Punktschreibweise, z.B. `1.3.6.1.2.1.1`
    oid: String,
    /// Höchstzahl Werte, 1 bis 10000 (Standard 500)
    limit: Option<usize>,
}

#[derive(Serialize, ToSchema)]
pub struct WalkRow {
    oid: String,
    value: Val,
}

/// Ein von `auto-sensors` angelegter Sensor
#[derive(Serialize, ToSchema)]
pub struct CreatedSensor {
    id: i64,
    name: String,
    sensor_type: &'static str,
    #[schema(value_type = Object)]
    config: Value,
}

#[derive(Serialize, ToSchema)]
pub struct AutoSensors {
    created: Vec<CreatedSensor>,
}

/// SNMP: Walk ab einer OID
///
/// Liefert alle Werte unter der OID. Ist sie ein einzelner Wert (z.B. `…1.3.0`), kommt genau dieser zurück.
#[utoipa::path(
    get,
    path = "/devices/{id}/snmp/walk",
    tag = "SNMP",
    params(("id" = i64, Path, description = "ID des Geräts"), WalkQuery),
    responses(
        (status = 200, description = "OIDs mit Wert", body = Vec<WalkRow>),
        (status = 400, description = "Ungültige OID, oder SNMP-Zugangsdaten fehlen", body = ErrorBody),
        (status = 404, description = "Gerät nicht gefunden", body = ErrorBody),
        (status = 502, description = "Das Gerät antwortet nicht oder lehnt die Abfrage ab", body = ErrorBody),
    )
)]
pub async fn walk(State(st): State<AppState>, Path(id): Path<i64>, Query(q): Query<WalkQuery>) -> ApiResult<Json<Vec<WalkRow>>> {
    let base = snmp::parse_oid(&q.oid).map_err(ApiError::bad)?;
    let mut c = device_client(&st, id).await?;
    let mut rows = c.walk(&base, q.limit.unwrap_or(500).clamp(1, 10_000)).await.map_err(upstream)?;
    // Skalarer OID (z.B. ...1.3.0): Walk liefert nichts darunter -> GET
    if rows.is_empty() {
        rows = c.get(&[base]).await.map_err(upstream)?;
    }
    Ok(Json(rows.into_iter().map(|(o, v)| WalkRow { oid: snmp::oid_string(&o), value: v }).collect()))
}

/// Welche Sensoren angelegt werden; alle Felder sind standardmässig `true`.
#[derive(Deserialize, ToSchema)]
#[serde(default, deny_unknown_fields)]
pub struct AutoReq {
    /// Ein Traffic-Sensor pro Interface
    traffic: bool,
    /// nur Interfaces mit ifOperStatus = up
    only_up: bool,
    /// Ein Sensor pro Laufwerk und für den Arbeitsspeicher
    storage: bool,
    cpu: bool,
    uptime: bool,
}

impl Default for AutoReq {
    fn default() -> Self {
        Self { traffic: true, only_up: true, storage: true, cpu: true, uptime: true }
    }
}

/// Legt Standard-SNMP-Sensoren für ein Gerät an (nur solche, deren Name noch nicht existiert).
#[utoipa::path(
    post,
    path = "/devices/{id}/snmp/auto-sensors",
    tag = "SNMP",
    summary = "SNMP: Standard-Sensoren anlegen",
    description = "Fragt das Gerät ab und legt Sensoren für Uptime, CPU, Interfaces und Speicher an. Sensoren, deren Name \
                   auf dem Gerät schon existiert, bleiben unverändert.",
    params(("id" = i64, Path, description = "ID des Geräts")),
    request_body(content = Option<AutoReq>, description = "Optional; ein leerer Body legt alle Arten an"),
    responses(
        (status = 201, description = "Die neu angelegten Sensoren (leer, wenn es alle schon gab)", body = AutoSensors),
        (status = 400, description = "SNMP-Zugangsdaten fehlen oder sind ungültig", body = ErrorBody),
        (status = 404, description = "Gerät nicht gefunden", body = ErrorBody),
        (status = 502, description = "Das Gerät antwortet nicht oder lehnt die Abfrage ab", body = ErrorBody),
    )
)]
pub async fn auto_sensors(
    State(st): State<AppState>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
    body: axum::body::Bytes,
) -> ApiResult<(StatusCode, Json<AutoSensors>)> {
    let req: AutoReq = json_or_default(&body)?;
    let mut c = device_client(&st, id).await?;

    let mut wanted: Vec<(String, &'static str, Value)> = Vec::new();
    if req.uptime {
        wanted.push(("SNMP Uptime".into(), "snmp_uptime", json!({})));
    }
    if req.cpu {
        wanted.push(("SNMP CPU".into(), "snmp_cpu", json!({})));
    }
    if req.traffic {
        let ifs = snmp::interfaces(&mut c).await.map_err(upstream)?;
        // Namen müssen eindeutig sein, sonst über den ifIndex identifizieren
        let mut seen = HashSet::new();
        let dupes: HashSet<String> = ifs
            .iter()
            .map(|i| if i.name.is_empty() { i.descr.clone() } else { i.name.clone() })
            .filter(|n| !seen.insert(n.clone()))
            .collect();
        for i in ifs {
            // 24 = softwareLoopback
            if i.if_type == Some(24) || (req.only_up && i.oper_status != Some(1)) {
                continue;
            }
            let name = if i.name.is_empty() { i.descr.clone() } else { i.name.clone() };
            let config = if name.is_empty() || dupes.contains(&name) {
                json!({ "if_index": i.if_index })
            } else {
                json!({ "interface": name })
            };
            // Doppelte Interface-Namen bekommen den ifIndex in den Sensornamen (Namen sind pro Gerät eindeutig)
            let label = if name.is_empty() {
                format!("#{}", i.if_index)
            } else if dupes.contains(&name) {
                format!("{name} (#{})", i.if_index)
            } else {
                name
            };
            wanted.push((format!("Traffic {label}"), "snmp_traffic", config));
        }
    }
    if req.storage {
        for s in snmp::storages(&mut c).await.unwrap_or_default() {
            // Pseudo-Dateisysteme und Container-Bind-Mounts auslassen
            let pseudo = ["/proc", "/sys", "/dev", "/run", "/etc/"].iter().any(|p| s.descr.starts_with(p));
            if matches!(s.storage_type.as_str(), "fixed_disk" | "ram") && s.total_bytes > 0.0 && !pseudo {
                wanted.push((format!("Speicher {}", s.descr), "snmp_storage", json!({ "storage": s.descr })));
            }
        }
    }

    let mut existing: HashSet<String> = sqlx::query_scalar("SELECT name FROM sensors WHERE device_id = $1")
        .bind(id)
        .fetch_all(&st.pool)
        .await?
        .into_iter()
        .collect();
    let mut created = Vec::new();
    let mut tx = st.pool.begin().await?;
    for (name, sensor_type, config) in wanted {
        if !existing.insert(name.clone()) {
            continue;
        }
        // ON CONFLICT: gleichzeitig angelegt (z.B. Discovery doppelt ausgelöst)
        let sid: Option<i64> = sqlx::query_scalar(
            "INSERT INTO sensors (device_id, name, sensor_type, config) VALUES ($1, $2, $3, $4)
             ON CONFLICT (device_id, name) DO NOTHING RETURNING id",
        )
        .bind(id)
        .bind(&name)
        .bind(sensor_type)
        .bind(&config)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(sid) = sid {
            created.push(CreatedSensor { id: sid, name, sensor_type, config });
        }
    }
    tx.commit().await?;
    audit(&st.pool, &caller, "snmp_auto_sensors", "device", Some(id), json!({ "created": created.len() })).await;
    st.engine.request_reload();
    Ok((StatusCode::CREATED, Json(AutoSensors { created })))
}
