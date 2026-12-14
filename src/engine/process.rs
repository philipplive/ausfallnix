//! Auswertung eines Ergebnisses: Limits, Statuswechsel, Benachrichtigungen und Schreiben.

use super::*;

impl Engine {
    pub(super) async fn process(self: &Arc<Self>, def: &Arc<SensorDef>, outcome: Outcome, elapsed: Duration) {
        let now = Utc::now();

        // Neue Kanäle anlegen (ausserhalb des Locks)
        let missing: Vec<ChannelSpec> = {
            let rt = self.runtime.lock().unwrap();
            let known = rt.get(&def.id).map(|r| &r.channel_ids);
            outcome
                .values
                .iter()
                .filter(|v| {
                    !def.channels.contains_key(v.spec.key.as_ref())
                        && !known.is_some_and(|k| k.contains_key(v.spec.key.as_ref()))
                })
                .map(|v| v.spec.clone())
                .collect()
        };
        let mut created = Vec::new();
        for spec in missing {
            match self.ensure_channel(def.id, &spec).await {
                Ok(c) => created.push((spec.key.to_string(), c)),
                Err(e) => tracing::error!(sensor = def.id, channel = %spec.key, error = %e, "creating channel failed"),
            }
        }
        if !created.is_empty() {
            // Neue Kanäle gesammelt in die Topologie übernehmen (Limits, UI-Anzeige von Wert und Einheit).
            // Kein voller Reload: nach einem grossen Import legt fast jeder Erstcheck Kanäle an.
            self.new_channels
                .lock()
                .unwrap()
                .extend(created.iter().map(|(k, c)| (def.id, k.clone(), c.clone())));
        }

        let mut measurements = Vec::new();
        let (old, new, message, row, was_failing, is_failing) = {
            let mut rt = self.runtime.lock().unwrap();
            let r = rt.entry(def.id).or_insert_with(Runtime::new);
            r.channel_ids.extend(created.into_iter().map(|(k, c)| (k, c.id)));
            let was_failing = r.consecutive_fail > 0;

            let mut values = Map::new();
            let mut limit_status = Status::Up;
            let mut limit_msg: Option<String> = None;
            for v in &outcome.values {
                let key = v.spec.key.as_ref();
                let (cid, limits) = match def.channels.get(key) {
                    Some(c) => (Some(c.id), Some(c.limits.clone())),
                    None => (r.channel_ids.get(key).copied(), v.spec.default_limits.clone()),
                };
                if let Some(cid) = cid {
                    measurements.push((cid, v.value));
                }
                values.insert(key.to_string(), json!(v.value));
                if let Some(l) = limits.filter(|l| l.enabled) {
                    if let Some((st, m)) = eval_limits(&l, v.value, &v.spec) {
                        if st.severity() > limit_status.severity() {
                            limit_status = st;
                            limit_msg = Some(m);
                        }
                    }
                }
            }

            let (mut new, message) = if outcome.ok {
                r.consecutive_fail = 0;
                match limit_msg {
                    Some(m) => (limit_status, format!("{m} ({})", outcome.message)),
                    None => (Status::Up, outcome.message.clone()),
                }
            } else {
                r.consecutive_fail += 1;
                let retries = i32::try_from(def.settings.retries).unwrap_or(i32::MAX);
                if r.consecutive_fail > retries {
                    (Status::Down, outcome.message.clone())
                } else {
                    (Status::Warning, format!("{} (Wiederholung {}/{})", outcome.message, r.consecutive_fail, retries))
                }
            };
            // Bestätigung bleibt bestehen, solange der Sensor down ist
            if new == Status::Down && r.status == Status::DownAck {
                new = Status::DownAck;
            }

            let old = r.status;
            if new != old {
                r.status_since = now;
                if new != Status::DownAck {
                    r.acknowledged_at = None;
                    r.ack_message = None;
                }
            }
            r.status = new;
            r.message = Some(message.clone());
            r.last_check_at = Some(now);
            if new == Status::Up {
                r.last_up_at = Some(now);
            }
            if new.is_down() {
                r.last_down_at = Some(now);
            }
            r.last_values = values;
            (old, new, message, r.to_row(def.id), was_failing, r.consecutive_fail > 0)
        };

        for (channel_id, value) in measurements {
            self.write(WriteOp::Measurement { time: now, channel_id, value }).await;
        }
        self.write(WriteOp::Result {
            time: now,
            sensor_id: def.id,
            status: new,
            duration_ms: elapsed.as_millis().min(i32::MAX as u128) as i32,
            message: message.clone(),
        })
        .await;
        if old != new {
            self.write(WriteOp::Change { time: now, sensor_id: def.id, old, new, message: Some(message.clone()) })
                .await;
            self.dispatch_notifications(def, old, new, &message, now);
        }
        // Abhängige sofort prüfen lassen, wenn dieser Sensor sie neu blockiert (down/paused) oder wieder
        // freigibt. Blockiert sind sie schon während der Wiederholungsversuche (siehe blocking_dependency);
        // dann warten sie aber ihren eigenen Takt ab, damit ein einzelner Aussetzer nicht alle umschaltet.
        let blocking = |s: Status| s.is_down() || s == Status::Paused;
        let released = (blocking(old) || was_failing) && !(blocking(new) || is_failing);
        if blocking(old) != blocking(new) || released {
            self.wake_dependents(def.id);
        }
        // Ohne Statuswechsel reicht es, den Zustand gelegentlich in die DB zu schreiben (siehe writer)
        self.write(if old != new { WriteOp::State(row) } else { WriteOp::StateLazy(row) }).await;
    }

    pub(super) fn wake_dependents(&self, sensor_id: i64) {
        let topo = self.topology();
        let Some(deps) = topo.dependents.get(&sensor_id) else { return };
        let tasks = self.tasks.lock().unwrap();
        for d in deps {
            if let Some(t) = tasks.get(d) {
                t.wake.notify_one();
            }
        }
    }
}

fn eval_limits(l: &Limits, v: f64, spec: &ChannelSpec) -> Option<(Status, String)> {
    let checks = [
        (l.max_error, Status::Down, true),
        (l.min_error, Status::Down, false),
        (l.max_warning, Status::Warning, true),
        (l.min_warning, Status::Warning, false),
    ];
    for (limit, status, is_max) in checks {
        let Some(x) = limit else { continue };
        let violated = if is_max { v > x } else { v < x };
        if violated {
            let msg = l.message.clone().unwrap_or_else(|| {
                let unit = spec.unit.as_deref().unwrap_or("");
                let kind = if status == Status::Down { "Fehlerlimit" } else { "Warnlimit" };
                let dir = if is_max { "über" } else { "unter" };
                format!("{}: {v} {unit} {dir} dem {kind} {x}", spec.name)
            });
            return Some((status, msg));
        }
    }
    None
}
