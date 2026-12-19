//! Authentifizierung und Rollen.
//!
//! - REST-API (`/api/v1`): API-Key per `Authorization: Bearer …` oder `X-API-Key`.
//! - Weboberfläche (`/ui/api`): Login mit einem API-Key, danach Session-Cookie (`HttpOnly`, `SameSite=Strict`).
//!   Die Session hat die Rolle ihres Keys; Widerruf oder Ablauf des Keys beendet sie sofort.
//!   Mit `UI_AUTH=none` entfällt das Login (Verhalten wie früher, nur für lokale Entwicklung gedacht).
//!
//! Rollen: `read` < `write` < `admin`. Welche Rolle ein Request braucht, legt [`required_role`] fest.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{Extension, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;

use super::{ApiError, ApiResult, AppState, Caller, audit};

/// Name des Session-Cookies der Weboberfläche
const COOKIE: &str = "ausfallnix_session";
/// Sessions laufen ab, wenn sie so lange nicht benutzt wurden (gleitend verlängert)
const SESSION_TTL: chrono::TimeDelta = chrono::TimeDelta::days(7);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Read,
    Write,
    Admin,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Read => "read",
            Role::Write => "write",
            Role::Admin => "admin",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "read" => Some(Role::Read),
            "write" => Some(Role::Write),
            "admin" => Some(Role::Admin),
            _ => None,
        }
    }
}

/// Wie sich die Weboberfläche anmeldet (`UI_AUTH`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiAuth {
    /// Login mit API-Key (Standard)
    Key,
    /// Kein Login: Wer die Seite erreicht, hat alle Rechte (bzw. nur Lesen mit `UI_READ_ONLY`)
    None,
}

/// So lange gilt ein geprüfter Key bzw. eine geprüfte Session ohne erneute DB-Abfrage
const AUTH_CACHE_TTL: Duration = Duration::from_secs(10);
/// Ab so vielen Einträgen werden abgelaufene entfernt
const AUTH_CACHE_PRUNE_AT: usize = 4096;

#[derive(Clone, Copy)]
struct Cached {
    key_id: i64,
    role: Role,
    until: Instant,
}

/// Kurzlebiger Cache erfolgreich geprüfter API-Keys und Sessions (Schlüssel: SHA-256 des Tokens).
///
/// Die Weboberfläche stellt pro Ansicht mehrere Requests gleichzeitig; ohne Cache kostet jeder eine
/// DB-Abfrage, bevor die eigentliche Arbeit beginnt. Widerruf und Logout leeren den Cache sofort
/// ([`AuthCache::clear`]), der Ablauf von Key und Session begrenzt die Lebensdauer eines Eintrags.
/// Nur direkte Änderungen in der Datenbank wirken um bis zu [`AUTH_CACHE_TTL`] verzögert.
#[derive(Default)]
pub struct AuthCache {
    keys: Mutex<HashMap<Vec<u8>, Cached>>,
    sessions: Mutex<HashMap<Vec<u8>, Cached>>,
    /// Zählt die Leerungen: ein Ergebnis, dessen DB-Abfrage vor einer Leerung begann, wird nicht mehr eingetragen
    generation: AtomicU64,
}

impl AuthCache {
    fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    fn get(map: &Mutex<HashMap<Vec<u8>, Cached>>, hash: &[u8]) -> Option<(i64, Role)> {
        let c = *map.lock().unwrap().get(hash)?;
        (Instant::now() < c.until).then_some((c.key_id, c.role))
    }

    /// `generation`: Stand vor der DB-Abfrage. `expires`: Ablauf von Key bzw. Session.
    fn put(
        &self,
        map: &Mutex<HashMap<Vec<u8>, Cached>>,
        generation: u64,
        hash: Vec<u8>,
        key_id: i64,
        role: Role,
        expires: [Option<DateTime<Utc>>; 2],
    ) {
        let now = Utc::now();
        let mut ttl = AUTH_CACHE_TTL;
        for e in expires.into_iter().flatten() {
            ttl = ttl.min((e - now).to_std().unwrap_or_default());
        }
        if ttl.is_zero() {
            return;
        }
        let mut map = map.lock().unwrap();
        // Unter dem Lock prüfen: `clear` erhöht den Zähler, bevor es die Maps leert
        if self.generation() != generation {
            return;
        }
        if map.len() >= AUTH_CACHE_PRUNE_AT {
            let now = Instant::now();
            map.retain(|_, c| c.until > now);
        }
        map.insert(hash, Cached { key_id, role, until: Instant::now() + ttl });
    }

    /// Alles verwerfen (Key widerrufen, Logout): der nächste Request prüft wieder gegen die DB.
    pub fn clear(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.keys.lock().unwrap().clear();
        self.sessions.lock().unwrap().clear();
    }
}

/// Hash des Session-Cookies; als Extension für Logout und SSE.
#[derive(Clone, Debug)]
pub struct UiSession(pub Vec<u8>);

fn sha256(s: &str) -> Vec<u8> {
    Sha256::digest(s.as_bytes()).to_vec()
}

fn denied(status: StatusCode, msg: impl Into<String>) -> ApiError {
    ApiError(status, msg.into())
}

/// Welche Rolle ein Request mindestens braucht. `path` darf mit oder ohne `/api/v1` bzw. `/ui/api` kommen.
pub fn required_role(method: &Method, path: &str) -> Role {
    let p = path.strip_prefix("/api/v1").or_else(|| path.strip_prefix("/ui/api")).unwrap_or(path);
    let seg = p.trim_start_matches('/').split('/').next().unwrap_or("");
    if matches!(seg, "api-keys" | "audit-log" | "notification-targets" | "notification-triggers" | "notification-log") {
        return Role::Admin;
    }
    // SNMP-Abfragen (auch GET) senden mit den gespeicherten Zugangsdaten Verkehr an das Gerät
    if p.trim_start_matches('/').split('/').nth(2) == Some("snmp") {
        return Role::Write;
    }
    if matches!(*method, Method::GET | Method::HEAD) {
        return Role::Read;
    }
    // Reine Lesezugriffe per POST und das Beenden der eigenen Session
    if matches!(seg, "sparklines" | "logout") {
        return Role::Read;
    }
    Role::Write
}

fn check_role(have: Role, method: &Method, path: &str, ui_read_only: bool) -> ApiResult<()> {
    let need = required_role(method, path);
    if have >= need {
        return Ok(());
    }
    Err(if ui_read_only && need > Role::Read {
        denied(StatusCode::FORBIDDEN, "Die Oberfläche ist schreibgeschützt (UI_READ_ONLY)")
    } else {
        denied(StatusCode::FORBIDDEN, format!("Dafür ist die Rolle '{}' nötig, der API-Key hat '{}'", need.as_str(), have.as_str()))
    })
}

/// Aktiven (nicht widerrufenen, nicht abgelaufenen) Key zum Token suchen: ID, Name, Rolle, Ablauf.
async fn find_key(pool: &PgPool, token: &str) -> ApiResult<Option<(i64, String, Role, Option<DateTime<Utc>>)>> {
    let row: Option<(i64, String, String, Option<DateTime<Utc>>)> = sqlx::query_as(
        "SELECT id, name, role, expires_at FROM api_keys
         WHERE key_hash = $1 AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at > now())",
    )
    .bind(sha256(token.trim()))
    .fetch_optional(pool)
    .await?;
    Ok(row.and_then(|(id, name, role, expires)| Role::parse(&role).map(|r| (id, name, r, expires))))
}

fn touch_key(pool: &PgPool, key_id: i64) {
    let pool = pool.clone();
    tokio::spawn(async move {
        let _ = sqlx::query(
            "UPDATE api_keys SET last_used_at = now()
             WHERE id = $1 AND (last_used_at IS NULL OR last_used_at < now() - interval '1 minute')",
        )
        .bind(key_id)
        .execute(&pool)
        .await;
    });
}

// ---------------------------------------------------------------
// REST-API
// ---------------------------------------------------------------

pub async fn api_auth(State(st): State<AppState>, mut req: Request, next: Next) -> Result<Response, ApiError> {
    let headers = req.headers();
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .or_else(|| headers.get("x-api-key").and_then(|v| v.to_str().ok()))
        .ok_or_else(|| denied(StatusCode::UNAUTHORIZED, "API-Key fehlt (Authorization: Bearer ...)"))?;

    let cache = &st.auth_cache;
    let hash = sha256(token.trim());
    let (key_id, role) = match AuthCache::get(&cache.keys, &hash) {
        Some(hit) => hit,
        None => {
            let generation = cache.generation();
            let Some((key_id, _, role, expires)) = find_key(&st.pool, token).await? else {
                return Err(denied(StatusCode::UNAUTHORIZED, "Ungültiger oder widerrufener API-Key"));
            };
            cache.put(&cache.keys, generation, hash, key_id, role, [expires, None]);
            // last_used_at ist minutengenau: es reicht, das bei jeder DB-Prüfung nachzuführen
            touch_key(&st.pool, key_id);
            (key_id, role)
        }
    };
    check_role(role, req.method(), req.uri().path(), false)?;

    req.extensions_mut().insert(Caller { key_id: Some(key_id), role });
    Ok(next.run(req).await)
}

// ---------------------------------------------------------------
// Weboberfläche
// ---------------------------------------------------------------

fn session_cookie(h: &HeaderMap) -> Option<&str> {
    h.get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|p| p.trim().split_once('='))
        .find(|(k, _)| *k == COOKIE)
        .map(|(_, v)| v)
        .filter(|v| !v.is_empty())
}

/// Schutz vor Cross-Site-Requests (CSRF) zusätzlich zu `SameSite=Strict`.
/// Moderne Browser senden `Sec-Fetch-Site`; sonst wird `Origin` mit dem Host verglichen.
fn cross_site(h: &HeaderMap) -> bool {
    if let Some(v) = h.get("sec-fetch-site").and_then(|v| v.to_str().ok()) {
        return !matches!(v, "same-origin" | "none");
    }
    let Some(origin) = h.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let origin_host = origin.split_once("://").map_or(origin, |(_, rest)| rest);
    let host = h
        .get("x-forwarded-host")
        .or_else(|| h.get(header::HOST))
        .and_then(|v| v.to_str().ok())
        .map(|v| v.split(',').next().unwrap_or(v).trim());
    host.is_none_or(|host| !origin_host.eq_ignore_ascii_case(host))
}

/// `Secure` nur hinter HTTPS (Reverse Proxy setzt `X-Forwarded-Proto`), sonst ginge das Login über http nicht.
fn cookie_header(headers: &HeaderMap, token: &str, max_age: i64) -> String {
    let secure = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|p| p.eq_ignore_ascii_case("https"));
    format!(
        "{COOKIE}={token}; Path=/ui/api; HttpOnly; SameSite=Strict; Max-Age={max_age}{}",
        if secure { "; Secure" } else { "" }
    )
}

const SESSION_JOIN: &str = "FROM ui_sessions s JOIN api_keys k ON k.id = s.api_key_id
     WHERE s.token_hash = $1 AND s.expires_at > now()
       AND k.revoked_at IS NULL AND (k.expires_at IS NULL OR k.expires_at > now())";

/// Ist die Session noch gültig? (für lange offene SSE-Verbindungen)
pub async fn session_valid(pool: &PgPool, hash: &[u8]) -> bool {
    sqlx::query_scalar::<_, bool>(&format!("SELECT EXISTS (SELECT 1 {SESSION_JOIN})"))
        .bind(hash)
        .fetch_one(pool)
        .await
        .unwrap_or(true) // DB kurz weg: Verbindung nicht deswegen trennen
}

pub async fn ui_auth(State(st): State<AppState>, mut req: Request, next: Next) -> Result<Response, ApiError> {
    let unsafe_method = !matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS);
    if unsafe_method && cross_site(req.headers()) {
        return Err(denied(StatusCode::FORBIDDEN, "Cross-Site-Anfrage abgelehnt"));
    }

    let mut refresh_cookie = None;
    let (key_id, mut role, session) = match st.ui.auth {
        UiAuth::None => (None, Role::Admin, None),
        UiAuth::Key => {
            let token = session_cookie(req.headers()).ok_or_else(|| denied(StatusCode::UNAUTHORIZED, "Nicht angemeldet"))?;
            let hash = sha256(token);
            let cache = &st.auth_cache;
            let (key_id, role) = match AuthCache::get(&cache.sessions, &hash) {
                Some(hit) => hit,
                None => {
                    let generation = cache.generation();
                    #[allow(clippy::type_complexity)]
                    let row: Option<(i64, String, bool, Option<DateTime<Utc>>, DateTime<Utc>)> = sqlx::query_as(&format!(
                        "SELECT k.id, k.role, s.last_seen_at < now() - interval '1 minute', k.expires_at, s.expires_at
                         {SESSION_JOIN}"
                    ))
                    .bind(&hash)
                    .fetch_optional(&st.pool)
                    .await?;
                    let Some((key_id, role, stale, key_expires, session_expires)) = row else {
                        return Err(denied(StatusCode::UNAUTHORIZED, "Sitzung abgelaufen, bitte neu anmelden"));
                    };
                    let role = Role::parse(&role).ok_or_else(|| denied(StatusCode::UNAUTHORIZED, "Ungültige Rolle"))?;
                    cache.put(&cache.sessions, generation, hash.clone(), key_id, role, [key_expires, Some(session_expires)]);
                    if stale {
                        // Gleitender Ablauf: höchstens einmal pro Minute verlängern (DB und Cookie)
                        let _ = sqlx::query("UPDATE ui_sessions SET last_seen_at = now(), expires_at = $2 WHERE token_hash = $1")
                            .bind(&hash)
                            .bind(Utc::now() + SESSION_TTL)
                            .execute(&st.pool)
                            .await;
                        touch_key(&st.pool, key_id);
                        refresh_cookie = Some(cookie_header(req.headers(), token, SESSION_TTL.num_seconds()));
                    }
                    (key_id, role)
                }
            };
            (Some(key_id), role, Some(UiSession(hash)))
        }
    };
    if st.ui.read_only {
        role = role.min(Role::Read);
    }
    check_role(role, req.method(), req.uri().path(), st.ui.read_only)?;

    req.extensions_mut().insert(Caller { key_id, role });
    if let Some(s) = session {
        req.extensions_mut().insert(s);
    }
    let mut res = next.run(req).await;
    if let Some(c) = refresh_cookie.and_then(|c| HeaderValue::from_str(&c).ok()) {
        res.headers_mut().append(header::SET_COOKIE, c);
    }
    Ok(res)
}

fn session_json(st: &AppState, key_id: Option<i64>, name: Option<&str>, role: Role) -> Value {
    json!({
        "auth": match st.ui.auth { UiAuth::Key => "key", UiAuth::None => "none" },
        "key_id": key_id,
        "name": name,
        "role": role.as_str(),
        "ui_read_only": st.ui.read_only,
        "version": crate::VERSION,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoginReq {
    key: String,
}

/// `POST /ui/api/login` (ohne Session): API-Key prüfen, Session anlegen, Cookie setzen.
pub async fn login(State(st): State<AppState>, headers: HeaderMap, Json(b): Json<LoginReq>) -> ApiResult<Response> {
    if st.ui.auth == UiAuth::None {
        return Err(ApiError::bad("Anmeldung ist deaktiviert (UI_AUTH=none)"));
    }
    if cross_site(&headers) {
        return Err(denied(StatusCode::FORBIDDEN, "Cross-Site-Anfrage abgelehnt"));
    }
    let Some((key_id, name, mut role, _)) = find_key(&st.pool, &b.key).await? else {
        tracing::warn!("web UI login failed: invalid API key");
        // Bremst Durchprobieren (relevant für einen selbst gewählten, kurzen Bootstrap-Key)
        tokio::time::sleep(Duration::from_millis(500)).await;
        return Err(denied(StatusCode::UNAUTHORIZED, "Ungültiger oder widerrufener API-Key"));
    };
    if st.ui.read_only {
        role = role.min(Role::Read);
    }

    sqlx::query("DELETE FROM ui_sessions WHERE expires_at < now()").execute(&st.pool).await?;
    let token = hex::encode(rand::random::<[u8; 32]>());
    let user_agent: Option<String> =
        headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok()).map(|s| s.chars().take(300).collect());
    sqlx::query("INSERT INTO ui_sessions (token_hash, api_key_id, expires_at, user_agent) VALUES ($1, $2, $3, $4)")
        .bind(sha256(&token))
        .bind(key_id)
        .bind(Utc::now() + SESSION_TTL)
        .bind(&user_agent)
        .execute(&st.pool)
        .await?;
    touch_key(&st.pool, key_id);
    let caller = Caller { key_id: Some(key_id), role };
    audit(&st.pool, &caller, "login", "ui_session", None, json!({ "user_agent": user_agent })).await;
    tracing::info!(key = %name, role = role.as_str(), "web UI login");

    let cookie = cookie_header(&headers, &token, SESSION_TTL.num_seconds());
    Ok(([(header::SET_COOKIE, cookie)], Json(session_json(&st, Some(key_id), Some(&name), role))).into_response())
}

/// `POST /ui/api/logout`: Session löschen und Cookie entfernen.
pub async fn logout(
    State(st): State<AppState>,
    Extension(c): Extension<Caller>,
    session: Option<Extension<UiSession>>,
) -> ApiResult<Response> {
    if let Some(Extension(UiSession(hash))) = session {
        sqlx::query("DELETE FROM ui_sessions WHERE token_hash = $1").bind(hash).execute(&st.pool).await?;
        st.auth_cache.clear();
        audit(&st.pool, &c, "logout", "ui_session", None, Value::Null).await;
    }
    let clear = format!("{COOKIE}=; Path=/ui/api; HttpOnly; SameSite=Strict; Max-Age=0");
    Ok((StatusCode::NO_CONTENT, [(header::SET_COOKIE, clear)]).into_response())
}

/// `GET /ui/api/session`: Wer ist angemeldet, mit welcher Rolle?
pub async fn session(State(st): State<AppState>, Extension(c): Extension<Caller>) -> ApiResult<Json<Value>> {
    let name: Option<String> = match c.key_id {
        Some(id) => sqlx::query_scalar("SELECT name FROM api_keys WHERE id = $1").bind(id).fetch_optional(&st.pool).await?,
        None => None,
    };
    Ok(Json(session_json(&st, c.key_id, name.as_deref(), c.role)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles() {
        assert_eq!(required_role(&Method::GET, "/api/v1/sensors"), Role::Read);
        assert_eq!(required_role(&Method::GET, "/sensors/5"), Role::Read);
        assert_eq!(required_role(&Method::POST, "/sensors/5/check-now"), Role::Write);
        assert_eq!(required_role(&Method::PATCH, "/ui/api/channels/3"), Role::Write);
        assert_eq!(required_role(&Method::POST, "/ui/api/sparklines"), Role::Read);
        assert_eq!(required_role(&Method::POST, "/logout"), Role::Read);
        assert_eq!(required_role(&Method::GET, "/api-keys"), Role::Admin);
        assert_eq!(required_role(&Method::DELETE, "/api/v1/api-keys/3"), Role::Admin);
        assert_eq!(required_role(&Method::GET, "/audit-log"), Role::Admin);
        assert_eq!(required_role(&Method::GET, "/notification-targets"), Role::Admin);
        assert_eq!(required_role(&Method::GET, "/notification-log"), Role::Admin);
        assert_eq!(required_role(&Method::POST, "/maintenance"), Role::Write);
        assert_eq!(required_role(&Method::GET, "/devices/5/snmp/walk"), Role::Write);
        assert_eq!(required_role(&Method::GET, "/api/v1/devices/5/snmp/system"), Role::Write);
        assert_eq!(required_role(&Method::GET, "/devices/5"), Role::Read);
        assert!(Role::Read < Role::Write && Role::Write < Role::Admin);
    }

    #[test]
    fn auth_cache() {
        let c = AuthCache::default();
        let far = Some(Utc::now() + chrono::TimeDelta::days(1));
        c.put(&c.keys, c.generation(), vec![1], 7, Role::Write, [far, None]);
        assert_eq!(AuthCache::get(&c.keys, &[1]), Some((7, Role::Write)));
        // Keys und Sessions sind getrennt: ein Key-Hash gilt nicht als Session
        assert_eq!(AuthCache::get(&c.sessions, &[1]), None);

        // Abgelaufen (Key oder Session): wird gar nicht erst eingetragen
        let past = Some(Utc::now() - chrono::TimeDelta::seconds(1));
        c.put(&c.sessions, c.generation(), vec![2], 7, Role::Read, [None, past]);
        assert_eq!(AuthCache::get(&c.sessions, &[2]), None);

        // Widerruf während einer laufenden DB-Abfrage: deren Ergebnis darf nicht mehr in den Cache
        let before = c.generation();
        c.clear();
        assert_eq!(AuthCache::get(&c.keys, &[1]), None);
        c.put(&c.keys, before, vec![1], 7, Role::Write, [far, None]);
        assert_eq!(AuthCache::get(&c.keys, &[1]), None);
    }

    #[test]
    fn cookies() {
        let mut h = HeaderMap::new();
        h.insert(header::COOKIE, HeaderValue::from_static("a=1; ausfallnix_session=abc; b=2"));
        assert_eq!(session_cookie(&h), Some("abc"));
        h.insert(header::COOKIE, HeaderValue::from_static("ausfallnix_session="));
        assert_eq!(session_cookie(&h), None);
    }

    #[test]
    fn csrf() {
        let mut h = HeaderMap::new();
        assert!(!cross_site(&h));
        h.insert("sec-fetch-site", HeaderValue::from_static("same-origin"));
        assert!(!cross_site(&h));
        h.insert("sec-fetch-site", HeaderValue::from_static("cross-site"));
        assert!(cross_site(&h));
        let mut h = HeaderMap::new();
        h.insert(header::HOST, HeaderValue::from_static("mon.local:8080"));
        h.insert(header::ORIGIN, HeaderValue::from_static("http://mon.local:8080"));
        assert!(!cross_site(&h));
        h.insert(header::ORIGIN, HeaderValue::from_static("https://evil.example"));
        assert!(cross_site(&h));
        h.insert("x-forwarded-host", HeaderValue::from_static("evil.example"));
        assert!(!cross_site(&h));
    }
}
