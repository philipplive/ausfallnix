mod admin;
pub mod auth;
mod data;
mod objects;
mod snmp;
mod system;
mod ui;

use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Extension, Path, Query, State};
use axum::http::StatusCode;
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::Json;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sqlx::PgPool;
use tower_http::trace::TraceLayer;

use crate::engine::Engine;
use crate::models::ObjectKind;
use auth::{Role, UiAuth};

#[derive(Clone)]
pub struct AppState {
    pub pool: PgPool,
    pub engine: Arc<Engine>,
    pub sysmon: Arc<crate::sysmon::SysMon>,
    pub ui: UiOptions,
    pub auth_cache: Arc<auth::AuthCache>,
    pub health_cache: Arc<system::HealthCache>,
}

/// Wer den Request ausführt: ein API-Key (auch per UI-Login) oder die UI ohne Login (`key_id = None`).
#[derive(Clone, Copy, Debug)]
pub struct Caller {
    pub key_id: Option<i64>,
    pub role: Role,
}

/// Optionen für die Weboberfläche.
#[derive(Clone, Copy, Debug)]
pub struct UiOptions {
    pub enabled: bool,
    pub read_only: bool,
    pub auth: UiAuth,
}

// ---------------------------------------------------------------
// Fehler
// ---------------------------------------------------------------

#[derive(Debug)]
pub struct ApiError(pub StatusCode, pub String);

pub type ApiResult<T> = Result<T, ApiError>;

impl ApiError {
    pub fn bad(msg: impl Into<String>) -> Self {
        Self(StatusCode::BAD_REQUEST, msg.into())
    }

    pub fn not_found(what: &str) -> Self {
        Self(StatusCode::NOT_FOUND, format!("{what} nicht gefunden"))
    }

    pub fn conflict(msg: impl Into<String>) -> Self {
        Self(StatusCode::CONFLICT, msg.into())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

impl From<sqlx::Error> for ApiError {
    fn from(e: sqlx::Error) -> Self {
        if let sqlx::Error::RowNotFound = e {
            return ApiError::not_found("Objekt");
        }
        if let Some(db) = e.as_database_error() {
            let msg = db.message().to_string();
            match db.code().as_deref() {
                Some("23505") => {
                    let what = match db.constraint() {
                        Some("sensors_device_id_name_key") => "Auf diesem Gerät gibt es schon einen Sensor mit diesem Namen",
                        Some("devices_group_id_name_key") => "In dieser Gruppe gibt es schon ein Gerät mit diesem Namen",
                        Some("groups_parent_id_name_key") => "In der übergeordneten Gruppe gibt es schon eine Gruppe mit diesem Namen",
                        Some("api_keys_name_active_key") => "Es gibt schon einen aktiven API-Key mit diesem Namen",
                        Some("notification_targets_name_key") => "Es gibt schon einen Webhook mit diesem Namen",
                        _ => return ApiError::conflict(format!("Existiert bereits: {msg}")),
                    };
                    return ApiError::conflict(what);
                }
                Some("23503") if db.constraint() == Some("notification_triggers_target_id_fkey") => {
                    return ApiError::bad("target_id: Webhook nicht gefunden");
                }
                Some("23503") => return ApiError::conflict(format!("Verweisfehler: {msg}")),
                Some("23514") | Some("23502") | Some("22P02") | Some("22007") | Some("22008") => {
                    return ApiError::bad(msg);
                }
                _ => {}
            }
        }
        tracing::error!(error = %e, "database error");
        ApiError(StatusCode::INTERNAL_SERVER_ERROR, "Interner Datenbankfehler".into())
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        tracing::error!(error = %e, "internal error");
        ApiError(StatusCode::INTERNAL_SERVER_ERROR, "Interner Fehler".into())
    }
}

/// Body als JSON parsen; leerer Body ergibt `T::default()`.
pub fn json_or_default<T: DeserializeOwned + Default>(body: &Bytes) -> ApiResult<T> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(T::default());
    }
    serde_json::from_slice(body).map_err(|e| ApiError::bad(format!("Ungültiger JSON-Body: {e}")))
}

pub async fn audit(pool: &PgPool, caller: &Caller, action: &str, kind: &str, id: Option<i64>, mut data: Value) {
    if let Some(s) = data.get_mut("settings") {
        crate::models::mask_secrets(s);
    }
    if let Some(c) = data.get_mut("config") {
        crate::models::mask_config(c);
    }
    let r = sqlx::query("INSERT INTO audit_log (api_key_id, action, object_kind, object_id, data) VALUES ($1, $2, $3, $4, $5)")
        .bind(caller.key_id)
        .bind(action)
        .bind(kind)
        .bind(id)
        .bind(data)
        .execute(pool)
        .await;
    if let Err(e) = r {
        tracing::error!(error = %e, "writing audit log failed");
    }
}

pub async fn ensure_object(pool: &PgPool, kind: ObjectKind, id: i64) -> ApiResult<()> {
    let exists: bool = sqlx::query_scalar(&format!("SELECT EXISTS (SELECT 1 FROM {} WHERE id = $1)", kind.table()))
        .bind(id)
        .fetch_one(pool)
        .await?;
    if exists { Ok(()) } else { Err(ApiError::not_found(kind.as_str())) }
}

// ---------------------------------------------------------------
// Router
// ---------------------------------------------------------------

pub fn router(state: AppState) -> Router {
    let not_found = || async { ApiError(StatusCode::NOT_FOUND, "Endpunkt nicht gefunden".into()) };
    let api = api_routes().fallback(not_found).layer(middleware::from_fn_with_state(state.clone(), auth::api_auth));

    let mut app = Router::new()
        .route("/health", get(health))
        // Ohne API-Key: das Token in der URL ist das Geheimnis (siehe sensors::heartbeat)
        .route("/heartbeat/{token}", get(heartbeat_ok).post(heartbeat_ok))
        .route("/heartbeat/{token}/fail", get(heartbeat_fail).post(heartbeat_fail))
        .nest("/api/v1", api);

    if state.ui.enabled {
        use tower_http::compression::{CompressionLayer, CompressionLevel};
        let ui_api = api_routes()
            .route("/snapshot", get(ui::snapshot))
            .route("/events", get(ui::events))
            .route("/sparklines", post(ui::sparklines))
            .route("/changes", get(ui::changes))
            .route("/session", get(auth::session))
            .route("/logout", post(auth::logout))
            .fallback(not_found)
            .layer(middleware::from_fn_with_state(state.clone(), auth::ui_auth))
            // Login ist die einzige Route ohne Session (nach dem layer eingehängt, daher nicht geschützt)
            .merge(Router::new().route("/login", post(auth::login)));
        app = app
            .nest("/ui/api", ui_api)
            .fallback(ui::static_file)
            // SSE (text/event-stream) wird von der Kompression automatisch ausgenommen
            .layer(CompressionLayer::new().quality(CompressionLevel::Precise(4)));
    }

    // CatchPanicLayer: ein Panic in einem Handler ergibt 500 statt einer abgebrochenen Verbindung
    app.layer(tower_http::catch_panic::CatchPanicLayer::new())
        .layer(middleware::from_fn(security_headers))
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

/// Die Oberfläche lädt Skripte, Stile, Bilder und Daten nur vom eigenen Server. Inline-Stile
/// braucht Svelte für berechnete Werte (`style:width` usw.), Inline-Skripte gibt es keine.
const CONTENT_SECURITY_POLICY: &str = "default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; \
     object-src 'none'; base-uri 'self'; form-action 'self'; frame-ancestors 'none'";

/// Sicherheits-Header für alle Antworten (Oberfläche und API): kein Einbetten in fremde Seiten
/// (Clickjacking), kein Erraten des Inhaltstyps, keine Weitergabe der URL an andere Seiten (sie
/// kann ein Heartbeat-Token enthalten), und eine Content-Security-Policy als zweite Linie gegen
/// eingeschleuste Skripte.
async fn security_headers(req: axum::extract::Request, next: middleware::Next) -> axum::response::Response {
    use axum::http::{HeaderName, HeaderValue, header};
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    for (name, value) in [
        (header::CONTENT_SECURITY_POLICY, CONTENT_SECURITY_POLICY),
        (header::X_FRAME_OPTIONS, "DENY"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
        (HeaderName::from_static("cross-origin-opener-policy"), "same-origin"),
    ] {
        h.entry(name).or_insert(HeaderValue::from_static(value));
    }
    res
}

/// Alle REST-Routen (ohne Auth); werden unter `/api/v1` (API-Key) und `/ui/api` (Session) eingehängt.
/// Die nötige Rolle pro Route legt `auth::required_role` fest.
fn api_routes() -> Router<AppState> {
    use admin::*;
    use objects::*;

    let mut api = Router::new()
        .route("/tree", get(tree))
        .route("/import", post(import))
        .route("/sensor-types", get(sensor_types))
        .route("/groups", get(list_groups).post(create_group))
        .route("/groups/{id}", get(get_group).patch(update_group).delete(delete_group))
        .route("/devices", get(list_devices).post(create_device))
        .route("/devices/{id}", get(get_device).patch(update_device).delete(delete_device))
        .route("/sensors", get(list_sensors).post(create_sensor))
        .route("/sensors/{id}", get(get_sensor).patch(update_sensor).delete(delete_sensor))
        .route("/sensors/{id}/check-now", post(check_now))
        .route("/sensors/{id}/acknowledge", post(acknowledge))
        .route("/sensors/{id}/channels", get(list_channels))
        .route("/channels/{id}", get(get_channel).patch(update_channel))
        .route("/channels/{id}/data", get(data::channel_data))
        .route("/sensors/{id}/data", get(data::sensor_data))
        .route("/sensors/{id}/results", get(data::results))
        .route("/sensors/{id}/history", get(data::history))
        .route("/sensors/{id}/uptime", get(data::uptime))
        .route("/status", get(data::status_summary))
        .route("/scheduler", get(scheduler))
        .route("/health", get(system::health))
        .route("/maintenance", get(list_maintenance).post(create_maintenance))
        .route("/maintenance/{id}", delete(delete_maintenance))
        .route("/notification-targets", get(list_targets).post(create_target))
        .route("/notification-targets/{id}", get(get_target).patch(update_target).delete(delete_target))
        .route("/notification-targets/{id}/test", post(test_target))
        .route("/notification-triggers", get(list_triggers).post(create_trigger))
        .route("/notification-triggers/{id}", axum::routing::patch(update_trigger).delete(delete_trigger))
        .route("/notification-log", get(notification_log))
        .route("/api-keys", get(list_keys).post(create_key))
        .route("/api-keys/{id}", delete(revoke_key))
        .route("/audit-log", get(audit_log))
        .route("/devices/{id}/snmp/system", get(snmp::system))
        .route("/devices/{id}/snmp/interfaces", get(snmp::interfaces))
        .route("/devices/{id}/snmp/storage", get(snmp::storage))
        .route("/devices/{id}/snmp/walk", get(snmp::walk))
        .route("/devices/{id}/snmp/auto-sensors", post(snmp::auto_sensors));

    // Gemeinsame Endpunkte für Gruppen, Geräte und Sensoren
    for (seg, kind) in [("groups", ObjectKind::Group), ("devices", ObjectKind::Device), ("sensors", ObjectKind::Sensor)] {
        api = api
            .route(
                &format!("/{seg}/{{id}}/pause"),
                post(move |st: State<AppState>, c: Extension<Caller>, p: Path<i64>, b: Bytes| pause(st, c, p, b, kind)),
            )
            .route(
                &format!("/{seg}/{{id}}/resume"),
                post(move |st: State<AppState>, c: Extension<Caller>, p: Path<i64>| resume(st, c, p, kind)),
            )
            .route(
                &format!("/{seg}/{{id}}/tags"),
                get(move |st: State<AppState>, p: Path<i64>| get_tags(st, p, kind)).put(
                    move |st: State<AppState>, c: Extension<Caller>, p: Path<i64>, b: Json<Vec<String>>| {
                        put_tags(st, c, p, b, kind)
                    },
                ),
            )
            .route(
                &format!("/{seg}/{{id}}/dependencies"),
                get(move |st: State<AppState>, p: Path<i64>| get_dependencies(st, p, kind)).put(
                    move |st: State<AppState>, c: Extension<Caller>, p: Path<i64>, b: Json<DependenciesReq>| {
                        put_dependencies(st, c, p, b, kind)
                    },
                ),
            );
    }

    api
}

/// Scheduler-Übersicht: laufende, wartende, überfällige und als Nächstes fällige Checks (aus dem Speicher)
async fn scheduler(State(st): State<AppState>) -> Json<Value> {
    Json(st.engine.scheduler_overview())
}

#[derive(Deserialize)]
struct HeartbeatQuery {
    /// Kurze Meldung des Jobs; alternativ der Request-Body
    msg: Option<String>,
}

async fn heartbeat_ok(st: State<AppState>, token: Path<String>, q: Query<HeartbeatQuery>, body: Bytes) -> ApiResult<Json<Value>> {
    heartbeat(st, token, q, body, true).await
}

async fn heartbeat_fail(st: State<AppState>, token: Path<String>, q: Query<HeartbeatQuery>, body: Bytes) -> ApiResult<Json<Value>> {
    heartbeat(st, token, q, body, false).await
}

/// Signal eines Jobs an einen Heartbeat-Sensor: Erfolg (`/heartbeat/{token}`) oder Fehler (`…/fail`).
async fn heartbeat(
    State(st): State<AppState>,
    Path(token): Path<String>,
    Query(q): Query<HeartbeatQuery>,
    body: Bytes,
    ok: bool,
) -> ApiResult<Json<Value>> {
    use crate::sensors::heartbeat::clean_message;
    // Vom Body nur den Anfang ansehen (z.B. `curl --data "$(tail -1 backup.log)"`)
    let head = String::from_utf8_lossy(&body[..body.len().min(1024)]);
    let message = q.msg.as_deref().and_then(clean_message).or_else(|| clean_message(&head));
    if st.engine.heartbeat(&token, ok, message).await {
        Ok(Json(json!({ "status": "ok" })))
    } else {
        Err(ApiError(StatusCode::NOT_FOUND, "Unbekanntes Heartbeat-Token".into()))
    }
}

async fn health(State(st): State<AppState>) -> ApiResult<Json<Value>> {
    sqlx::query("SELECT 1").execute(&st.pool).await?;
    Ok(Json(json!({ "status": "ok", "version": crate::VERSION, "sensors": st.engine.topology().sensors.len() })))
}
