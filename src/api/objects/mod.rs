//! Gruppen, Geräte, Sensoren, Kanäle, Pausen, Tags, Abhängigkeiten, Baum und Import.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Extension, Path, Query, State};
use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use utoipa::{IntoParams, ToSchema};

use super::{ApiError, ApiResult, AppState, Caller, ErrorBody, audit, ensure_object, json_or_default};
use crate::engine::{LiveState, topology};
use crate::models::{ObjectKind, Patch, SettingsPatch, Status};
use crate::sensors::Limits;

fn validate_settings(v: &Option<Value>) -> ApiResult<()> {
    if let Some(v) = v {
        SettingsPatch::validate(v).map_err(ApiError::bad)?;
    }
    Ok(())
}

/// Formulare schicken maskierte SNMP-Geheimnisse (`********`) unverändert zurück.
/// Diese werden durch den gespeicherten Wert derselben Ebene ersetzt, damit ein PATCH
/// (der das `snmp`-Objekt der Ebene komplett ersetzt) keine Passwörter verliert.
async fn restore_secrets(pool: &PgPool, kind: ObjectKind, id: i64, settings: &mut Option<Value>) -> ApiResult<()> {
    let Some(snmp) = settings.as_mut().and_then(|s| s.get_mut("snmp")).and_then(Value::as_object_mut) else {
        return Ok(());
    };
    let masked: Vec<String> = snmp
        .iter()
        .filter(|(_, v)| v.as_str() == Some(crate::models::SECRET_MASK))
        .map(|(k, _)| k.clone())
        .collect();
    if masked.is_empty() {
        return Ok(());
    }
    let current: Option<Value> = sqlx::query_scalar(&format!("SELECT settings->'snmp' FROM {} WHERE id = $1", kind.table()))
        .bind(id)
        .fetch_optional(pool)
        .await?
        .flatten();
    for k in masked {
        match current.as_ref().and_then(|c| c.get(&k)).filter(|v| v.is_string()) {
            Some(v) => {
                snmp.insert(k, v.clone());
            }
            None => return Err(ApiError::bad(format!("snmp.{k}: kein gespeicherter Wert vorhanden; bitte den echten Wert senden"))),
        }
    }
    Ok(())
}

/// Lehnt die Maske als Passwort ab (beim Anlegen gibt es keinen gespeicherten Wert).
fn reject_masked_config(config: &Value) -> ApiResult<()> {
    crate::models::unmask_config(&mut config.clone(), None).map_err(ApiError::bad)
}

fn non_empty(name: &str, field: &str) -> ApiResult<()> {
    if name.trim().is_empty() {
        return Err(ApiError::bad(format!("{field} darf nicht leer sein")));
    }
    Ok(())
}

async fn root_group(pool: &PgPool) -> ApiResult<i64> {
    Ok(sqlx::query_scalar("SELECT id FROM groups WHERE parent_id IS NULL").fetch_one(pool).await?)
}

/// Prüft, ob der effektive Abhängigkeitsgraph nach einer Änderung (in `conn`, uncommitted) zyklenfrei ist.
async fn check_cycles(conn: &mut PgConnection) -> ApiResult<()> {
    let topo = topology::load(conn).await?;
    if let Some(cycle) = topo.find_cycle() {
        return Err(ApiError::bad(format!("Zyklische Abhängigkeit zwischen den Sensoren {cycle:?}")));
    }
    Ok(())
}

mod groups;
mod devices;
mod sensors;
mod channels;
mod pause;
mod tags;
mod dependencies;
mod tree;
mod import;
mod per_kind;

pub use groups::*;
pub use devices::*;
pub use sensors::*;
pub use channels::*;
pub use pause::*;
pub use tags::*;
pub use dependencies::*;
pub use tree::*;
pub use import::*;
pub use per_kind::*;
