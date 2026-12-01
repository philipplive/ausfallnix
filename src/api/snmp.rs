//! SNMP-Discovery pro Gerät: Systeminfo, Interfaces, Speicher, Walk und automatisches Anlegen von Sensoren.

use std::collections::HashSet;

use axum::Json;
use axum::extract::{Extension, Path, Query, State};
use axum::http::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{ApiError, ApiResult, AppState, Caller, audit, json_or_default};
use crate::engine::topology;
use crate::models::Settings;
use crate::sensors::snmp::{self, Client, Creds};

async fn device_client(st: &AppState, id: i64) -> ApiResult<Client> {
    let topo = st.engine.topology();
    let (host, settings): (String, Settings) = match topo.devices.get(&id) {
        Some(d) => d.clone(),
        // Gerät eben erst angelegt und noch nicht in der Topologie
        None => {
            let mut conn = st.pool.acquire().await?;
            topology::load(&mut conn).await?.devices.remove(&id).ok_or(ApiError::not_found("device"))?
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

pub async fn system(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    let mut c = device_client(&st, id).await?;
    Ok(Json(snmp::system_info(&mut c).await.map_err(upstream)?))
}

pub async fn interfaces(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    let mut c = device_client(&st, id).await?;
    Ok(Json(json!(snmp::interfaces(&mut c).await.map_err(upstream)?)))
}

pub async fn storage(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    let mut c = device_client(&st, id).await?;
    Ok(Json(json!(snmp::storages(&mut c).await.map_err(upstream)?)))
}

#[derive(Deserialize)]
pub struct WalkQuery {
    oid: String,
    limit: Option<usize>,
}

pub async fn walk(State(st): State<AppState>, Path(id): Path<i64>, Query(q): Query<WalkQuery>) -> ApiResult<Json<Value>> {
    let base = snmp::parse_oid(&q.oid).map_err(ApiError::bad)?;
    let mut c = device_client(&st, id).await?;
    let mut rows = c.walk(&base, q.limit.unwrap_or(500).clamp(1, 10_000)).await.map_err(upstream)?;
    // Skalarer OID (z.B. ...1.3.0): Walk liefert nichts darunter -> GET
    if rows.is_empty() {
        rows = c.get(&[base]).await.map_err(upstream)?;
    }
    let out: Vec<Value> = rows.into_iter().map(|(o, v)| json!({ "oid": snmp::oid_string(&o), "value": v })).collect();
    Ok(Json(json!(out)))
}

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AutoReq {
    traffic: bool,
    /// nur Interfaces mit ifOperStatus = up
    only_up: bool,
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
pub async fn auto_sensors(
    State(st): State<AppState>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
    body: axum::body::Bytes,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let req: AutoReq = json_or_default(&body)?;
    let mut c = device_client(&st, id).await?;

    let mut wanted: Vec<(String, &str, Value)> = Vec::new();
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
            created.push(json!({ "id": sid, "name": name, "sensor_type": sensor_type, "config": config }));
        }
    }
    tx.commit().await?;
    audit(&st.pool, &caller, "snmp_auto_sensors", "device", Some(id), json!({ "created": created.len() })).await;
    st.engine.request_reload();
    Ok((StatusCode::CREATED, Json(json!({ "created": created }))))
}
