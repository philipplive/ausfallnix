//! SNMP v1/v2c/v3: Client (mit Timeouts/Retries und Walk) und Sensoren
//! `snmp_custom`, `snmp_traffic`, `snmp_cpu`, `snmp_storage`, `snmp_uptime`.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use snmp2::{AsyncSession, Oid, v3};

use super::{ChannelSpec, ChannelValue, Limits, Outcome, fmt_bytes, round2};
use crate::models::Settings;

mod client;
mod rates;
mod custom;
mod traffic;
mod cpu;
mod storage;
mod uptime;
mod discovery;

pub use client::*;
use rates::*;
use custom::*;
pub(in crate::sensors) use traffic::*;
pub(in crate::sensors) use cpu::*;
pub(in crate::sensors) use storage::*;
pub(in crate::sensors) use uptime::*;
pub use discovery::*;

// ---------------------------------------------------------------
// OIDs
// ---------------------------------------------------------------

const SYS_DESCR: &[u64] = &[1, 3, 6, 1, 2, 1, 1, 1, 0];
const SYS_OBJECT_ID: &[u64] = &[1, 3, 6, 1, 2, 1, 1, 2, 0];
const SYS_UPTIME: &[u64] = &[1, 3, 6, 1, 2, 1, 1, 3, 0];
const SYS_CONTACT: &[u64] = &[1, 3, 6, 1, 2, 1, 1, 4, 0];
const SYS_NAME: &[u64] = &[1, 3, 6, 1, 2, 1, 1, 5, 0];
const SYS_LOCATION: &[u64] = &[1, 3, 6, 1, 2, 1, 1, 6, 0];
const HR_SYSTEM_UPTIME: &[u64] = &[1, 3, 6, 1, 2, 1, 25, 1, 1, 0];

const IF_ENTRY: &[u64] = &[1, 3, 6, 1, 2, 1, 2, 2, 1];
const IF_X_ENTRY: &[u64] = &[1, 3, 6, 1, 2, 1, 31, 1, 1, 1];
const HR_STORAGE_ENTRY: &[u64] = &[1, 3, 6, 1, 2, 1, 25, 2, 3, 1];
const HR_PROCESSOR_LOAD: &[u64] = &[1, 3, 6, 1, 2, 1, 25, 3, 3, 1, 2];
const UCD_SS_CPU_IDLE: &[u64] = &[1, 3, 6, 1, 4, 1, 2021, 11, 11, 0];

fn col(entry: &[u64], column: u64) -> Vec<u64> {
    with_index(entry, column)
}

fn cell(entry: &[u64], column: u64, idx: u64) -> Vec<u64> {
    with_index(&col(entry, column), idx)
}

// ---------------------------------------------------------------
// Probe
// ---------------------------------------------------------------

pub struct SnmpProbe {
    host: String,
    creds: Result<Creds, String>,
    timeout: Duration,
    kind: Kind,
}

enum Kind {
    Custom(Custom),
    Traffic(Traffic),
    Cpu,
    Storage(Storage),
    Uptime,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoConfig {}

fn parse<T: serde::de::DeserializeOwned>(v: Value) -> Result<T, String> {
    serde_json::from_value(v).map_err(|e| format!("Ungültige Konfiguration: {e}"))
}

impl SnmpProbe {
    pub fn new(sensor_type: &str, config: Value, host: &str, settings: &Settings) -> Result<Self, String> {
        let kind = match sensor_type {
            "snmp_custom" => Kind::Custom(Custom::new(parse(config)?)?),
            "snmp_traffic" => Kind::Traffic(Traffic::new(parse(config)?)?),
            "snmp_cpu" => {
                parse::<NoConfig>(config)?;
                Kind::Cpu
            }
            "snmp_storage" => Kind::Storage(Storage::new(parse(config)?)?),
            "snmp_uptime" => {
                parse::<NoConfig>(config)?;
                Kind::Uptime
            }
            other => return Err(format!("Unbekannter Sensortyp '{other}'")),
        };
        Ok(Self {
            host: host.to_string(),
            creds: Creds::from_settings(&settings.snmp),
            timeout: settings.timeout,
            kind,
        })
    }

    pub async fn run(&self) -> Outcome {
        let creds = match &self.creds {
            Ok(c) => c,
            Err(e) => return Outcome::down(format!("SNMP-Einstellungen: {e}")),
        };
        let mut client = match Client::connect(&self.host, creds, self.timeout).await {
            Ok(c) => c,
            Err(e) => return Outcome::down(e),
        };
        let r = match &self.kind {
            Kind::Custom(k) => k.run(&mut client).await,
            Kind::Traffic(k) => k.run(&mut client).await,
            Kind::Cpu => cpu(&mut client).await,
            Kind::Storage(k) => k.run(&mut client).await,
            Kind::Uptime => uptime(&mut client).await,
        };
        r.unwrap_or_else(Outcome::down)
    }
}
