//! Baum mit aggregiertem Status

use super::*;

#[derive(Deserialize, Default)]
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

    fn json(&self) -> Value {
        Value::Object(self.0.iter().map(|(s, n)| (s.as_str().to_string(), json!(n))).collect())
    }
}

pub async fn tree(State(st): State<AppState>, Query(q): Query<TreeQuery>) -> ApiResult<Json<Value>> {
    let groups: Vec<(i64, Option<i64>, String, bool, i32)> =
        sqlx::query_as("SELECT id, parent_id, name, paused, position FROM groups ORDER BY position, name")
            .fetch_all(&st.pool)
            .await?;
    let devices: Vec<(i64, i64, String, String, bool)> =
        sqlx::query_as("SELECT id, group_id, name, host, paused FROM devices ORDER BY name, id")
            .fetch_all(&st.pool)
            .await?;
    let sensors: Vec<(i64, i64, String, String)> =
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
        g: &(i64, Option<i64>, String, bool, i32),
        children: &HashMap<Option<i64>, Vec<&(i64, Option<i64>, String, bool, i32)>>,
        devs_by_group: &HashMap<i64, Vec<&(i64, i64, String, String, bool)>>,
        sensors_by_dev: &HashMap<i64, Vec<&(i64, i64, String, String)>>,
        live: &HashMap<i64, LiveState>,
        compact: bool,
    ) -> (Value, Counts) {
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
                    ss.push(json!({
                        "id": s.0, "name": s.2, "type": s.3, "status": status,
                        "message": l.and_then(|l| l.message.as_deref()),
                        "last_values": l.map(|l| &l.last_values),
                    }));
                }
            }
            counts.merge(&dc);
            let mut dv = json!({ "id": d.0, "name": d.2, "host": d.3, "paused": d.4, "status": dc.worst(), "counts": dc.json() });
            if !compact {
                dv["sensors"] = Value::Array(ss);
            }
            devs.push(dv);
        }
        let v = json!({
            "id": g.0, "name": g.2, "paused": g.3,
            "status": counts.worst(), "counts": counts.json(),
            "groups": sub, "devices": devs,
        });
        (v, counts)
    }

    let (v, _) = build_group(start, &children, &devs_by_group, &sensors_by_dev, &live, q.compact);
    Ok(Json(v))
}
