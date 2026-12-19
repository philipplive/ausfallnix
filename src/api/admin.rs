//! API-Keys, Wartungsfenster, Benachrichtigungen, Audit-Log.

use axum::Json;
use axum::extract::{Extension, Path, Query, State};
use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use utoipa::{IntoParams, ToSchema};

use super::auth::Role;
use super::{ApiError, ApiResult, AppState, Caller, ErrorBody, audit, ensure_object};
use crate::engine::topology::Target;
use crate::models::{ObjectKind, Status};

// ---------------------------------------------------------------
// API-Keys
// ---------------------------------------------------------------

#[derive(Serialize, sqlx::FromRow, ToSchema)]
pub struct ApiKey {
    id: i64,
    name: String,
    /// Anfang des Keys, zum Wiedererkennen
    prefix: String,
    #[schema(value_type = Role)]
    role: String,
    /// Kompatibilität: `role = 'read'`
    read_only: bool,
    expires_at: Option<DateTime<Utc>>,
    last_used_at: Option<DateTime<Utc>>,
    created_at: DateTime<Utc>,
    revoked_at: Option<DateTime<Utc>>,
    /// Aktive Logins in der Weboberfläche
    sessions: i64,
}

/// API-Keys auflisten
///
/// Auch widerrufene; den Key selbst zeigt die Liste nie, nur seinen Anfang (`prefix`).
#[utoipa::path(
    get,
    path = "/api-keys",
    tag = "API-Keys",
    responses((status = 200, description = "Alle Keys, aktive zuerst", body = Vec<ApiKey>))
)]
pub async fn list_keys(State(st): State<AppState>) -> ApiResult<Json<Vec<ApiKey>>> {
    let rows = sqlx::query_as(
        "SELECT id, name, prefix, role, role = 'read' AS read_only, expires_at, last_used_at, created_at, revoked_at,
                (SELECT count(*) FROM ui_sessions s WHERE s.api_key_id = k.id AND s.expires_at > now()) AS sessions
         FROM api_keys k ORDER BY revoked_at IS NOT NULL, id",
    )
    .fetch_all(&st.pool)
    .await?;
    Ok(Json(rows))
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateKey {
    name: String,
    /// `read`, `write` oder `admin` (Standard: `write`)
    role: Option<Role>,
    /// Veraltet, entspricht `role: "read"`
    #[schema(deprecated)]
    read_only: Option<bool>,
    /// Ablauf des Keys (Standard: läuft nicht ab)
    expires_at: Option<DateTime<Utc>>,
}

#[derive(Serialize, ToSchema)]
pub struct CreatedKey {
    id: i64,
    name: String,
    role: Role,
    /// Der Key im Klartext; wird nur hier angezeigt
    #[schema(example = "ax_3f9c…")]
    token: String,
    note: &'static str,
}

/// API-Key erstellen
///
/// Der Key steht nur in dieser Antwort (`token`); gespeichert wird sein Hash.
#[utoipa::path(
    post,
    path = "/api-keys",
    tag = "API-Keys",
    request_body = CreateKey,
    responses(
        (status = 201, description = "Der neue Key mit dem Token im Klartext", body = CreatedKey),
        (status = 400, description = "Ungültige Angaben", body = ErrorBody),
        (status = 409, description = "Es gibt schon einen aktiven Key mit diesem Namen", body = ErrorBody),
    )
)]
pub async fn create_key(
    State(st): State<AppState>,
    Extension(c): Extension<Caller>,
    Json(b): Json<CreateKey>,
) -> ApiResult<(StatusCode, Json<CreatedKey>)> {
    let name = b.name.trim();
    if name.is_empty() {
        return Err(ApiError::bad("name darf nicht leer sein"));
    }
    let role = match (b.role, b.read_only) {
        (Some(r), Some(true)) if r != Role::Read => return Err(ApiError::bad("read_only: true widerspricht der Rolle")),
        (Some(r), _) => r,
        (None, Some(true)) => Role::Read,
        (None, _) => Role::Write,
    };
    if b.expires_at.is_some_and(|t| t <= Utc::now()) {
        return Err(ApiError::bad("expires_at muss in der Zukunft liegen"));
    }
    let token = format!("ax_{}", hex::encode(rand::random::<[u8; 32]>()));
    let hash = Sha256::digest(token.as_bytes()).to_vec();
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO api_keys (name, key_hash, prefix, role, expires_at) VALUES ($1, $2, $3, $4, $5) RETURNING id",
    )
    .bind(name)
    .bind(hash)
    .bind(&token[..10])
    .bind(role.as_str())
    .bind(b.expires_at)
    .fetch_one(&st.pool)
    .await?;
    audit(&st.pool, &c, "create", "api_key", Some(id), json!({ "name": name, "role": role.as_str(), "expires_at": b.expires_at })).await;
    Ok((
        StatusCode::CREATED,
        Json(CreatedKey { id, name: name.to_string(), role, token, note: "Der Token wird nur einmal angezeigt" }),
    ))
}

/// Widerruft einen Key und beendet seine UI-Sessions. Der letzte aktive Admin-Key kann nicht widerrufen werden.
#[utoipa::path(
    delete,
    path = "/api-keys/{id}",
    tag = "API-Keys",
    summary = "API-Key widerrufen",
    params(("id" = i64, Path, description = "ID des Keys")),
    responses(
        (status = 204, description = "Widerrufen; gilt sofort"),
        (status = 404, description = "Kein aktiver Key mit dieser ID", body = ErrorBody),
        (status = 409, description = "Der letzte aktive Admin-Key lässt sich nicht widerrufen", body = ErrorBody),
    )
)]
pub async fn revoke_key(State(st): State<AppState>, Extension(c): Extension<Caller>, Path(id): Path<i64>) -> ApiResult<StatusCode> {
    let mut tx = st.pool.begin().await?;
    // Sperre gegen zwei gleichzeitige Widerrufe der letzten beiden Admin-Keys
    sqlx::query("LOCK TABLE api_keys IN SHARE ROW EXCLUSIVE MODE").execute(&mut *tx).await?;
    let role: Option<String> = sqlx::query_scalar("SELECT role FROM api_keys WHERE id = $1 AND revoked_at IS NULL")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
    let Some(role) = role else {
        return Err(ApiError::not_found("Aktiver API-Key"));
    };
    if role == "admin" {
        let others: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM api_keys WHERE id <> $1 AND role = 'admin' AND revoked_at IS NULL
                            AND (expires_at IS NULL OR expires_at > now()))",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
        if !others {
            return Err(ApiError::conflict("Das ist der letzte aktive Admin-Key; zuerst einen weiteren Admin-Key erstellen"));
        }
    }
    sqlx::query("UPDATE api_keys SET revoked_at = now() WHERE id = $1").bind(id).execute(&mut *tx).await?;
    sqlx::query("DELETE FROM ui_sessions WHERE api_key_id = $1").bind(id).execute(&mut *tx).await?;
    tx.commit().await?;
    // Der Widerruf gilt sofort, nicht erst nach Ablauf des Auth-Caches
    st.auth_cache.clear();
    audit(&st.pool, &c, "revoke", "api_key", Some(id), Value::Null).await;
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------
// Wartungsfenster
// ---------------------------------------------------------------

#[derive(Serialize, sqlx::FromRow, ToSchema)]
pub struct Maintenance {
    id: i64,
    #[schema(value_type = ObjectKind)]
    object_kind: String,
    object_id: i64,
    starts_at: DateTime<Utc>,
    ends_at: DateTime<Utc>,
    reason: Option<String>,
}

#[derive(Deserialize, Default, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct MaintenanceFilter {
    #[param(inline)]
    object_kind: Option<ObjectKind>,
    object_id: Option<i64>,
    /// nur laufende und zukünftige
    #[serde(default)]
    upcoming: bool,
}

/// Wartungsfenster auflisten
#[utoipa::path(
    get,
    path = "/maintenance",
    tag = "Wartung",
    params(MaintenanceFilter),
    responses((status = 200, description = "Wartungsfenster, das späteste zuerst", body = Vec<Maintenance>))
)]
pub async fn list_maintenance(State(st): State<AppState>, Query(f): Query<MaintenanceFilter>) -> ApiResult<Json<Vec<Maintenance>>> {
    let rows = sqlx::query_as(
        "SELECT id, object_kind::text AS object_kind, object_id, starts_at, ends_at, reason FROM maintenance_windows
         WHERE ($1::text IS NULL OR object_kind::text = $1) AND ($2::bigint IS NULL OR object_id = $2)
           AND (NOT $3 OR ends_at > now())
         ORDER BY starts_at DESC",
    )
    .bind(f.object_kind.map(|k| k.as_str()))
    .bind(f.object_id)
    .bind(f.upcoming)
    .fetch_all(&st.pool)
    .await?;
    Ok(Json(rows))
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateMaintenance {
    object_kind: ObjectKind,
    object_id: i64,
    starts_at: DateTime<Utc>,
    ends_at: DateTime<Utc>,
    reason: Option<String>,
}

/// Wartungsfenster anlegen
///
/// Zwischen `starts_at` und `ends_at` ist das Objekt mit allem darunter pausiert.
#[utoipa::path(
    post,
    path = "/maintenance",
    tag = "Wartung",
    request_body = CreateMaintenance,
    responses(
        (status = 201, description = "Das neue Wartungsfenster", body = Maintenance),
        (status = 400, description = "`ends_at` liegt nicht nach `starts_at`", body = ErrorBody),
        (status = 404, description = "Objekt nicht gefunden", body = ErrorBody),
    )
)]
pub async fn create_maintenance(
    State(st): State<AppState>,
    Extension(c): Extension<Caller>,
    Json(b): Json<CreateMaintenance>,
) -> ApiResult<(StatusCode, Json<Maintenance>)> {
    ensure_object(&st.pool, b.object_kind, b.object_id).await?;
    if b.ends_at <= b.starts_at {
        return Err(ApiError::bad("ends_at muss nach starts_at liegen"));
    }
    let row: Maintenance = sqlx::query_as(
        "INSERT INTO maintenance_windows (object_kind, object_id, starts_at, ends_at, reason)
         VALUES ($1::object_kind, $2, $3, $4, $5)
         RETURNING id, object_kind::text AS object_kind, object_id, starts_at, ends_at, reason",
    )
    .bind(b.object_kind.as_str())
    .bind(b.object_id)
    .bind(b.starts_at)
    .bind(b.ends_at)
    .bind(&b.reason)
    .fetch_one(&st.pool)
    .await?;
    audit(&st.pool, &c, "create", "maintenance", Some(row.id), json!({ "object_kind": b.object_kind, "object_id": b.object_id })).await;
    st.engine.request_reload();
    Ok((StatusCode::CREATED, Json(row)))
}

/// Wartungsfenster löschen
#[utoipa::path(
    delete,
    path = "/maintenance/{id}",
    tag = "Wartung",
    params(("id" = i64, Path, description = "ID des Wartungsfensters")),
    responses(
        (status = 204, description = "Gelöscht"),
        (status = 404, description = "Wartungsfenster nicht gefunden", body = ErrorBody),
    )
)]
pub async fn delete_maintenance(State(st): State<AppState>, Extension(c): Extension<Caller>, Path(id): Path<i64>) -> ApiResult<StatusCode> {
    let r = sqlx::query("DELETE FROM maintenance_windows WHERE id = $1").bind(id).execute(&st.pool).await?;
    if r.rows_affected() == 0 {
        return Err(ApiError::not_found("Wartungsfenster"));
    }
    audit(&st.pool, &c, "delete", "maintenance", Some(id), Value::Null).await;
    st.engine.request_reload();
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------
// Benachrichtigungsziele
// ---------------------------------------------------------------

#[derive(Serialize, sqlx::FromRow, ToSchema)]
pub struct NotificationTarget {
    id: i64,
    name: String,
    /// Immer `webhook`
    kind: String,
    /// `{"url": "https://…", "headers": {"Authorization": "…"}}`
    #[schema(value_type = Object)]
    config: Value,
    enabled: bool,
}

/// Webhook-Config: `{"url": "https://…", "headers": {"Authorization": "Bearer …"}}`
fn validate_target(kind: &str, config: &Value) -> ApiResult<()> {
    if kind != "webhook" {
        return Err(ApiError::bad(format!("Unbekannte Art '{kind}' (nur 'webhook' wird unterstützt)")));
    }
    let obj = config.as_object().ok_or_else(|| ApiError::bad("config muss ein Objekt sein"))?;
    if let Some(k) = obj.keys().find(|k| !matches!(k.as_str(), "url" | "headers")) {
        return Err(ApiError::bad(format!("config.{k}: unbekanntes Feld (url, headers)")));
    }
    let url = obj.get("url").and_then(Value::as_str).ok_or_else(|| ApiError::bad("config.url ist erforderlich"))?;
    let parsed = reqwest::Url::parse(url.trim()).map_err(|e| ApiError::bad(format!("config.url: {e}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(ApiError::bad("config.url muss mit http:// oder https:// beginnen"));
    }
    match obj.get("headers") {
        None | Some(Value::Null) => {}
        Some(Value::Object(h)) => {
            for (k, v) in h {
                reqwest::header::HeaderName::from_bytes(k.as_bytes())
                    .map_err(|_| ApiError::bad(format!("config.headers: ungültiger Header-Name '{k}'")))?;
                let v = v.as_str().ok_or_else(|| ApiError::bad(format!("config.headers.{k} muss ein String sein")))?;
                reqwest::header::HeaderValue::from_str(v)
                    .map_err(|_| ApiError::bad(format!("config.headers.{k}: ungültiger Header-Wert")))?;
            }
        }
        Some(_) => return Err(ApiError::bad("config.headers muss ein Objekt sein")),
    }
    Ok(())
}

/// Header-Werte (z.B. `Authorization`) verlassen den Server nur maskiert; siehe `models::mask_config`.
fn masked(mut t: NotificationTarget) -> NotificationTarget {
    crate::models::mask_config(&mut t.config);
    t
}

/// Ziel mit unmaskierter Config (nur für den internen Gebrauch: Versand, Abgleich beim Ändern)
async fn fetch_target(st: &AppState, id: i64) -> ApiResult<NotificationTarget> {
    sqlx::query_as("SELECT id, name, kind, config, enabled FROM notification_targets WHERE id = $1")
        .bind(id)
        .fetch_optional(&st.pool)
        .await?
        .ok_or(ApiError::not_found("Webhook"))
}

/// Webhooks auflisten
#[utoipa::path(
    get,
    path = "/notification-targets",
    tag = "Benachrichtigungen",
    responses((status = 200, description = "Webhooks, sortiert nach Name; Header-Werte sind maskiert", body = Vec<NotificationTarget>))
)]
pub async fn list_targets(State(st): State<AppState>) -> ApiResult<Json<Vec<NotificationTarget>>> {
    let rows: Vec<NotificationTarget> =
        sqlx::query_as("SELECT id, name, kind, config, enabled FROM notification_targets ORDER BY name")
            .fetch_all(&st.pool)
            .await?;
    Ok(Json(rows.into_iter().map(masked).collect()))
}

/// Ein Webhook
#[utoipa::path(
    get,
    path = "/notification-targets/{id}",
    tag = "Benachrichtigungen",
    params(("id" = i64, Path, description = "ID des Webhooks")),
    responses(
        (status = 200, description = "Der Webhook; Header-Werte sind maskiert", body = NotificationTarget),
        (status = 404, description = "Webhook nicht gefunden", body = ErrorBody),
    )
)]
pub async fn get_target(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Json<NotificationTarget>> {
    Ok(Json(masked(fetch_target(&st, id).await?)))
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateTarget {
    name: String,
    /// Nur `webhook` (Standard)
    #[serde(default = "webhook")]
    kind: String,
    /// `{"url": "https://…", "headers": {"Authorization": "…"}}`; `headers` ist optional
    #[schema(value_type = Object)]
    config: Value,
    #[serde(default = "yes")]
    enabled: bool,
}

fn yes() -> bool {
    true
}

fn webhook() -> String {
    "webhook".into()
}

/// Webhook anlegen
///
/// Ausfallnix sendet jede Meldung als JSON per `POST` an die URL; Slack-kompatible Empfänger lesen daraus das Feld `text`.
#[utoipa::path(
    post,
    path = "/notification-targets",
    tag = "Benachrichtigungen",
    request_body = CreateTarget,
    responses(
        (status = 201, description = "Der neue Webhook", body = NotificationTarget),
        (status = 400, description = "Ungültige Angaben", body = ErrorBody),
        (status = 409, description = "Es gibt schon einen Webhook mit diesem Namen", body = ErrorBody),
    )
)]
pub async fn create_target(
    State(st): State<AppState>,
    Extension(c): Extension<Caller>,
    Json(b): Json<CreateTarget>,
) -> ApiResult<(StatusCode, Json<NotificationTarget>)> {
    if b.name.trim().is_empty() {
        return Err(ApiError::bad("name darf nicht leer sein"));
    }
    // Die Maske ist beim Anlegen kein gültiger Header-Wert
    crate::models::unmask_config(&mut b.config.clone(), None).map_err(ApiError::bad)?;
    validate_target(&b.kind, &b.config)?;
    let row: NotificationTarget = sqlx::query_as(
        "INSERT INTO notification_targets (name, kind, config, enabled) VALUES ($1, $2, $3, $4)
         RETURNING id, name, kind, config, enabled",
    )
    .bind(b.name.trim())
    .bind(&b.kind)
    .bind(&b.config)
    .bind(b.enabled)
    .fetch_one(&st.pool)
    .await?;
    audit(&st.pool, &c, "create", "notification_target", Some(row.id), json!({ "name": b.name, "kind": b.kind })).await;
    st.engine.request_reload();
    Ok((StatusCode::CREATED, Json(masked(row))))
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateTarget {
    name: Option<String>,
    #[schema(value_type = Option<Object>)]
    config: Option<Value>,
    enabled: Option<bool>,
}

/// Webhook ändern
///
/// Nur die gesendeten Felder ändern sich; `config` wird als Ganzes ersetzt.
#[utoipa::path(
    patch,
    path = "/notification-targets/{id}",
    tag = "Benachrichtigungen",
    params(("id" = i64, Path, description = "ID des Webhooks")),
    request_body = UpdateTarget,
    responses(
        (status = 200, description = "Der geänderte Webhook", body = NotificationTarget),
        (status = 400, description = "Ungültige Angaben", body = ErrorBody),
        (status = 404, description = "Webhook nicht gefunden", body = ErrorBody),
        (status = 409, description = "Es gibt schon einen Webhook mit diesem Namen", body = ErrorBody),
    )
)]
pub async fn update_target(
    State(st): State<AppState>,
    Extension(c): Extension<Caller>,
    Path(id): Path<i64>,
    Json(mut b): Json<UpdateTarget>,
) -> ApiResult<Json<NotificationTarget>> {
    let current = fetch_target(&st, id).await?;
    if b.name.as_deref().is_some_and(|n| n.trim().is_empty()) {
        return Err(ApiError::bad("name darf nicht leer sein"));
    }
    if let Some(cfg) = &mut b.config {
        // Maskiert zurückgeschickte Header-Werte behalten ihren gespeicherten Wert
        crate::models::unmask_config(cfg, Some(&current.config)).map_err(ApiError::bad)?;
        validate_target(&current.kind, cfg)?;
    }
    let row: NotificationTarget = sqlx::query_as(
        "UPDATE notification_targets SET name = coalesce($2, name), config = coalesce($3, config), enabled = coalesce($4, enabled)
         WHERE id = $1 RETURNING id, name, kind, config, enabled",
    )
    .bind(id)
    .bind(b.name.as_deref().map(str::trim))
    .bind(&b.config)
    .bind(b.enabled)
    .fetch_one(&st.pool)
    .await?;
    audit(&st.pool, &c, "update", "notification_target", Some(id), json!({ "name": b.name, "enabled": b.enabled })).await;
    st.engine.request_reload();
    Ok(Json(masked(row)))
}

/// Webhook löschen
///
/// Löscht auch die Regeln, die ihn verwenden.
#[utoipa::path(
    delete,
    path = "/notification-targets/{id}",
    tag = "Benachrichtigungen",
    params(("id" = i64, Path, description = "ID des Webhooks")),
    responses(
        (status = 204, description = "Gelöscht"),
        (status = 404, description = "Webhook nicht gefunden", body = ErrorBody),
    )
)]
pub async fn delete_target(State(st): State<AppState>, Extension(c): Extension<Caller>, Path(id): Path<i64>) -> ApiResult<StatusCode> {
    let r = sqlx::query("DELETE FROM notification_targets WHERE id = $1").bind(id).execute(&st.pool).await?;
    if r.rows_affected() == 0 {
        return Err(ApiError::not_found("Webhook"));
    }
    audit(&st.pool, &c, "delete", "notification_target", Some(id), Value::Null).await;
    st.engine.request_reload();
    Ok(StatusCode::NO_CONTENT)
}

/// Testmeldung an einen Webhook senden
///
/// Die Meldung hat denselben Aufbau wie eine echte, mit `event: "test"`. Der Versuch steht danach im Protokoll.
#[utoipa::path(
    post,
    path = "/notification-targets/{id}/test",
    tag = "Benachrichtigungen",
    params(("id" = i64, Path, description = "ID des Webhooks")),
    responses(
        (status = 200, description = "Ergebnis des Versands; auch ein Fehlschlag kommt mit 200", body = TestResult),
        (status = 404, description = "Webhook nicht gefunden", body = ErrorBody),
    )
)]
pub async fn test_target(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Json<TestResult>> {
    let t = fetch_target(&st, id).await?;
    let target = Target { id: t.id, name: t.name, kind: t.kind, config: t.config };
    // Gleicher Aufbau wie eine echte Meldung, damit der Test auch prüft, ob der Empfänger das Format annimmt
    let payload = json!({
        "event": "test",
        "text": "[TEST] Ausfallnix-Testbenachrichtigung",
        "sensor": { "id": 0, "name": "Test", "type": "test" },
        "device": { "id": 0, "name": "Ausfallnix", "host": "localhost" },
        "old_status": "up",
        "new_status": "down",
        "message": "Testbenachrichtigung",
        "time": Utc::now(),
    });
    match st.engine.send_notification(None, &target, None, payload).await {
        Ok(()) => Ok(Json(TestResult { success: true, error: None })),
        Err(e) => Ok(Json(TestResult { success: false, error: Some(e) })),
    }
}

#[derive(Serialize, ToSchema)]
pub struct TestResult {
    success: bool,
    /// Nur bei einem Fehlschlag, z.B. `HTTP 404 Not Found`
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

// ---------------------------------------------------------------
// Trigger
// ---------------------------------------------------------------

#[derive(Serialize, sqlx::FromRow, ToSchema)]
pub struct NotificationTrigger {
    id: i64,
    #[schema(value_type = ObjectKind)]
    object_kind: String,
    object_id: i64,
    #[schema(value_type = Vec<Status>)]
    statuses: Vec<String>,
    delay_seconds: i32,
    notify_recovery: bool,
    target_id: i64,
    enabled: bool,
}

const TRIGGER_COLS: &str = "id, object_kind::text AS object_kind, object_id, statuses::text[] AS statuses, delay_seconds,
                            notify_recovery, target_id, enabled";

#[derive(Deserialize, Default, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct TriggerFilter {
    #[param(inline)]
    object_kind: Option<ObjectKind>,
    object_id: Option<i64>,
}

/// Regeln auflisten
#[utoipa::path(
    get,
    path = "/notification-triggers",
    tag = "Benachrichtigungen",
    params(TriggerFilter),
    responses((status = 200, description = "Regeln, sortiert nach ID", body = Vec<NotificationTrigger>))
)]
pub async fn list_triggers(State(st): State<AppState>, Query(f): Query<TriggerFilter>) -> ApiResult<Json<Vec<NotificationTrigger>>> {
    let rows = sqlx::query_as(&format!(
        "SELECT {TRIGGER_COLS} FROM notification_triggers
         WHERE ($1::text IS NULL OR object_kind::text = $1) AND ($2::bigint IS NULL OR object_id = $2) ORDER BY id"
    ))
    .bind(f.object_kind.map(|k| k.as_str()))
    .bind(f.object_id)
    .fetch_all(&st.pool)
    .await?;
    Ok(Json(rows))
}

fn status_strings(s: &[Status]) -> ApiResult<Vec<String>> {
    if s.is_empty() {
        return Err(ApiError::bad("statuses darf nicht leer sein"));
    }
    if s.iter().any(|x| matches!(x, Status::Paused | Status::Unknown | Status::DownAck)) {
        return Err(ApiError::bad("statuses darf nur up, warning, down, unusual enthalten"));
    }
    Ok(s.iter().map(|x| x.as_str().to_string()).collect())
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateTrigger {
    object_kind: ObjectKind,
    object_id: i64,
    /// Bei einem Wechsel in einen dieser Status wird gemeldet: `up`, `warning`, `down`, `unusual` (Standard `["down"]`)
    #[serde(default = "default_statuses")]
    statuses: Vec<Status>,
    /// Erst melden, wenn der Status so lange unverändert anhält (Standard 0)
    #[serde(default)]
    delay_seconds: i32,
    /// Entwarnung senden, wenn der Sensor nach einer Meldung wieder `up` ist (Standard `true`)
    #[serde(default = "yes")]
    notify_recovery: bool,
    target_id: i64,
    #[serde(default = "yes")]
    enabled: bool,
}

fn default_statuses() -> Vec<Status> {
    vec![Status::Down]
}

/// Regel anlegen
///
/// Eine Regel gilt für ein Objekt und alles darunter: wechselt ein Sensor in einen der `statuses`, geht eine Meldung an den Webhook.
#[utoipa::path(
    post,
    path = "/notification-triggers",
    tag = "Benachrichtigungen",
    request_body = CreateTrigger,
    responses(
        (status = 201, description = "Die neue Regel", body = NotificationTrigger),
        (status = 400, description = "Ungültige Angaben oder unbekannter Webhook", body = ErrorBody),
        (status = 404, description = "Objekt nicht gefunden", body = ErrorBody),
    )
)]
pub async fn create_trigger(
    State(st): State<AppState>,
    Extension(c): Extension<Caller>,
    Json(b): Json<CreateTrigger>,
) -> ApiResult<(StatusCode, Json<NotificationTrigger>)> {
    ensure_object(&st.pool, b.object_kind, b.object_id).await?;
    let statuses = status_strings(&b.statuses)?;
    let row: NotificationTrigger = sqlx::query_as(&format!(
        "INSERT INTO notification_triggers (object_kind, object_id, statuses, delay_seconds, notify_recovery, target_id, enabled)
         VALUES ($1::object_kind, $2, $3::text[]::object_status[], $4, $5, $6, $7) RETURNING {TRIGGER_COLS}"
    ))
    .bind(b.object_kind.as_str())
    .bind(b.object_id)
    .bind(&statuses)
    .bind(b.delay_seconds)
    .bind(b.notify_recovery)
    .bind(b.target_id)
    .bind(b.enabled)
    .fetch_one(&st.pool)
    .await?;
    audit(&st.pool, &c, "create", "notification_trigger", Some(row.id), json!({ "target_id": b.target_id })).await;
    st.engine.request_reload();
    Ok((StatusCode::CREATED, Json(row)))
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateTrigger {
    statuses: Option<Vec<Status>>,
    delay_seconds: Option<i32>,
    notify_recovery: Option<bool>,
    target_id: Option<i64>,
    enabled: Option<bool>,
}

/// Regel ändern
///
/// Nur die gesendeten Felder ändern sich.
#[utoipa::path(
    patch,
    path = "/notification-triggers/{id}",
    tag = "Benachrichtigungen",
    params(("id" = i64, Path, description = "ID der Regel")),
    request_body = UpdateTrigger,
    responses(
        (status = 200, description = "Die geänderte Regel", body = NotificationTrigger),
        (status = 400, description = "Ungültige Angaben oder unbekannter Webhook", body = ErrorBody),
        (status = 404, description = "Regel nicht gefunden", body = ErrorBody),
    )
)]
pub async fn update_trigger(
    State(st): State<AppState>,
    Extension(c): Extension<Caller>,
    Path(id): Path<i64>,
    Json(b): Json<UpdateTrigger>,
) -> ApiResult<Json<NotificationTrigger>> {
    let statuses = b.statuses.as_deref().map(status_strings).transpose()?;
    let row: NotificationTrigger = sqlx::query_as(&format!(
        "UPDATE notification_triggers SET
            statuses = coalesce($2::text[]::object_status[], statuses),
            delay_seconds = coalesce($3, delay_seconds),
            notify_recovery = coalesce($4, notify_recovery),
            target_id = coalesce($5, target_id),
            enabled = coalesce($6, enabled)
         WHERE id = $1 RETURNING {TRIGGER_COLS}"
    ))
    .bind(id)
    .bind(statuses)
    .bind(b.delay_seconds)
    .bind(b.notify_recovery)
    .bind(b.target_id)
    .bind(b.enabled)
    .fetch_optional(&st.pool)
    .await?
    .ok_or(ApiError::not_found("Regel"))?;
    audit(&st.pool, &c, "update", "notification_trigger", Some(id), Value::Null).await;
    st.engine.request_reload();
    Ok(Json(row))
}

/// Regel löschen
#[utoipa::path(
    delete,
    path = "/notification-triggers/{id}",
    tag = "Benachrichtigungen",
    params(("id" = i64, Path, description = "ID der Regel")),
    responses(
        (status = 204, description = "Gelöscht"),
        (status = 404, description = "Regel nicht gefunden", body = ErrorBody),
    )
)]
pub async fn delete_trigger(State(st): State<AppState>, Extension(c): Extension<Caller>, Path(id): Path<i64>) -> ApiResult<StatusCode> {
    let r = sqlx::query("DELETE FROM notification_triggers WHERE id = $1").bind(id).execute(&st.pool).await?;
    if r.rows_affected() == 0 {
        return Err(ApiError::not_found("Regel"));
    }
    audit(&st.pool, &c, "delete", "notification_trigger", Some(id), Value::Null).await;
    st.engine.request_reload();
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------
// Logs
// ---------------------------------------------------------------

#[derive(Deserialize, Default, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct LogQuery {
    /// Höchstzahl Einträge, 1 bis 10000 (Standard 100)
    limit: Option<i64>,
    /// Nur Meldungen zu diesem Sensor
    sensor_id: Option<i64>,
}

#[derive(Serialize, sqlx::FromRow, ToSchema)]
pub struct NotificationLogRow {
    time: DateTime<Utc>,
    trigger_id: Option<i64>,
    target_id: Option<i64>,
    /// Name des Webhooks (fehlt, wenn er inzwischen gelöscht wurde)
    target_name: Option<String>,
    sensor_id: Option<i64>,
    success: bool,
    /// Die gesendete Meldung
    #[schema(value_type = Option<Object>)]
    payload: Option<Value>,
    error: Option<String>,
}

/// Protokoll der Zustellung
///
/// Jeder Versuch, eine Meldung an einen Webhook zu senden, mit Erfolg oder Fehler.
#[utoipa::path(
    get,
    path = "/notification-log",
    tag = "Benachrichtigungen",
    params(LogQuery),
    responses((status = 200, description = "Zustellversuche, der neueste zuerst", body = Vec<NotificationLogRow>))
)]
pub async fn notification_log(State(st): State<AppState>, Query(q): Query<LogQuery>) -> ApiResult<Json<Vec<NotificationLogRow>>> {
    Ok(Json(
        sqlx::query_as(
            "SELECT l.time, l.trigger_id, l.target_id, t.name AS target_name, l.sensor_id, l.success, l.payload, l.error
             FROM notification_log l LEFT JOIN notification_targets t ON t.id = l.target_id
             WHERE ($1::bigint IS NULL OR l.sensor_id = $1) ORDER BY l.time DESC LIMIT $2",
        )
        .bind(q.sensor_id)
        .bind(q.limit.unwrap_or(100).clamp(1, 10_000))
        .fetch_all(&st.pool)
        .await?,
    ))
}

#[derive(Serialize, sqlx::FromRow, ToSchema)]
pub struct AuditRow {
    time: DateTime<Utc>,
    api_key_id: Option<i64>,
    /// Name des Keys (bei Logins über die Weboberfläche derselbe Key)
    api_key_name: Option<String>,
    action: String,
    object_kind: String,
    object_id: Option<i64>,
    /// Einzelheiten der Änderung; Geheimnisse sind maskiert
    #[schema(value_type = Option<Object>)]
    data: Option<Value>,
}

/// Audit-Log
///
/// Jede Änderung über die API oder die Weboberfläche, mit dem Key, der sie ausgelöst hat.
#[utoipa::path(
    get,
    path = "/audit-log",
    tag = "System",
    params(("limit" = Option<i64>, Query, description = "Höchstzahl Einträge, 1 bis 10000 (Standard 100)")),
    responses((status = 200, description = "Einträge, der neueste zuerst", body = Vec<AuditRow>))
)]
pub async fn audit_log(State(st): State<AppState>, Query(q): Query<LogQuery>) -> ApiResult<Json<Vec<AuditRow>>> {
    Ok(Json(
        sqlx::query_as(
            "SELECT a.time, a.api_key_id, k.name AS api_key_name, a.action, a.object_kind, a.object_id, a.data
             FROM audit_log a LEFT JOIN api_keys k ON k.id = a.api_key_id ORDER BY a.time DESC LIMIT $1",
        )
        .bind(q.limit.unwrap_or(100).clamp(1, 10_000))
        .fetch_all(&st.pool)
        .await?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webhook_config() {
        assert!(validate_target("webhook", &json!({ "url": "https://example.com/hook" })).is_ok());
        assert!(validate_target("webhook", &json!({ "url": "http://10.0.0.5:8080/x", "headers": { "Authorization": "Bearer abc" } })).is_ok());
        assert!(validate_target("slack", &json!({ "url": "https://example.com" })).is_err());
        assert!(validate_target("webhook", &json!({})).is_err());
        assert!(validate_target("webhook", &json!({ "url": "ftp://example.com" })).is_err());
        assert!(validate_target("webhook", &json!({ "url": "keine url" })).is_err());
        assert!(validate_target("webhook", &json!({ "url": "https://x.ch", "webhook_url": "https://x.ch" })).is_err());
        assert!(validate_target("webhook", &json!({ "url": "https://x.ch", "headers": { "bad name": "x" } })).is_err());
        assert!(validate_target("webhook", &json!({ "url": "https://x.ch", "headers": { "X-Num": 5 } })).is_err());
        assert!(validate_target("webhook", &json!({ "url": "https://x.ch", "headers": ["a"] })).is_err());
    }
}
