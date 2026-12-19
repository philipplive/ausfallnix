//! Baum mit aggregiertem Status

use std::collections::BTreeMap;

use serde_json::Map;

use super::*;

#[derive(Deserialize, Default, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct TreeQuery {
    /// Sensoren in der Ausgabe weglassen (nur Zähler)
    #[serde(default)]
    compact: bool,
    /// Startgruppe (Standard: Root)
    group_id: Option<i64>,
}

#[derive(Default, Clone)]
struct Counts(HashMap<Status, u32>);

impl Counts {
    fn add(&mut self, s: Status, n: u32) {
        *self.0.entry(s).or_default() += n;
    }

    fn merge(&mut self, o: &Counts) {
        for (s, n) in &o.0 {
            self.add(*s, *n);
        }
    }

    fn worst(&self) -> Status {
        self.0.keys().copied().max_by_key(|s| s.severity()).unwrap_or(Status::Unknown)
    }

    fn by_status(&self) -> BTreeMap<&'static str, u32> {
        self.0.iter().map(|(s, n)| (s.as_str(), *n)).collect()
    }
}

#[derive(Serialize, ToSchema)]
pub struct TreeSensor {
    id: i64,
    name: String,
    #[serde(rename = "type")]
    sensor_type: String,
    status: Status,
    message: Option<String>,
    /// Letzter Wert pro Kanal; `null`, solange der Sensor noch nie geprüft wurde
    #[schema(value_type = Option<Object>)]
    last_values: Option<Map<String, Value>>,
}

#[derive(Serialize, ToSchema)]
pub struct TreeDevice {
    id: i64,
    name: String,
    host: String,
    paused: bool,
    /// Schlimmster Status der Sensoren
    status: Status,
    /// Anzahl Sensoren pro Status, z.B. `{"up": 4, "down": 1}`
    #[schema(value_type = HashMap<String, u32>)]
    counts: BTreeMap<&'static str, u32>,
    /// Fehlt mit `compact=true`
    #[serde(skip_serializing_if = "Option::is_none")]
    sensors: Option<Vec<TreeSensor>>,
}

#[derive(Serialize, ToSchema)]
pub struct TreeGroup {
    id: i64,
    name: String,
    paused: bool,
    /// Schlimmster Status aller Sensoren darunter
    status: Status,
    /// Anzahl Sensoren pro Status über alle Ebenen darunter
    #[schema(value_type = HashMap<String, u32>)]
    counts: BTreeMap<&'static str, u32>,
    #[schema(no_recursion)]
    groups: Vec<TreeGroup>,
    devices: Vec<TreeDevice>,
}

type GroupRow = (i64, Option<i64>, String, bool, i32);
type DeviceRow = (i64, i64, String, String, bool);
type SensorRow = (i64, i64, String, String);

/// Baum mit aggregiertem Status
///
/// Gruppen, Geräte und Sensoren ab einer Startgruppe. Jede Ebene trägt den schlimmsten Status darunter und die Zähler pro Status.
#[utoipa::path(
    get,
    path = "/tree",
    tag = "Übersicht",
    params(TreeQuery),
    responses(
        (status = 200, description = "Die Startgruppe mit allem darunter", body = TreeGroup),
        (status = 404, description = "Gruppe nicht gefunden", body = ErrorBody),
    )
)]
pub async fn tree(State(st): State<AppState>, Query(q): Query<TreeQuery>) -> ApiResult<Json<TreeGroup>> {
    let groups: Vec<GroupRow> = sqlx::query_as("SELECT id, parent_id, name, paused, position FROM groups ORDER BY position, name")
        .fetch_all(&st.pool)
        .await?;
    let devices: Vec<DeviceRow> = sqlx::query_as("SELECT id, group_id, name, host, paused FROM devices ORDER BY name, id")
        .fetch_all(&st.pool)
        .await?;
    let sensors: Vec<SensorRow> =
        sqlx::query_as("SELECT s.id, s.device_id, s.name, s.sensor_type FROM sensors s ORDER BY s.name, s.id")
            .fetch_all(&st.pool)
            .await?;
    // Status aus dem Speicher der Engine (wie in der UI)
    let live = st.engine.live_states(sensors.iter().map(|s| s.0));

    let mut sensors_by_dev: HashMap<i64, Vec<_>> = HashMap::new();
    for s in &sensors {
        sensors_by_dev.entry(s.1).or_default().push(s);
    }
    let mut devs_by_group: HashMap<i64, Vec<_>> = HashMap::new();
    for d in &devices {
        devs_by_group.entry(d.1).or_default().push(d);
    }
    let mut children: HashMap<Option<i64>, Vec<_>> = HashMap::new();
    for g in &groups {
        children.entry(g.1).or_default().push(g);
    }

    let start = match q.group_id {
        Some(id) => groups.iter().find(|g| g.0 == id).ok_or(ApiError::not_found("Gruppe"))?,
        None => groups.iter().find(|g| g.1.is_none()).ok_or(ApiError::not_found("Root-Gruppe"))?,
    };

    fn build_group(
        g: &GroupRow,
        children: &HashMap<Option<i64>, Vec<&GroupRow>>,
        devs_by_group: &HashMap<i64, Vec<&DeviceRow>>,
        sensors_by_dev: &HashMap<i64, Vec<&SensorRow>>,
        live: &HashMap<i64, LiveState>,
        compact: bool,
    ) -> (TreeGroup, Counts) {
        let mut counts = Counts::default();
        let mut sub = Vec::new();
        for c in children.get(&Some(g.0)).into_iter().flatten() {
            let (v, cc) = build_group(c, children, devs_by_group, sensors_by_dev, live, compact);
            counts.merge(&cc);
            sub.push(v);
        }
        let mut devs = Vec::new();
        for d in devs_by_group.get(&g.0).into_iter().flatten() {
            let mut dc = Counts::default();
            let mut ss = Vec::new();
            for s in sensors_by_dev.get(&d.0).into_iter().flatten() {
                let l = live.get(&s.0);
                let status = l.map_or(Status::Unknown, |l| l.status);
                dc.add(status, 1);
                if !compact {
                    ss.push(TreeSensor {
                        id: s.0,
                        name: s.2.clone(),
                        sensor_type: s.3.clone(),
                        status,
                        message: l.and_then(|l| l.message.clone()),
                        last_values: l.map(|l| l.last_values.clone()),
                    });
                }
            }
            counts.merge(&dc);
            devs.push(TreeDevice {
                id: d.0,
                name: d.2.clone(),
                host: d.3.clone(),
                paused: d.4,
                status: dc.worst(),
                counts: dc.by_status(),
                sensors: (!compact).then_some(ss),
            });
        }
        let v = TreeGroup {
            id: g.0,
            name: g.2.clone(),
            paused: g.3,
            status: counts.worst(),
            counts: counts.by_status(),
            groups: sub,
            devices: devs,
        };
        (v, counts)
    }

    let (v, _) = build_group(start, &children, &devs_by_group, &sensors_by_dev, &live, q.compact);
    Ok(Json(v))
}
