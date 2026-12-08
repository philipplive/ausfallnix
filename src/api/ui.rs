//! Endpunkte für die Weboberfläche (ohne Login) und Auslieferung der eingebetteten Frontend-Dateien.
//!
//! - `GET  /ui/api/snapshot`    kompletter Zustand aus dem Speicher (spaltenweise)
//! - `GET  /ui/api/events`      Server-Sent Events mit gebündelten Statusänderungen
//! - `POST /ui/api/sparklines`  Verlauf des Hauptkanals für viele Sensoren in einem Request
//! - `GET  /ui/api/changes`     letzte Statuswechsel über alle Sensoren
//! - zusätzlich alle Routen der REST-API unter `/ui/api/...`

use std::collections::HashMap;
use std::convert::Infallible;

use axum::Json;
use axum::extract::{Extension, Query, State};
use axum::http::{HeaderValue, StatusCode, Uri, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Duration, DurationRound, Utc};
use futures_util::{Stream, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;

use super::auth::{self, UiSession};
use super::{ApiError, ApiResult, AppState};

pub async fn snapshot(State(st): State<AppState>) -> Json<Value> {
    Json(st.engine.ui_snapshot())
}

pub async fn events(
    State(st): State<AppState>,
    session: Option<Extension<UiSession>>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let rx = st.engine.ui_subscribe();
    let shutdown = st.engine.shutdown_token();
    // Die Verbindung bleibt lange offen: Session regelmässig prüfen (Logout, Widerruf, Ablauf des Keys).
    // Danach baut der Browser neu auf, bekommt 401 und zeigt das Login.
    let pool = st.pool.clone();
    let session_ended = async move {
        let Some(Extension(UiSession(hash))) = session else {
            return std::future::pending::<()>().await;
        };
        let mut every = tokio::time::interval(std::time::Duration::from_secs(30));
        every.tick().await;
        loop {
            every.tick().await;
            if !auth::session_valid(&pool, &hash).await {
                return;
            }
        }
    };
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        match rx.recv().await {
            Ok(msg) => Some((Ok(Event::default().data(&*msg)), rx)),
            // Client war zu langsam: komplett neu laden lassen
            Err(RecvError::Lagged(_)) => Some((Ok(Event::default().data(r#"{"type":"resync"}"#)), rx)),
            Err(RecvError::Closed) => None,
        }
    })
    // Beim Herunterfahren die Verbindung schliessen, sonst wartet der Server ewig auf sie
    .take_until(Box::pin(async move {
        tokio::select! {
            _ = shutdown.cancelled() => {}
            _ = session_ended => {}
        }
    }));
    Sse::new(stream).keep_alive(KeepAlive::default())
}

#[derive(Deserialize)]
pub struct SparkReq {
    ids: Vec<i64>,
    /// Zeitraum in Stunden (Standard 24)
    hours: Option<i64>,
}

/// Verlauf des Hauptkanals für mehrere Sensoren, als Werte-Arrays mit fester Schrittweite.
pub async fn sparklines(State(st): State<AppState>, Json(req): Json<SparkReq>) -> ApiResult<Json<Value>> {
    if req.ids.len() > 1000 {
        return Err(ApiError::bad("Höchstens 1000 IDs"));
    }
    let hours = req.hours.unwrap_or(24).clamp(1, 24 * 90);
    let (table, step) = if hours <= 48 { ("measurements_5m", 300) } else { ("measurements_1h", 3600) };
    let to = Utc::now();
    let from: DateTime<Utc> = (to - Duration::hours(hours)).duration_trunc(Duration::seconds(step)).unwrap_or(to);
    let slots = ((to - from).num_seconds() / step + 1) as usize;

    let mut by_channel: HashMap<i64, i64> = HashMap::new();
    for id in &req.ids {
        if let Some(c) = st.engine.primary_channel(*id) {
            by_channel.insert(c, *id);
        }
    }
    let channel_ids: Vec<i64> = by_channel.keys().copied().collect();
    let rows: Vec<(i64, DateTime<Utc>, f64)> = sqlx::query_as(&format!(
        "SELECT channel_id, bucket, avg FROM {table} WHERE channel_id = ANY($1) AND bucket >= $2 ORDER BY bucket"
    ))
    .bind(&channel_ids)
    .bind(from)
    .fetch_all(&st.pool)
    .await?;

    let mut series: HashMap<i64, Vec<Option<f64>>> = HashMap::new();
    for (cid, t, v) in rows {
        let Some(sid) = by_channel.get(&cid) else { continue };
        let i = ((t - from).num_seconds() / step) as usize;
        let s = series.entry(*sid).or_insert_with(|| vec![None; slots]);
        if i < s.len() {
            s[i] = Some((v * 1000.0).round() / 1000.0);
        }
    }
    Ok(Json(json!({ "from": from.timestamp(), "step": step, "series": series })))
}

#[derive(Deserialize)]
pub struct ChangesQuery {
    limit: Option<i64>,
}

pub async fn changes(State(st): State<AppState>, Query(q): Query<ChangesQuery>) -> ApiResult<Json<Value>> {
    let rows: Vec<(DateTime<Utc>, i64, String, String, Option<String>)> = sqlx::query_as(
        "SELECT time, sensor_id, old_status::text, new_status::text, message FROM state_changes
         WHERE time > now() - interval '7 days' ORDER BY time DESC LIMIT $1",
    )
    .bind(q.limit.unwrap_or(50).clamp(1, 500))
    .fetch_all(&st.pool)
    .await?;
    let out: Vec<Value> = rows
        .into_iter()
        .map(|(t, id, o, n, m)| json!({ "time": t, "sensor_id": id, "old": o, "new": n, "message": m }))
        .collect();
    Ok(Json(json!(out)))
}

// ---------------------------------------------------------------
// Statische Dateien (aus ui/dist ins Binary eingebettet)
// ---------------------------------------------------------------

#[derive(rust_embed::Embed)]
#[folder = "ui/dist"]
#[allow_missing = true]
struct Assets;

pub async fn static_file(uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    let (file, path) = match Assets::get(path).filter(|_| !path.is_empty()) {
        Some(f) => (f, path),
        // SPA: alles Unbekannte liefert index.html (Routing per Hash im Browser)
        None => match Assets::get("index.html") {
            Some(f) => (f, "index.html"),
            None => return (StatusCode::NOT_FOUND, "Oberfläche nicht gebaut (ui/dist fehlt)").into_response(),
        },
    };
    let mime = file.metadata.mimetype().to_string();
    // Dateien unter assets/ haben einen Hash im Namen und ändern sich nie
    let cache = if path.starts_with("assets/") { "public, max-age=31536000, immutable" } else { "no-cache" };
    let mut res = (StatusCode::OK, file.data).into_response();
    let h = res.headers_mut();
    if let Ok(v) = HeaderValue::from_str(&mime) {
        h.insert(header::CONTENT_TYPE, v);
    }
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    res
}
