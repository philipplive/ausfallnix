mod admin;
pub mod auth;
mod data;
mod objects;
mod openapi;
mod snmp;
mod system;
mod ui;

use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Json;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sqlx::PgPool;
use tower_http::trace::TraceLayer;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use crate::engine::Engine;
use crate::models::ObjectKind;
use auth::{Role, UiAuth};
pub use openapi::ErrorBody;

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
    // Die Beschreibung entsteht aus denselben Routen und wird einmal beim Start zu JSON
    let (api, doc) = api_routes().split_for_parts();
    let doc: Bytes = serde_json::to_vec(&openapi::finish(doc)).expect("OpenAPI document serializes").into();
    let api = api
        .route("/openapi.json", get(move || std::future::ready(([(axum::http::header::CONTENT_TYPE, "application/json")], doc.clone()))))
        .fallback(not_found)
        .layer(middleware::from_fn_with_state(state.clone(), auth::api_auth));

    let mut app = Router::new()
        .route("/health", get(health))
        // Ohne API-Key: das Token in der URL ist das Geheimnis (siehe sensors::heartbeat)
        .route("/heartbeat/{token}", get(heartbeat_ok).post(heartbeat_ok))
        .route("/heartbeat/{token}/fail", get(heartbeat_fail).post(heartbeat_fail))
        .nest("/api/v1", api);

    if state.ui.enabled {
        use tower_http::compression::{CompressionLayer, CompressionLevel};
        let ui_api = api_routes()
            .split_for_parts()
            .0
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
///
/// `routes!()` nimmt Pfad und Methode aus dem `#[utoipa::path]` des Handlers und trägt ihn zugleich in
/// die OpenAPI-Beschreibung ein (siehe `openapi`). Handler in einem `routes!()` teilen sich den Pfad.
pub(crate) fn api_routes() -> OpenApiRouter<AppState> {
    use admin::*;
    use objects::*;

    OpenApiRouter::new()
        .routes(routes!(tree))
        .routes(routes!(import))
        .routes(routes!(data::status_summary))
        .routes(routes!(sensor_types))
        .routes(routes!(list_groups, create_group))
        .routes(routes!(get_group, update_group, delete_group))
        .routes(routes!(list_devices, create_device))
        .routes(routes!(get_device, update_device, delete_device))
        .routes(routes!(list_sensors, create_sensor))
        .routes(routes!(get_sensor, update_sensor, delete_sensor))
        .routes(routes!(check_now))
        .routes(routes!(acknowledge))
        .routes(routes!(list_channels))
        .routes(routes!(get_channel, update_channel))
        .routes(routes!(data::channel_data))
        .routes(routes!(data::sensor_data))
        .routes(routes!(data::results))
        .routes(routes!(data::history))
        .routes(routes!(data::uptime))
        .routes(routes!(scheduler))
        .routes(routes!(system::health))
        .routes(routes!(list_maintenance, create_maintenance))
        .routes(routes!(delete_maintenance))
        .routes(routes!(list_targets, create_target))
        .routes(routes!(get_target, update_target, delete_target))
        .routes(routes!(test_target))
        .routes(routes!(list_triggers, create_trigger))
        .routes(routes!(update_trigger, delete_trigger))
        .routes(routes!(notification_log))
        .routes(routes!(list_keys, create_key))
        .routes(routes!(revoke_key))
        .routes(routes!(audit_log))
        .routes(routes!(snmp::system))
        .routes(routes!(snmp::interfaces))
        .routes(routes!(snmp::storage))
        .routes(routes!(snmp::walk))
        .routes(routes!(snmp::auto_sensors))
        // Pause, Tags und Abhängigkeiten: je ein Handler pro Art (siehe objects::per_kind)
        .routes(routes!(pause_group))
        .routes(routes!(resume_group))
        .routes(routes!(get_tags_group, put_tags_group))
        .routes(routes!(get_dependencies_group, put_dependencies_group))
        .routes(routes!(pause_device))
        .routes(routes!(resume_device))
        .routes(routes!(get_tags_device, put_tags_device))
        .routes(routes!(get_dependencies_device, put_dependencies_device))
        .routes(routes!(pause_sensor))
        .routes(routes!(resume_sensor))
        .routes(routes!(get_tags_sensor, put_tags_sensor))
        .routes(routes!(get_dependencies_sensor, put_dependencies_sensor))
}

/// Scheduler-Übersicht
///
/// Laufende, wartende, überfällige und als Nächstes fällige Checks, dazu Auslastung und Dauer der Prüfungen.
#[utoipa::path(
    get,
    path = "/scheduler",
    tag = "System",
    responses((status = 200, description = "Aktueller Stand aus dem Speicher", body = crate::engine::SchedulerOverview))
)]
async fn scheduler(State(st): State<AppState>) -> Json<crate::engine::SchedulerOverview> {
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
