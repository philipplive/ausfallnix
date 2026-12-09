//! Zustand des Rechners und des eigenen Prozesses (Seite «Health», `GET /api/v1/health`).
//!
//! CPU-Auslastung ist immer eine Differenz zwischen zwei Messungen: ein Hintergrundtask misst
//! deshalb regelmässig, der Endpunkt liefert den letzten Stand. In einem Docker-Container sind die
//! Werte die des ganzen Rechners (`/proc/stat` ist nicht pro Container), unter Docker Desktop die
//! der Linux-VM.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::Serialize;
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};

const INTERVAL: Duration = Duration::from_secs(2);

#[derive(Clone, Default, Serialize)]
pub struct CpuSample {
    /// Zeitpunkt der letzten Messung; `None`, solange noch keine zwei Messungen vorliegen
    pub sampled_at: Option<DateTime<Utc>>,
    /// Auslastung aller Kerne zusammen, 0–100
    pub usage_percent: Option<f32>,
    /// Anzahl logischer Kerne
    pub cores: usize,
    /// Anteil des Ausfallnix-Prozesses an der gesamten CPU-Leistung, 0–100
    pub process_percent: Option<f32>,
    /// Load Average über 1, 5 und 15 Minuten (nicht unter Windows)
    pub load_average: Option<[f64; 3]>,
    /// Speicherverbrauch des Ausfallnix-Prozesses (RSS)
    pub process_memory_bytes: Option<u64>,
    /// Offene Dateien und Sockets des Prozesses und das Limit dafür (nur Linux)
    pub open_files: Option<u64>,
    pub open_files_limit: Option<u64>,
}

pub struct SysMon {
    last: Mutex<CpuSample>,
}

impl SysMon {
    pub fn start() -> Arc<Self> {
        let me = Arc::new(Self { last: Mutex::new(CpuSample::default()) });
        let weak = Arc::downgrade(&me);
        tokio::spawn(async move {
            let mut sys = match System::new() {
                Ok(s) => s,
                Err(e) => {
                    tracing::warn!(error = %e, "CPU usage not available");
                    return;
                }
            };
            let pid = sysinfo::get_current_pid().ok();
            let mut tick = tokio::time::interval(INTERVAL);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut first = true;
            loop {
                tick.tick().await;
                let Some(me) = weak.upgrade() else { return };
                sys.refresh_cpu_usage();
                let process = pid.and_then(|pid| {
                    let kind = ProcessRefreshKind::nothing().with_cpu().with_memory();
                    sys.refresh_processes_specifics(ProcessesToUpdate::Some(&[pid]), false, kind);
                    sys.process(pid).map(|p| (p.cpu_usage(), p.memory()))
                });
                let cores = sys.cpus().len();
                // Die erste Messung hat keinen Vorgänger und ist deshalb bedeutungslos
                if std::mem::take(&mut first) {
                    continue;
                }
                let load = System::load_average().ok().map(|l| [l.one, l.five, l.fifteen]);
                *me.last.lock().unwrap() = CpuSample {
                    sampled_at: Some(Utc::now()),
                    usage_percent: Some(sys.global_cpu_usage().clamp(0.0, 100.0)),
                    cores,
                    // sysinfo liefert Prozent eines Kerns (bis cores × 100)
                    process_percent: process.map(|(p, _)| (p / cores.max(1) as f32).clamp(0.0, 100.0)),
                    load_average: load,
                    process_memory_bytes: process.map(|(_, m)| m),
                    open_files: open_files(),
                    open_files_limit: open_files_limit(),
                };
            }
        });
        me
    }

    pub fn cpu(&self) -> CpuSample {
        self.last.lock().unwrap().clone()
    }
}

/// Anzahl offener Dateideskriptoren (Dateien, Sockets) des eigenen Prozesses
fn open_files() -> Option<u64> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    std::fs::read_dir("/proc/self/fd").ok().map(|d| d.count() as u64)
}

/// Soft-Limit für offene Dateien («Max open files» in /proc/self/limits)
fn open_files_limit() -> Option<u64> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    parse_open_files_limit(&std::fs::read_to_string("/proc/self/limits").ok()?)
}

fn parse_open_files_limit(limits: &str) -> Option<u64> {
    let line = limits.lines().find(|l| l.starts_with("Max open files"))?;
    // "Max open files            1024                 524288               files"
    line["Max open files".len()..].split_whitespace().next()?.parse().ok()
}

#[cfg(test)]
mod tests {
    #[test]
    fn limit_aus_proc_limits() {
        let s = "Limit                     Soft Limit           Hard Limit           Units     \n\
                 Max processes             63470                63470                processes \n\
                 Max open files            1024                 524288               files     \n";
        assert_eq!(super::parse_open_files_limit(s), Some(1024));
        assert_eq!(super::parse_open_files_limit("Max open files            unlimited  unlimited  files"), None);
    }

    #[tokio::test]
    async fn liefert_cpu_werte() {
        let m = super::SysMon::start();
        tokio::time::sleep(std::time::Duration::from_millis(4500)).await;
        let c = m.cpu();
        println!("{}", serde_json::to_string(&c).unwrap());
        assert!(c.cores > 0 && c.usage_percent.is_some() && c.process_percent.is_some());
    }
}
