//! Sensor-Tasks: fester Takt, Warten auf einen freien Slot, Pausen und Abhängigkeiten.

use super::*;

impl Engine {
    async fn run_sensor(self: Arc<Self>, id: i64, cancel: CancellationToken, wake: Arc<Notify>, delay: Duration) {
        self.sched_waiting(id, delay);
        tokio::select! {
            _ = tokio::time::sleep(delay) => {}
            _ = wake.notified() => {}
            _ = cancel.cancelled() => return,
        }
        let Some(def) = self.topology().sensors.get(&id).cloned() else { return };
        // Probe einmal pro Task bauen (HTTP-Client, Resolver, ...). Config-Änderungen starten den Task neu.
        let probe = Probe::build(&def.sensor_type, &def.config, &def.host, &def.settings);

        // Fester Takt: der nächste Termin ist der letzte Termin plus Intervall, nicht das Ende des Checks
        // plus Intervall. Sonst wäre die Periode Intervall + Checkdauer (ein Sensor im Timeout liefe
        // z.B. alle 80 s statt alle 60 s).
        let mut due = tokio::time::Instant::now();
        loop {
            // Immer die aktuelle Definition verwenden (Pausen, Limits, Abhängigkeiten ändern sich ohne Neustart)
            let Some(def) = self.topology().sensors.get(&id).cloned() else { return };
            tokio::select! {
                _ = self.check_once(&def, &probe) => {}
                _ = cancel.cancelled() => return,
            }
            let now = tokio::time::Instant::now();
            due = next_due(due, def.settings.interval, now);
            self.sched_waiting(id, due - now);
            tokio::select! {
                _ = tokio::time::sleep_until(due) => {}
                // Ausserplanmässiger Check (Jetzt prüfen, Abhängigkeit, Pause): Takt ab jetzt neu ausrichten
                _ = wake.notified() => due = tokio::time::Instant::now(),
                _ = cancel.cancelled() => return,
            }
        }
    }

    async fn check_once(self: &Arc<Self>, def: &Arc<SensorDef>, probe: &Result<Probe, String>) {
        if let Some(msg) = def.active_pause(Utc::now()) {
            return self.set_paused(def, msg).await;
        }
        if let Some(blocker) = self.blocking_dependency(def) {
            return self.set_paused(def, format!("{DEPENDENCY_PAUSE}{blocker}")).await;
        }
        let probe = match probe {
            Ok(p) => p,
            Err(e) => return self.process(def, Outcome::down(format!("Konfigurationsfehler: {e}")), Duration::ZERO).await,
        };

        let outcome;
        let elapsed;
        {
            self.sched_phase(def.id, sched::Phase::Queued);
            let Ok(_permit) = self.semaphore.acquire().await else { return };
            self.sched_phase(def.id, sched::Phase::Running);
            // Dauer erst ab freiem Slot messen (Wartezeit auf den Slot gehört nicht zur Antwortzeit)
            let start = Instant::now();
            // Probes halten ihr Timeout selbst ein; das hier ist nur das Sicherheitsnetz
            outcome = match tokio::time::timeout(def.settings.timeout + Duration::from_secs(5), probe.run()).await {
                Ok(o) => o,
                Err(_) => Outcome::down("Zeitüberschreitung"),
            };
            elapsed = start.elapsed();
        }
        self.sched_done(def.id, elapsed);
        self.process(def, outcome, elapsed).await;
    }

    /// Startet den Sensor-Task und startet ihn nach einem Panic neu. Ohne das bliebe der Sensor
    /// still auf seinem letzten Status stehen (der Task stünde weiter in `tasks`).
    pub(super) async fn supervise_sensor(self: Arc<Self>, id: i64, cancel: CancellationToken, wake: Arc<Notify>, delay: Duration) {
        use futures_util::FutureExt;
        let mut delay = delay;
        loop {
            let run = Arc::clone(&self).run_sensor(id, cancel.clone(), Arc::clone(&wake), delay);
            if std::panic::AssertUnwindSafe(run).catch_unwind().await.is_ok() || cancel.is_cancelled() {
                return;
            }
            tracing::error!(sensor = id, "sensor task panicked, restarting in 30 s");
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(30)) => {}
                _ = cancel.cancelled() => return,
            }
            delay = Duration::ZERO;
        }
    }

    fn blocking_dependency(&self, def: &SensorDef) -> Option<String> {
        if def.deps.is_empty() {
            return None;
        }
        let rt = self.runtime.lock().unwrap();
        let blocker = def.deps.iter().find(|d| {
            // Auch während der Wiederholungsversuche (consecutive_fail > 0, Status noch `warning`): sonst gehen
            // abhängige Sensoren vor dem Master auf `down` und lösen eigene Meldungen aus.
            rt.get(d).is_some_and(|r| r.status.is_down() || r.status == Status::Paused || r.consecutive_fail > 0)
        })?;
        let topo = self.topology();
        Some(match topo.sensors.get(blocker) {
            Some(s) => format!("{} / {} (#{})", s.device_name, s.name, s.id),
            None => format!("#{blocker}"),
        })
    }

    async fn set_paused(self: &Arc<Self>, def: &Arc<SensorDef>, msg: String) {
        let now = Utc::now();
        let (old, row) = {
            let mut rt = self.runtime.lock().unwrap();
            let r = rt.entry(def.id).or_insert_with(Runtime::new);
            if r.status == Status::Paused && r.message.as_deref() == Some(msg.as_str()) {
                return;
            }
            let old = r.status;
            if old != Status::Paused {
                r.status_since = now;
            }
            r.status = Status::Paused;
            r.message = Some(msg.clone());
            r.consecutive_fail = 0;
            r.acknowledged_at = None;
            r.ack_message = None;
            (old, r.to_row(def.id))
        };
        if old != Status::Paused {
            self.write(WriteOp::Change { time: now, sensor_id: def.id, old, new: Status::Paused, message: Some(msg) })
                .await;
            self.wake_dependents(def.id);
        }
        self.write(WriteOp::State(row)).await;
    }
}

/// Nächster Termin im festen Takt ab `prev`. Hat ein Check länger als ein Intervall gedauert,
/// werden verpasste Termine übersprungen statt im Schnellfeuer nachgeholt.
fn next_due(prev: tokio::time::Instant, interval: Duration, now: tokio::time::Instant) -> tokio::time::Instant {
    let interval = interval.max(Duration::from_secs(1));
    // checked_add: ein absurd grosses Intervall darf den Task nicht per Überlauf abstürzen lassen
    let Some(next) = prev.checked_add(interval) else {
        return now + Duration::from_secs(crate::models::MAX_INTERVAL_SECS);
    };
    if next > now {
        return next;
    }
    let behind = now.duration_since(prev).as_nanos();
    let steps = behind / interval.as_nanos() + 1;
    prev + Duration::from_nanos((interval.as_nanos() * steps).min(u64::MAX as u128) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::Instant;

    #[test]
    fn next_due_keeps_fixed_cadence() {
        let t0 = Instant::now();
        let i = Duration::from_secs(60);
        // Check dauerte 20 s (z.B. Timeout): nächster Termin trotzdem t0 + 60 s
        assert_eq!(next_due(t0, i, t0 + Duration::from_secs(20)), t0 + i);
        // Check dauerte 130 s: verpasste Termine (60, 120) überspringen, nächster 180
        assert_eq!(next_due(t0, i, t0 + Duration::from_secs(130)), t0 + Duration::from_secs(180));
        // Genau auf dem Termin fertig: nächster Termin, nicht sofort
        assert_eq!(next_due(t0, i, t0 + i), t0 + 2 * i);
    }
}
