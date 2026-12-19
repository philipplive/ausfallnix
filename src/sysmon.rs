//! Zustand des Rechners und des eigenen Prozesses (Seite «Health», `GET /api/v1/health`).
//!
//! CPU-Auslastung ist immer eine Differenz zwischen zwei Messungen: ein Hintergrundtask misst
//! deshalb regelmässig, der Endpunkt liefert den letzten Stand. In einem Docker-Container sind die
//! Werte die des ganzen Rechners (`/proc/stat` ist nicht pro Container), unter Docker Desktop die
//! der Linux-VM.
//!
//! Der Netzwerkverkehr ist ebenfalls eine Differenz (Zähler der Interfaces). Anders als die CPU
//! ist er im Container der des Containers: Docker gibt ihm im Bridge-Netz ein eigenes Interface.
//! Darüber laufen die Prüfungen, Webhooks, GUI/API und die Verbindung zur Datenbank.
//!
//! Der Sensor `system` liest dieselben Messungen (über [`global`]). Für die CPU-Last führt der
//! Monitor zusätzlich eine fortlaufende Summe ([`SysMon::cpu_totals`]): daraus bildet der Sensor
//! den Mittelwert über sein Intervall statt einer Stichprobe der letzten 2 Sekunden.

use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::Serialize;
use sysinfo::{Networks, ProcessRefreshKind, ProcessesToUpdate, System};

const INTERVAL: Duration = Duration::from_secs(2);

#[derive(Clone, Default, Serialize, utoipa::ToSchema)]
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

/// Netzwerkverkehr aller Interfaces ausser Loopback (und ohne solche, die nie Verkehr hatten) zusammen, gemittelt über das Messintervall
#[derive(Clone, Serialize, utoipa::ToSchema)]
pub struct NetSample {
    pub sampled_at: DateTime<Utc>,
    pub rx_bits_per_sec: f64,
    pub tx_bits_per_sec: f64,
    pub rx_packets_per_sec: f64,
    pub tx_packets_per_sec: f64,
    /// Fehlerhafte Pakete seit dem Start des Rechners bzw. Containers
    pub rx_errors: u64,
    pub tx_errors: u64,
    /// Namen der gezählten Interfaces
    pub interfaces: Vec<String>,
}

/// Zählerstände aller Interfaces zusammen zu einem Zeitpunkt
struct NetTotals {
    at: Instant,
    rx_bytes: u64,
    tx_bytes: u64,
    rx_packets: u64,
    tx_packets: u64,
    rx_errors: u64,
    tx_errors: u64,
    interfaces: Vec<String>,
}

impl NetTotals {
    fn read(networks: &mut Networks) -> Self {
        networks.refresh(true);
        let mut t = Self { at: Instant::now(), rx_bytes: 0, tx_bytes: 0, rx_packets: 0, tx_packets: 0, rx_errors: 0, tx_errors: 0, interfaces: Vec::new() };
        for (name, d) in networks.iter() {
            let name = name.to_string_lossy();
            // Unter Linux tauchen auch Tunnel-Pseudo-Interfaces (gre0, sit0, …) und die Datei
            // bonding_masters aus /sys/class/net auf: was nie Verkehr hatte, zählt nicht mit
            if is_loopback(&name) || d.total_packets_received() + d.total_packets_transmitted() == 0 {
                continue;
            }
            t.rx_bytes += d.total_received();
            t.tx_bytes += d.total_transmitted();
            t.rx_packets += d.total_packets_received();
            t.tx_packets += d.total_packets_transmitted();
            t.rx_errors += d.total_errors_on_received();
            t.tx_errors += d.total_errors_on_transmitted();
            t.interfaces.push(name.into_owned());
        }
        t.interfaces.sort();
        t
    }

    /// Raten seit der vorherigen Messung. `None`, wenn sich die Interfaces geändert haben oder ein
    /// Zähler zurückgesprungen ist: die Differenz wäre dann bedeutungslos.
    fn rates_since(&self, prev: &NetTotals) -> Option<NetSample> {
        let secs = self.at.duration_since(prev.at).as_secs_f64();
        if secs <= 0.0 || self.interfaces != prev.interfaces {
            return None;
        }
        let rate = |now: u64, before: u64| now.checked_sub(before).map(|d| d as f64 / secs);
        Some(NetSample {
            sampled_at: Utc::now(),
            rx_bits_per_sec: rate(self.rx_bytes, prev.rx_bytes)? * 8.0,
            tx_bits_per_sec: rate(self.tx_bytes, prev.tx_bytes)? * 8.0,
            rx_packets_per_sec: rate(self.rx_packets, prev.rx_packets)?,
            tx_packets_per_sec: rate(self.tx_packets, prev.tx_packets)?,
            rx_errors: self.rx_errors,
            tx_errors: self.tx_errors,
            interfaces: self.interfaces.clone(),
        })
    }
}

/// `lo` (Linux), `lo0` (macOS, BSD)
fn is_loopback(name: &str) -> bool {
    name.strip_prefix("lo").is_some_and(|rest| rest.chars().all(|c| c.is_ascii_digit()))
}

/// Fortlaufende Summe der CPU-Auslastung (gesamt) über alle Messungen seit dem Start
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct CpuTotals {
    pub sum_percent: f64,
    pub samples: u64,
}

impl CpuTotals {
    /// Mittelwert der Messungen seit `prev`; `None`, wenn seither keine dazugekommen ist
    pub fn mean_since(&self, prev: &CpuTotals) -> Option<f64> {
        let n = self.samples.checked_sub(prev.samples).filter(|&n| n > 0)?;
        Some(((self.sum_percent - prev.sum_percent) / n as f64).clamp(0.0, 100.0))
    }
}

/// Freier Platz in Prozent, unter dem die Festplatte als knapp (Warnung) bzw. fast voll (Fehler)
/// gilt: Standard-Limits des Sensors `system` und Bewertung auf der Seite «Health»
pub const DISK_FREE_WARNING_PERCENT: f64 = 15.0;
pub const DISK_FREE_ERROR_PERCENT: f64 = 5.0;

/// Belegung eines Dateisystems (wie `df`)
#[derive(Clone, Copy, Debug, Serialize)]
pub struct DiskUsage {
    pub total_bytes: u64,
    /// Für normale Benutzer verfügbar (ohne die für root reservierten Blöcke)
    pub free_bytes: u64,
    pub used_bytes: u64,
    /// Frei in Prozent von belegt + verfügbar, wie `df` rechnet (die Reserve für root zählt nicht mit)
    pub free_percent: f64,
}

/// Belegung des Dateisystems, auf dem `path` liegt. Blockiert (bei Netzlaufwerken ggf. länger):
/// aus async-Code über `spawn_blocking` aufrufen.
#[cfg(unix)]
pub fn disk_usage(path: &Path) -> std::io::Result<DiskUsage> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    let mut st = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: c ist ein gültiger, nullterminierter Pfad; st wird nur nach Erfolg gelesen
    if unsafe { libc::statvfs(c.as_ptr(), st.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: statvfs hat 0 geliefert und die Struktur damit vollständig geschrieben
    let st = unsafe { st.assume_init() };
    // Die Feldtypen unterscheiden sich je nach System (u32 unter macOS, u64 unter Linux)
    #[allow(clippy::unnecessary_cast)]
    let (frsize, blocks, bfree, bavail) = (st.f_frsize as u64, st.f_blocks as u64, st.f_bfree as u64, st.f_bavail as u64);
    Ok(usage_from_blocks(frsize, blocks, bfree, bavail))
}

#[cfg(not(unix))]
pub fn disk_usage(_path: &Path) -> std::io::Result<DiskUsage> {
    Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "Festplattenbelegung nur unter Linux/Unix messbar"))
}

fn usage_from_blocks(frsize: u64, blocks: u64, bfree: u64, bavail: u64) -> DiskUsage {
    let used = blocks.saturating_sub(bfree);
    let usable = used + bavail;
    DiskUsage {
        total_bytes: blocks * frsize,
        free_bytes: bavail * frsize,
        used_bytes: used * frsize,
        free_percent: if usable == 0 { 0.0 } else { bavail as f64 / usable as f64 * 100.0 },
    }
}

static GLOBAL: OnceLock<Arc<SysMon>> = OnceLock::new();

/// Der Monitor des Servers, sobald [`SysMon::start_global`] gelaufen ist (für Sensoren, die keinen
/// Zugriff auf den Zustand der API haben)
pub fn global() -> Option<&'static Arc<SysMon>> {
    GLOBAL.get()
}

pub struct SysMon {
    last: Mutex<CpuSample>,
    net: Mutex<Option<NetSample>>,
    totals: Mutex<CpuTotals>,
}

impl SysMon {
    pub fn start() -> Arc<Self> {
        let me = Arc::new(Self { last: Mutex::new(CpuSample::default()), net: Mutex::new(None), totals: Mutex::new(CpuTotals::default()) });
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
            let mut networks = Networks::new().inspect_err(|e| tracing::warn!(error = %e, "network traffic not available")).ok();
            let mut net_prev: Option<NetTotals> = None;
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
                if let Some(networks) = networks.as_mut() {
                    let now = NetTotals::read(networks);
                    *me.net.lock().unwrap() = net_prev.as_ref().and_then(|prev| now.rates_since(prev));
                    net_prev = Some(now);
                }
                // Die erste Messung hat keinen Vorgänger und ist deshalb bedeutungslos
                if std::mem::take(&mut first) {
                    continue;
                }
                let load = System::load_average().ok().map(|l| [l.one, l.five, l.fifteen]);
                let usage = sys.global_cpu_usage().clamp(0.0, 100.0);
                {
                    let mut t = me.totals.lock().unwrap();
                    t.sum_percent += f64::from(usage);
                    t.samples += 1;
                }
                *me.last.lock().unwrap() = CpuSample {
                    sampled_at: Some(Utc::now()),
                    usage_percent: Some(usage),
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

    /// Startet den Monitor und macht ihn über [`global`] erreichbar. Nur einmal aufrufen (beim Start des Servers).
    pub fn start_global() -> Arc<Self> {
        let me = Self::start();
        if GLOBAL.set(Arc::clone(&me)).is_err() {
            tracing::warn!("system monitor started twice, the sensor keeps using the first one");
        }
        me
    }

    /// Summe aller CPU-Messungen seit dem Start (für Mittelwerte über ein beliebiges Intervall)
    pub fn cpu_totals(&self) -> CpuTotals {
        *self.totals.lock().unwrap()
    }

    pub fn cpu(&self) -> CpuSample {
        self.last.lock().unwrap().clone()
    }

    /// `None`, solange noch keine zwei Messungen vorliegen oder die Zähler nicht lesbar sind
    pub fn network(&self) -> Option<NetSample> {
        self.net.lock().unwrap().clone()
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

    #[test]
    fn loopback() {
        assert!(super::is_loopback("lo") && super::is_loopback("lo0"));
        assert!(!super::is_loopback("eth0") && !super::is_loopback("lowpan0"));
    }

    #[test]
    fn raten_aus_zaehlern() {
        use super::NetTotals;
        let at = std::time::Instant::now();
        let t = |at, rx_bytes, tx_bytes, ifs: &[&str]| NetTotals {
            at,
            rx_bytes,
            tx_bytes,
            rx_packets: rx_bytes / 100,
            tx_packets: 0,
            rx_errors: 3,
            tx_errors: 0,
            interfaces: ifs.iter().map(|s| s.to_string()).collect(),
        };
        let prev = t(at, 1_000, 500, &["eth0"]);
        let later = at + std::time::Duration::from_secs(2);
        let s = t(later, 251_000, 500, &["eth0"]).rates_since(&prev).unwrap();
        assert_eq!((s.rx_bits_per_sec, s.tx_bits_per_sec, s.rx_packets_per_sec, s.rx_errors), (1_000_000.0, 0.0, 1_250.0, 3));
        // Zähler zurückgesetzt oder Interface dazugekommen: keine Rate
        assert!(t(later, 10, 500, &["eth0"]).rates_since(&prev).is_none());
        assert!(t(later, 251_000, 500, &["eth0", "eth1"]).rates_since(&prev).is_none());
    }

    #[test]
    fn mittelwert_aus_summen() {
        use super::CpuTotals;
        let a = CpuTotals { sum_percent: 100.0, samples: 4 };
        let b = CpuTotals { sum_percent: 250.0, samples: 7 };
        assert_eq!(b.mean_since(&a), Some(50.0));
        // Keine neue Messung seither
        assert_eq!(a.mean_since(&a), None);
        assert_eq!(a.mean_since(&b), None);
    }

    #[test]
    fn belegung_wie_df() {
        // 100 Blöcke à 4 KiB, 30 frei, davon 20 für normale Benutzer verfügbar (10 Reserve für root)
        let u = super::usage_from_blocks(4096, 100, 30, 20);
        assert_eq!((u.total_bytes, u.free_bytes, u.used_bytes), (409_600, 81_920, 286_720));
        assert_eq!(u.free_percent, 20.0 / 90.0 * 100.0);
        assert_eq!(super::usage_from_blocks(4096, 0, 0, 0).free_percent, 0.0);
    }

    #[cfg(unix)]
    #[test]
    fn belegung_des_wurzelverzeichnisses() {
        let u = super::disk_usage(std::path::Path::new("/")).unwrap();
        assert!(u.total_bytes > 0 && u.free_bytes <= u.total_bytes);
        assert!(super::disk_usage(std::path::Path::new("/gibt/es/nicht")).is_err());
    }

    #[tokio::test]
    async fn liefert_cpu_werte() {
        let m = super::SysMon::start();
        tokio::time::sleep(std::time::Duration::from_millis(4500)).await;
        let c = m.cpu();
        println!("{}", serde_json::to_string(&c).unwrap());
        assert!(c.cores > 0 && c.usage_percent.is_some() && c.process_percent.is_some());
        assert!(m.cpu_totals().samples >= 1);
        let n = m.network().expect("Netzwerkzähler");
        println!("{}", serde_json::to_string(&n).unwrap());
        assert!(!n.interfaces.is_empty());
    }
}
