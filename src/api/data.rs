//! Zeitreihen, Ergebnisse, Statushistorie, Uptime und Statusübersicht.

use std::collections::HashMap;

use axum::Json;
use axum::extract::{Path, Query, State};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use utoipa::ToSchema;

use super::{ApiError, ApiResult, AppState, ErrorBody, ensure_object};
use crate::models::{ObjectKind, Status};

/// Akzeptiert RFC 3339, `now` oder relative Angaben wie `-24h`, `-7d`, `-30m`.
fn parse_time(s: Option<&str>, default: DateTime<Utc>) -> ApiResult<DateTime<Utc>> {
    let Some(s) = s.map(str::trim).filter(|s| !s.is_empty()) else { return Ok(default) };
    if s == "now" {
        return Ok(Utc::now());
    }
    if let Some(rel) = s.strip_prefix('-') {
        let (num, unit) = rel.split_at(rel.find(|c: char| !c.is_ascii_digit()).unwrap_or(rel.len()));
        let n: i64 = num.parse().map_err(|_| ApiError::bad(format!("Ungültige relative Zeit '{s}'")))?;
        // try_* und checked_*: riesige Werte ergeben 400 statt eines Panics
        let d = match unit {
            "s" => Duration::try_seconds(n),
            "m" => Duration::try_minutes(n),
            "h" | "" => Duration::try_hours(n),
            "d" => Duration::try_days(n),
            "w" => Duration::try_weeks(n),
            _ => return Err(ApiError::bad(format!("Ungültige Einheit in '{s}' (s, m, h, d, w)"))),
        };
        return d
            .and_then(|d| Utc::now().checked_sub_signed(d))
            .ok_or_else(|| ApiError::bad(format!("Relative Zeit '{s}' liegt ausserhalb des gültigen Bereichs")));
    }
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&Utc))
        .map_err(|_| ApiError::bad(format!("Ungültige Zeit '{s}' (RFC 3339, 'now' oder z.B. '-24h')")))
}

#[derive(Deserialize, Default)]
pub struct RangeQuery {
    from: Option<String>,
    to: Option<String>,
    /// raw | 5m | 1h | auto
    resolution: Option<String>,
    limit: Option<i64>,
    /// rows (Standard: ein Objekt pro Punkt) | columns (ein Array pro Spalte, Zeit in Unix-Sekunden)
    format: Option<String>,
    /// Höchstzahl Punkte pro Kanal. Aggregate werden dafür zu gröberen Buckets zusammengefasst.
    max_points: Option<i64>,
}

/// Bucket-Breiten (Sekunden), auf die ausgedünnt wird: so liegen die Buckets auf runden Uhrzeiten
const NICE_STEPS: [i64; 10] = [300, 600, 900, 1800, 3600, 7200, 10_800, 21_600, 43_200, 86_400];
const DAY: i64 = 86_400;

impl RangeQuery {
    fn range(&self, default_span: Duration) -> ApiResult<(DateTime<Utc>, DateTime<Utc>)> {
        let to = parse_time(self.to.as_deref(), Utc::now())?;
        let default_from = to.checked_sub_signed(default_span).ok_or_else(|| ApiError::bad("'to' liegt ausserhalb des gültigen Bereichs"))?;
        let from = parse_time(self.from.as_deref(), default_from)?;
        if from >= to {
            return Err(ApiError::bad("'from' muss vor 'to' liegen"));
        }
        Ok((from, to))
    }

    fn resolution(&self, from: DateTime<Utc>, to: DateTime<Utc>) -> ApiResult<&'static str> {
        Ok(match self.resolution.as_deref().unwrap_or("auto") {
            "raw" => "raw",
            "5m" => "5m",
            "1h" => "1h",
            "auto" => {
                let span = to - from;
                if span <= Duration::hours(6) {
                    "raw"
                } else if span <= Duration::days(14) {
                    "5m"
                } else {
                    "1h"
                }
            }
            other => return Err(ApiError::bad(format!("Ungültige Auflösung '{other}' (raw, 5m, 1h, auto)"))),
        })
    }

    fn columns(&self) -> ApiResult<bool> {
        match self.format.as_deref().unwrap_or("rows") {
            "rows" => Ok(false),
            "columns" => Ok(true),
            other => Err(ApiError::bad(format!("Ungültiges Format '{other}' (rows, columns)"))),
        }
    }

    /// Bucket-Breite in Sekunden (`None` bei Rohdaten). Mit `max_points` wird sie so weit vergrössert,
    /// dass der Zeitraum höchstens so viele Punkte pro Kanal ergibt.
    fn step(&self, resolution: &str, from: DateTime<Utc>, to: DateTime<Utc>) -> ApiResult<Option<i64>> {
        if self.max_points.is_some_and(|m| m < 1) {
            return Err(ApiError::bad("max_points muss mindestens 1 sein"));
        }
        let base = match resolution {
            "5m" => 300,
            "1h" => 3600,
            _ => return Ok(None),
        };
        let Some(max) = self.max_points else { return Ok(Some(base)) };
        let want = ((to - from).num_seconds() as u64).div_ceil(max as u64).min(i64::MAX as u64 / 2) as i64;
        if want <= base {
            return Ok(Some(base));
        }
        let nice = NICE_STEPS.iter().copied().find(|s| *s >= want && s % base == 0);
        Ok(Some(nice.unwrap_or_else(|| (want + DAY - 1) / DAY * DAY)))
    }
}

#[derive(Serialize, sqlx::FromRow, ToSchema)]
pub struct Point {
    #[serde(skip)]
    channel_id: i64,
    /// Zeitpunkt der Messung bzw. Beginn des Buckets
    time: DateTime<Utc>,
    /// Mittelwert des Buckets; bei Rohdaten der Messwert (dann sind `min` und `max` gleich)
    avg: f64,
    min: f64,
    max: f64,
}

/// `step`: Bucket-Breite in Sekunden aus [`RangeQuery::step`]. Ist sie grösser als die der Tabelle,
/// werden die Aggregate zusammengefasst (Mittelwert gewichtet nach Anzahl Messungen).
async fn fetch_points(
    pool: &PgPool,
    channel_ids: &[i64],
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    resolution: &str,
    step: Option<i64>,
) -> ApiResult<Vec<Point>> {
    let base = if resolution == "5m" { 300 } else { 3600 };
    if let Some(step) = step.filter(|s| resolution != "raw" && *s > base) {
        let table = if resolution == "5m" { "measurements_5m" } else { "measurements_1h" };
        let width = sqlx::postgres::types::PgInterval { months: 0, days: 0, microseconds: step.saturating_mul(1_000_000) };
        return Ok(sqlx::query_as(&format!(
            "SELECT channel_id, time_bucket($4, bucket) AS time,
                    (sum(avg * samples) / sum(samples))::float8 AS avg, min(min) AS min, max(max) AS max
             FROM {table}
             WHERE channel_id = ANY($1) AND bucket >= $2 AND bucket < $3
             GROUP BY 1, 2 ORDER BY 2 LIMIT 200000"
        ))
        .bind(channel_ids)
        .bind(from)
        .bind(to)
        .bind(width)
        .fetch_all(pool)
        .await?);
    }
    let sql = match resolution {
        "raw" => {
            "SELECT channel_id, time, value AS avg, value AS min, value AS max FROM measurements
             WHERE channel_id = ANY($1) AND time >= $2 AND time < $3 ORDER BY time LIMIT 200000"
        }
        "5m" => {
            "SELECT channel_id, bucket AS time, avg, min, max FROM measurements_5m
             WHERE channel_id = ANY($1) AND bucket >= $2 AND bucket < $3 ORDER BY bucket LIMIT 200000"
        }
        _ => {
            "SELECT channel_id, bucket AS time, avg, min, max FROM measurements_1h
             WHERE channel_id = ANY($1) AND bucket >= $2 AND bucket < $3 ORDER BY bucket LIMIT 200000"
        }
    };
    Ok(sqlx::query_as(sql).bind(channel_ids).bind(from).bind(to).fetch_all(pool).await?)
}

/// Zeitachse der spaltenweisen Ausgabe in Unix-Sekunden: Buckets ganzzahlig, Rohdaten mit Millisekunden
#[derive(Serialize, ToSchema)]
#[serde(untagged)]
pub enum Times {
    Buckets(Vec<i64>),
    Exact(Vec<f64>),
}

/// Punkte eines Kanals spaltenweise (`format=columns`): kompakter als ein Objekt pro Punkt und
/// ohne Umweg in Chart-Bibliotheken verwendbar. Bei Rohdaten entfallen `min` und `max` (= `avg`).
#[derive(Serialize, ToSchema)]
pub struct Columns {
    /// Unix-Sekunden: bei Aggregaten ganzzahlig (Beginn des Buckets), bei Rohdaten mit Millisekunden
    t: Times,
    avg: Vec<f64>,
    /// Fehlt bei Rohdaten (= `avg`)
    #[serde(skip_serializing_if = "Option::is_none")]
    min: Option<Vec<f64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max: Option<Vec<f64>>,
}

impl Columns {
    fn new(points: &[Point], raw: bool) -> Self {
        if raw {
            return Self {
                t: Times::Exact(points.iter().map(|p| p.time.timestamp_millis() as f64 / 1000.0).collect()),
                avg: points.iter().map(|p| p.avg).collect(),
                min: None,
                max: None,
            };
        }
        Self {
            t: Times::Buckets(points.iter().map(|p| p.time.timestamp()).collect()),
            // Mittelwerte haben sonst bis zu 17 Stellen; 6 signifikante reichen für jede Darstellung
            avg: points.iter().map(|p| round_sig(p.avg)).collect(),
            min: Some(points.iter().map(|p| p.min).collect()),
            max: Some(points.iter().map(|p| p.max).collect()),
        }
    }
}

/// Rundet auf 6 signifikante Stellen.
fn round_sig(v: f64) -> f64 {
    if v == 0.0 || !v.is_finite() {
        return v;
    }
    let digits = 5 - v.abs().log10().floor() as i32;
    // Durch eine Zehnerpotenz teilen bzw. mit ihr multiplizieren ergibt die kürzeste Dezimaldarstellung
    if digits >= 0 {
        let f = 10f64.powi(digits);
        (v * f).round() / f
    } else {
        let f = 10f64.powi(-digits);
        (v / f).round() * f
    }
}

#[derive(Serialize, sqlx::FromRow, ToSchema)]
pub struct ChannelInfo {
    id: i64,
    key: String,
    name: String,
    unit: Option<String>,
    is_primary: bool,
}

/// Antwort von `/channels/{id}/data?format=columns`
#[derive(Serialize, ToSchema)]
pub struct ChannelColumns {
    channel: ChannelInfo,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    /// Verwendete Auflösung: `raw`, `5m` oder `1h`
    resolution: &'static str,
    /// Bucket-Breite in Sekunden; `null` bei Rohdaten
    step: Option<i64>,
    columns: Columns,
}

/// Antwort von `/channels/{id}/data` (Standard, `format=rows`)
#[derive(Serialize, ToSchema)]
pub struct ChannelRows {
    channel: ChannelInfo,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    /// Verwendete Auflösung: `raw`, `5m` oder `1h`
    resolution: &'static str,
    /// Bucket-Breite in Sekunden; `null` bei Rohdaten
    step: Option<i64>,
    points: Vec<Point>,
}

#[derive(Serialize, ToSchema)]
#[serde(untagged)]
pub enum ChannelData {
    Rows(ChannelRows),
    Columns(ChannelColumns),
}

#[derive(Serialize, ToSchema)]
pub struct SeriesColumns {
    channel: ChannelInfo,
    columns: Columns,
}

/// Antwort von `/sensors/{id}/data?format=columns`
#[derive(Serialize, ToSchema)]
pub struct SensorColumns {
    sensor_id: i64,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    resolution: &'static str,
    step: Option<i64>,
    channels: Vec<SeriesColumns>,
}

#[derive(Serialize, ToSchema)]
pub struct SeriesRows {
    channel: ChannelInfo,
    points: Vec<Point>,
}

/// Antwort von `/sensors/{id}/data` (Standard, `format=rows`)
#[derive(Serialize, ToSchema)]
pub struct SensorRows {
    sensor_id: i64,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    resolution: &'static str,
    step: Option<i64>,
    channels: Vec<SeriesRows>,
}

#[derive(Serialize, ToSchema)]
#[serde(untagged)]
pub enum SensorData {
    Rows(SensorRows),
    Columns(SensorColumns),
}

/// Messwerte eines Kanals
///
/// Ohne `resolution` wählt der Zeitraum die Auflösung: bis 6 Stunden Rohdaten, bis 14 Tage 5-Minuten-,
/// darüber Stundenwerte. Höchstens 200000 Punkte.
#[utoipa::path(
    get,
    path = "/channels/{id}/data",
    tag = "Daten",
    params(
        ("id" = i64, Path, description = "ID des Kanals"),
        ("from" = Option<String>, Query, description = "Beginn: RFC 3339 oder relativ wie `-24h`, `-7d`, `-30m` (Standard: 24 Stunden vor `to`)"),
        ("to" = Option<String>, Query, description = "Ende: RFC 3339, `now` oder relativ (Standard: jetzt)"),
        ("resolution" = Option<String>, Query, description = "`raw`, `5m`, `1h` oder `auto` (Standard)"),
        ("format" = Option<String>, Query, description = "`rows` (Standard: ein Objekt pro Punkt) oder `columns` (ein Array pro Spalte, Zeit in Unix-Sekunden)"),
        ("max_points" = Option<i64>, Query, description = "Höchstzahl Punkte pro Kanal; Aggregate werden dafür zu gröberen Buckets zusammengefasst"),
    ),
    responses(
        (status = 200, description = "Messwerte, aufsteigend nach Zeit; Form je nach `format`", body = ChannelData),
        (status = 400, description = "Ungültiger Zeitraum oder Parameter", body = ErrorBody),
        (status = 404, description = "Kanal nicht gefunden", body = ErrorBody),
    )
)]
pub async fn channel_data(State(st): State<AppState>, Path(id): Path<i64>, Query(q): Query<RangeQuery>) -> ApiResult<Json<ChannelData>> {
    let ch: ChannelInfo = sqlx::query_as("SELECT id, key, name, unit, is_primary FROM channels WHERE id = $1")
        .bind(id)
        .fetch_optional(&st.pool)
        .await?
        .ok_or(ApiError::not_found("Kanal"))?;
    let (from, to) = q.range(Duration::hours(24))?;
    let res = q.resolution(from, to)?;
    let step = q.step(res, from, to)?;
    let columns = q.columns()?;
    let points = fetch_points(&st.pool, &[id], from, to, res, step).await?;
    if columns {
        let columns = Columns::new(&points, res == "raw");
        return Ok(Json(ChannelData::Columns(ChannelColumns { channel: ch, from, to, resolution: res, step, columns })));
    }
    Ok(Json(ChannelData::Rows(ChannelRows { channel: ch, from, to, resolution: res, step, points })))
}

/// Messwerte aller Kanäle eines Sensors
///
/// Wie `/channels/{id}/data`, für alle nicht ausgeblendeten Kanäle auf einmal.
#[utoipa::path(
    get,
    path = "/sensors/{id}/data",
    tag = "Daten",
    params(
        ("id" = i64, Path, description = "ID des Sensors"),
        ("from" = Option<String>, Query, description = "Beginn: RFC 3339 oder relativ wie `-24h`, `-7d`, `-30m` (Standard: 24 Stunden vor `to`)"),
        ("to" = Option<String>, Query, description = "Ende: RFC 3339, `now` oder relativ (Standard: jetzt)"),
        ("resolution" = Option<String>, Query, description = "`raw`, `5m`, `1h` oder `auto` (Standard)"),
        ("format" = Option<String>, Query, description = "`rows` (Standard: ein Objekt pro Punkt) oder `columns` (ein Array pro Spalte, Zeit in Unix-Sekunden)"),
        ("max_points" = Option<i64>, Query, description = "Höchstzahl Punkte pro Kanal; Aggregate werden dafür zu gröberen Buckets zusammengefasst"),
    ),
    responses(
        (status = 200, description = "Messwerte pro Kanal, der Hauptkanal zuerst; Form je nach `format`", body = SensorData),
        (status = 400, description = "Ungültiger Zeitraum oder Parameter", body = ErrorBody),
        (status = 404, description = "Sensor nicht gefunden", body = ErrorBody),
    )
)]
pub async fn sensor_data(State(st): State<AppState>, Path(id): Path<i64>, Query(q): Query<RangeQuery>) -> ApiResult<Json<SensorData>> {
    ensure_object(&st.pool, ObjectKind::Sensor, id).await?;
    let channels: Vec<ChannelInfo> = sqlx::query_as(
        "SELECT id, key, name, unit, is_primary FROM channels WHERE sensor_id = $1 AND NOT hidden ORDER BY is_primary DESC, id",
    )
    .bind(id)
    .fetch_all(&st.pool)
    .await?;
    let (from, to) = q.range(Duration::hours(24))?;
    let res = q.resolution(from, to)?;
    let step = q.step(res, from, to)?;
    let columns = q.columns()?;
    let ids: Vec<i64> = channels.iter().map(|c| c.id).collect();
    let mut by_channel: HashMap<i64, Vec<Point>> = HashMap::new();
    for p in fetch_points(&st.pool, &ids, from, to, res, step).await? {
        by_channel.entry(p.channel_id).or_default().push(p);
    }
    if columns {
        // Direkt serialisieren (kein Umweg über `Value`): bei langen Zeiträumen sind das viele Zahlen
        let channels = channels
            .into_iter()
            .map(|c| {
                let pts = by_channel.remove(&c.id).unwrap_or_default();
                SeriesColumns { columns: Columns::new(&pts, res == "raw"), channel: c }
            })
            .collect();
        return Ok(Json(SensorData::Columns(SensorColumns { sensor_id: id, from, to, resolution: res, step, channels })));
    }
    let channels = channels
        .into_iter()
        .map(|c| SeriesRows { points: by_channel.remove(&c.id).unwrap_or_default(), channel: c })
        .collect();
    Ok(Json(SensorData::Rows(SensorRows { sensor_id: id, from, to, resolution: res, step, channels })))
}

#[derive(Serialize, sqlx::FromRow, ToSchema)]
pub struct ResultRow {
    time: DateTime<Utc>,
    #[schema(value_type = Status)]
    status: String,
    /// Dauer der Prüfung
    duration_ms: Option<i32>,
    message: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct Results {
    sensor_id: i64,
    results: Vec<ResultRow>,
}

/// Einzelergebnisse eines Sensors
///
/// Jede Prüfung mit Status, Dauer und Meldung. Standard: die letzten 24 Stunden, höchstens 100 Einträge.
/// Einzelergebnisse werden 30 Tage aufbewahrt.
#[utoipa::path(
    get,
    path = "/sensors/{id}/results",
    tag = "Daten",
    params(
        ("id" = i64, Path, description = "ID des Sensors"),
        ("from" = Option<String>, Query, description = "Beginn: RFC 3339 oder relativ wie `-24h`, `-7d` (Standard: 24 Stunden vor `to`)"),
        ("to" = Option<String>, Query, description = "Ende: RFC 3339, `now` oder relativ (Standard: jetzt)"),
        ("limit" = Option<i64>, Query, description = "Höchstzahl Einträge, 1 bis 10000 (Standard 100)"),
    ),
    responses(
        (status = 200, description = "Ergebnisse, das neueste zuerst", body = Results),
        (status = 400, description = "Ungültiger Zeitraum", body = ErrorBody),
        (status = 404, description = "Sensor nicht gefunden", body = ErrorBody),
    )
)]
pub async fn results(State(st): State<AppState>, Path(id): Path<i64>, Query(q): Query<RangeQuery>) -> ApiResult<Json<Results>> {
    ensure_object(&st.pool, ObjectKind::Sensor, id).await?;
    let (from, to) = q.range(Duration::hours(24))?;
    let rows: Vec<ResultRow> = sqlx::query_as(
        "SELECT time, status::text AS status, duration_ms, message FROM sensor_results
         WHERE sensor_id = $1 AND time >= $2 AND time < $3 ORDER BY time DESC LIMIT $4",
    )
    .bind(id)
    .bind(from)
    .bind(to)
    .bind(q.limit.unwrap_or(100).clamp(1, 10_000))
    .fetch_all(&st.pool)
    .await?;
    Ok(Json(Results { sensor_id: id, results: rows }))
}

#[derive(Serialize, sqlx::FromRow, ToSchema)]
pub struct ChangeRow {
    time: DateTime<Utc>,
    #[schema(value_type = Status)]
    old_status: String,
    #[schema(value_type = Status)]
    new_status: String,
    message: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct History {
    sensor_id: i64,
    changes: Vec<ChangeRow>,
}

/// Statuswechsel eines Sensors
///
/// Standard: die letzten 30 Tage, höchstens 500 Einträge.
#[utoipa::path(
    get,
    path = "/sensors/{id}/history",
    tag = "Daten",
    params(
        ("id" = i64, Path, description = "ID des Sensors"),
        ("from" = Option<String>, Query, description = "Beginn: RFC 3339 oder relativ wie `-24h`, `-7d` (Standard: 30 Tage vor `to`)"),
        ("to" = Option<String>, Query, description = "Ende: RFC 3339, `now` oder relativ (Standard: jetzt)"),
        ("limit" = Option<i64>, Query, description = "Höchstzahl Einträge, 1 bis 10000 (Standard 500)"),
    ),
    responses(
        (status = 200, description = "Statuswechsel, der neueste zuerst", body = History),
        (status = 400, description = "Ungültiger Zeitraum", body = ErrorBody),
        (status = 404, description = "Sensor nicht gefunden", body = ErrorBody),
    )
)]
pub async fn history(State(st): State<AppState>, Path(id): Path<i64>, Query(q): Query<RangeQuery>) -> ApiResult<Json<History>> {
    ensure_object(&st.pool, ObjectKind::Sensor, id).await?;
    let (from, to) = q.range(Duration::days(30))?;
    let rows: Vec<ChangeRow> = sqlx::query_as(
        "SELECT time, old_status::text AS old_status, new_status::text AS new_status, message FROM state_changes
         WHERE sensor_id = $1 AND time >= $2 AND time < $3 ORDER BY time DESC LIMIT $4",
    )
    .bind(id)
    .bind(from)
    .bind(to)
    .bind(q.limit.unwrap_or(500).clamp(1, 10_000))
    .fetch_all(&st.pool)
    .await?;
    Ok(Json(History { sensor_id: id, changes: rows }))
}

#[derive(Serialize, ToSchema)]
pub struct Uptime {
    sensor_id: i64,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    /// Sekunden pro Status im Zeitraum, z.B. `{"up": 2591000.0, "down": 1000.0}`
    seconds: HashMap<String, f64>,
    /// `null`, wenn der Sensor im Zeitraum weder `up` noch `down` war
    uptime_percent: Option<f64>,
    /// Formel der Berechnung
    note: &'static str,
}

/// Uptime aus den Statuswechseln: Zeitanteile pro Status im Zeitraum.
#[utoipa::path(
    get,
    path = "/sensors/{id}/uptime",
    tag = "Daten",
    summary = "Uptime eines Sensors",
    description = "Zeitanteile pro Status aus den Statuswechseln. Standard: die letzten 30 Tage.",
    params(
        ("id" = i64, Path, description = "ID des Sensors"),
        ("from" = Option<String>, Query, description = "Beginn: RFC 3339 oder relativ wie `-30d` (Standard: 30 Tage vor `to`)"),
        ("to" = Option<String>, Query, description = "Ende: RFC 3339, `now` oder relativ (Standard: jetzt)"),
    ),
    responses(
        (status = 200, description = "Sekunden pro Status und Uptime in Prozent", body = Uptime),
        (status = 400, description = "Ungültiger Zeitraum", body = ErrorBody),
        (status = 404, description = "Sensor nicht gefunden", body = ErrorBody),
    )
)]
pub async fn uptime(State(st): State<AppState>, Path(id): Path<i64>, Query(q): Query<RangeQuery>) -> ApiResult<Json<Uptime>> {
    ensure_object(&st.pool, ObjectKind::Sensor, id).await?;
    let (from, to) = q.range(Duration::days(30))?;
    let rows: Vec<(String, f64)> = sqlx::query_as(
        "WITH prev AS (
            SELECT sc.new_status, $2::timestamptz AS time FROM state_changes sc
            WHERE sc.sensor_id = $1 AND sc.time < $2 ORDER BY sc.time DESC LIMIT 1
         ), changes AS (
            SELECT new_status, time FROM state_changes WHERE sensor_id = $1 AND time >= $2 AND time < $3
            UNION ALL SELECT * FROM prev
         ), seg AS (
            SELECT new_status, time AS s, coalesce(lead(time) OVER (ORDER BY time), least($3::timestamptz, now())) AS e
            FROM changes
         )
         SELECT new_status::text, sum(extract(epoch FROM e - s))::float8 FROM seg WHERE e > s GROUP BY new_status",
    )
    .bind(id)
    .bind(from)
    .bind(to)
    .fetch_all(&st.pool)
    .await?;

    let secs: HashMap<String, f64> = rows.into_iter().collect();
    let get = |k: &str| secs.get(k).copied().unwrap_or(0.0);
    let up = get("up") + get("warning") + get("unusual");
    let down = get("down") + get("down_ack");
    let uptime_percent = if up + down > 0.0 { Some((up / (up + down) * 100_000.0).round() / 1000.0) } else { None };
    Ok(Json(Uptime {
        sensor_id: id,
        from,
        to,
        seconds: secs,
        uptime_percent,
        note: "uptime = (up+warning+unusual) / (up+warning+unusual+down); paused/unknown werden nicht gezählt",
    }))
}

#[derive(Serialize, sqlx::FromRow, ToSchema)]
pub struct Problem {
    id: i64,
    name: String,
    device_id: i64,
    device_name: String,
    host: String,
    #[serde(skip)]
    priority: i16,
    // aus dem Speicher der Engine
    #[sqlx(skip)]
    status: Status,
    #[sqlx(skip)]
    status_since: DateTime<Utc>,
    #[sqlx(skip)]
    message: Option<String>,
}

/// Reihenfolge der Problemliste
fn problem_rank(s: Status) -> Option<u8> {
    match s {
        Status::Down => Some(0),
        Status::DownAck => Some(1),
        Status::Warning => Some(2),
        Status::Unusual => Some(3),
        _ => None,
    }
}

#[derive(Serialize, ToSchema)]
pub struct StatusSummary {
    groups: i64,
    devices: i64,
    sensors: usize,
    /// Anzahl Sensoren pro Status, z.B. `{"up": 120, "down": 2}`
    by_status: HashMap<&'static str, i64>,
    /// Sensoren in `down`, `down_ack`, `warning` oder `unusual`: nach Schwere, Priorität und Dauer sortiert
    problems: Vec<Problem>,
}

/// Statusübersicht. Status kommt aus dem Speicher der Engine (wie in der UI), nicht aus `sensor_state`.
#[utoipa::path(
    get,
    path = "/status",
    tag = "Übersicht",
    summary = "Statusübersicht",
    description = "Anzahl Objekte, Sensoren pro Status und die Liste der aktuellen Probleme (höchstens 200).",
    responses((status = 200, description = "Aktueller Stand aus dem Speicher", body = StatusSummary))
)]
pub async fn status_summary(State(st): State<AppState>) -> ApiResult<Json<StatusSummary>> {
    let ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM sensors").fetch_all(&st.pool).await?;
    let (groups, devices): (i64, i64) =
        sqlx::query_as("SELECT (SELECT count(*) FROM groups), (SELECT count(*) FROM devices)")
            .fetch_one(&st.pool)
            .await?;

    let mut live = st.engine.live_states(ids.iter().copied());
    let mut counts: HashMap<Status, i64> = HashMap::new();
    for id in &ids {
        *counts.entry(live.get(id).map_or(Status::Unknown, |l| l.status)).or_default() += 1;
    }
    live.retain(|_, l| problem_rank(l.status).is_some());

    let problem_ids: Vec<i64> = live.keys().copied().collect();
    let mut problems: Vec<Problem> = sqlx::query_as(
        "SELECT s.id, s.name, d.id AS device_id, d.name AS device_name, d.host, s.priority
         FROM sensors s JOIN devices d ON d.id = s.device_id
         WHERE s.id = ANY($1)",
    )
    .bind(&problem_ids)
    .fetch_all(&st.pool)
    .await?;
    for p in &mut problems {
        if let Some(l) = live.remove(&p.id) {
            p.status = l.status;
            p.status_since = l.status_since;
            p.message = l.message;
        }
    }
    problems.sort_by(|a, b| {
        problem_rank(a.status)
            .cmp(&problem_rank(b.status))
            .then(b.priority.cmp(&a.priority))
            .then(a.status_since.cmp(&b.status_since))
    });
    problems.truncate(200);

    Ok(Json(StatusSummary {
        groups,
        devices,
        sensors: ids.len(),
        by_status: counts.into_iter().map(|(s, n)| (s.as_str(), n)).collect(),
        problems,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(resolution: &str, hours: i64, max_points: Option<i64>) -> Option<i64> {
        let to = Utc::now();
        let q = RangeQuery { max_points, ..Default::default() };
        q.step(resolution, to - Duration::hours(hours), to).unwrap()
    }

    #[test]
    fn step_widens_buckets_to_max_points() {
        assert_eq!(step("raw", 6, Some(100)), None);
        // Ohne max_points und wenn es ohnehin reicht: Breite der Tabelle
        assert_eq!(step("5m", 24, None), Some(300));
        assert_eq!(step("5m", 24, Some(1500)), Some(300));
        assert_eq!(step("1h", 30 * 24, Some(1500)), Some(3600));
        // 7 Tage in 5-Minuten-Buckets wären 2016 Punkte
        assert_eq!(step("5m", 7 * 24, Some(1500)), Some(600));
        // 1 Jahr in Stunden wären 8760 Punkte; 21'024 s -> nächste runde Breite 6 h
        assert_eq!(step("1h", 365 * 24, Some(1500)), Some(21_600));
        // Stundenaggregate lassen sich nicht zu 30 min zusammenfassen
        assert_eq!(step("1h", 100, Some(150)), Some(3600));
        assert_eq!(step("1h", 100, Some(60)), Some(7200));
        // Über einem Tag: ganze Tage
        assert_eq!(step("1h", 5 * 365 * 24, Some(100)), Some(19 * DAY));
        let q = RangeQuery { max_points: Some(0), ..Default::default() };
        assert!(q.step("1h", Utc::now() - Duration::hours(1), Utc::now()).is_err());
    }

    #[test]
    fn round_sig_keeps_six_digits() {
        assert_eq!(round_sig(12.346_666_666_7), 12.3467);
        assert_eq!(round_sig(0.001_234_567_89), 0.001_234_57);
        assert_eq!(round_sig(1_234_567_890.0), 1_234_570_000.0);
        assert_eq!(round_sig(-99.999_999), -100.0);
        assert_eq!(round_sig(200.0), 200.0);
        assert_eq!(round_sig(0.0), 0.0);
        assert_eq!(serde_json::to_string(&round_sig(1.0 / 3.0)).unwrap(), "0.333333");
    }
}
