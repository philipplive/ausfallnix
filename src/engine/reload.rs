//! Konfiguration neu laden: Topologie ersetzen, Sensor-Tasks starten und stoppen, Aufräumarbeiten.

use super::*;

impl Engine {
    pub(super) async fn reload_loop(self: Arc<Self>) {
        use tokio::time::{Instant, MissedTickBehavior, interval, interval_at};
        let mut full = interval_at(Instant::now() + FULL_RELOAD_EVERY, FULL_RELOAD_EVERY);
        let mut house = interval_at(Instant::now() + HOUSEKEEPING_EVERY, HOUSEKEEPING_EVERY);
        let mut merge = interval(CHANNEL_MERGE_EVERY);
        for t in [&mut full, &mut house, &mut merge] {
            t.set_missed_tick_behavior(MissedTickBehavior::Delay);
        }
        loop {
            let reload = tokio::select! {
                _ = self.reload.notified() => {
                    self.debounce_reload().await;
                    true
                }
                _ = full.tick() => true,
                _ = house.tick() => match self.housekeeping().await {
                    Ok(changed) => changed,
                    Err(e) => {
                        tracing::error!(error = %e, "housekeeping failed");
                        false
                    }
                },
                _ = merge.tick() => {
                    self.merge_new_channels().await;
                    false
                }
                _ = self.shutdown.cancelled() => return,
            };
            if reload {
                if let Err(e) = self.reload_now().await {
                    tracing::error!(error = %e, "reloading configuration failed");
                }
                full.reset();
            }
        }
    }

    /// Entprellen: viele API-Änderungen kurz hintereinander ergeben einen Reload. Gewartet wird, bis
    /// `RELOAD_QUIET` lang nichts mehr kam, höchstens aber `RELOAD_MAX_DELAY`.
    async fn debounce_reload(&self) {
        let deadline = tokio::time::Instant::now() + RELOAD_MAX_DELAY;
        loop {
            tokio::select! {
                _ = self.reload.notified() => {}
                _ = tokio::time::sleep(RELOAD_QUIET) => return,
                _ = tokio::time::sleep_until(deadline) => return,
                _ = self.shutdown.cancelled() => return,
            }
        }
    }

    /// Hebt abgelaufene Pausen in der DB auf. Gibt die Anzahl geänderter Objekte zurück.
    async fn clear_expired_pauses(&self) -> anyhow::Result<u64> {
        let mut n = 0;
        for table in ["groups", "devices", "sensors"] {
            n += sqlx::query(&format!(
                "UPDATE {table} SET paused = false, paused_until = NULL, pause_reason = NULL
                 WHERE paused AND paused_until <= now()"
            ))
            .execute(&self.pool)
            .await?
            .rows_affected();
        }
        Ok(n)
    }

    /// Zeitgesteuerte Arbeit ohne DB-Reload. `true`, wenn ein Reload nötig ist.
    async fn housekeeping(&self) -> anyhow::Result<bool> {
        if self.clear_expired_pauses().await? > 0 {
            return Ok(true);
        }
        // Beginn/Ende von Wartungsfenstern und zeitlich begrenzten Pausen sofort umsetzen
        self.wake_pause_changes(&self.topology());
        Ok(false)
    }

    /// Weckt Sensoren, deren Pausenzustand sich geändert hat (Pause/Resume/Wartung),
    /// statt bis zum nächsten Intervall zu warten.
    fn wake_pause_changes(&self, topo: &Topology) {
        let now = Utc::now();
        let to_wake: Vec<i64> = {
            let rt = self.runtime.lock().unwrap();
            topo.sensors
                .values()
                .filter(|def| {
                    let paused_manually = rt.get(&def.id).is_some_and(|r| {
                        r.status == Status::Paused
                            && !r
                                .message
                                .as_deref()
                                .is_some_and(|m| m.starts_with(DEPENDENCY_PAUSE) || m.starts_with(DEPENDENCY_PAUSE_OLD))
                    });
                    def.active_pause(now).is_some() != paused_manually
                })
                .map(|def| def.id)
                .collect()
        };
        if to_wake.is_empty() {
            return;
        }
        let tasks = self.tasks.lock().unwrap();
        for id in to_wake {
            if let Some(t) = tasks.get(&id) {
                t.wake.notify_one();
            }
        }
    }

    /// Übernimmt von der Engine angelegte Kanäle in die Topologie, ohne alles aus der DB neu zu laden.
    async fn merge_new_channels(&self) {
        let _guard = self.topo_lock.lock().await;
        let pending = std::mem::take(&mut *self.new_channels.lock().unwrap());
        if pending.is_empty() {
            return;
        }
        let current = self.topology();
        if let Some(topo) = current.with_new_channels(pending) {
            *self.topology.write().unwrap() = Arc::new(topo);
        }
    }

    pub(super) async fn reload_now(self: &Arc<Self>) -> anyhow::Result<()> {
        self.clear_expired_pauses().await?;
        self.ensure_declared_channels().await?;

        let topo = {
            let _guard = self.topo_lock.lock().await;
            let mut conn = self.pool.acquire().await?;
            let topo = Arc::new(topology::load(&mut conn).await?);
            drop(conn);
            *self.topology.write().unwrap() = Arc::clone(&topo);
            topo
        };
        if let Some(cycle) = topo.find_cycle() {
            // Die API lehnt Zyklen ab; das hier fängt Altbestand und direkte DB-Änderungen ab
            tracing::error!(sensors = ?cycle, "dependency cycle: these sensors stay 'paused by dependency' until it is removed");
        }

        let (mut started, mut stopped) = (0usize, 0usize);
        {
            let mut tasks = self.tasks.lock().unwrap();
            tasks.retain(|id, h| {
                let keep = topo.sensors.get(id).is_some_and(|d| d.fingerprint == h.fingerprint);
                if !keep {
                    h.cancel.cancel();
                    stopped += 1;
                }
                keep
            });
            // Neu zu startende Sensoren (Neustart, Import, geänderte Konfiguration)
            let mut new_ids: Vec<i64> = topo.sensors.keys().filter(|id| !tasks.contains_key(id)).copied().collect();
            new_ids.sort_unstable();
            let n = new_ids.len();
            let mut rng = rand::thread_rng();
            for (k, id) in new_ids.iter().enumerate() {
                let def = &topo.sensors[id];
                let cancel = self.shutdown.child_token();
                let wake = Arc::new(Notify::new());
                let delay = if n <= QUICK_START_MAX {
                    // Einzelne neue/geänderte Sensoren sofort prüfen
                    Duration::from_millis(rng.gen_range(0..=1000))
                } else {
                    // Viele auf einmal: Erstchecks gleichmässig über das Intervall (max. START_SPREAD_MAX)
                    // verteilen, damit nicht alle gleichzeitig Ziele, DNS-Resolver und Slots belasten.
                    let spread = def.settings.interval.min(START_SPREAD_MAX).as_secs_f64();
                    let jitter: f64 = rng.gen_range(0.0..1.0);
                    Duration::from_secs_f64(spread * (k as f64 + jitter) / n as f64)
                };
                tokio::spawn(Arc::clone(self).supervise_sensor(*id, cancel.clone(), Arc::clone(&wake), delay));
                tasks.insert(*id, TaskHandle { fingerprint: def.fingerprint.clone(), cancel, wake });
                started += 1;
            }
        }
        self.runtime.lock().unwrap().retain(|id, _| topo.sensors.contains_key(id));
        self.sched_retain(|id| topo.sensors.contains_key(id));
        self.wake_pause_changes(&topo);

        if started > 0 || stopped > 0 {
            tracing::info!(sensors = topo.sensors.len(), started, stopped, "configuration reloaded");
        } else {
            tracing::debug!(sensors = topo.sensors.len(), "configuration reloaded (no task changes)");
        }
        Ok(())
    }
}
