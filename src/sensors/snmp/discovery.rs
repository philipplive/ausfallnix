//! Discovery für die API (System, Interfaces, Speicher, Walk)

use super::*;

#[derive(Serialize, utoipa::ToSchema)]
pub struct SystemInfo {
    pub sys_descr: String,
    pub sys_object_id: String,
    pub sys_name: String,
    pub sys_contact: String,
    pub sys_location: String,
    /// Laufzeit des SNMP-Agenten (sysUpTime), nicht zwingend die des Geräts
    pub agent_uptime_days: Option<f64>,
}

pub async fn system_info(client: &mut Client) -> Result<SystemInfo, String> {
    let oids = [SYS_DESCR, SYS_OBJECT_ID, SYS_UPTIME, SYS_CONTACT, SYS_NAME, SYS_LOCATION].map(<[u64]>::to_vec);
    let vars = client.get(&oids).await?;
    let get = |o: &[u64]| vars.iter().find(|(x, _)| x == o).map(|(_, v)| v.as_text()).unwrap_or_default();
    let uptime_days = vars
        .iter()
        .find(|(x, _)| x == SYS_UPTIME)
        .and_then(|(_, v)| v.as_f64())
        .map(|t| round2(t / 100.0 / 86400.0));
    Ok(SystemInfo {
        sys_descr: get(SYS_DESCR),
        sys_object_id: get(SYS_OBJECT_ID),
        sys_name: get(SYS_NAME),
        sys_contact: get(SYS_CONTACT),
        sys_location: get(SYS_LOCATION),
        agent_uptime_days: uptime_days,
    })
}

#[derive(Serialize, Default, utoipa::ToSchema)]
pub struct InterfaceInfo {
    pub if_index: u64,
    /// ifName
    pub name: String,
    /// ifDescr
    pub descr: String,
    /// ifAlias
    pub alias: String,
    /// ifType nach IANA, z.B. 6 = Ethernet, 24 = Loopback
    pub if_type: Option<i64>,
    /// 1 = up, 2 = down, 3 = testing
    pub admin_status: Option<i64>,
    /// 1 = up, 2 = down
    pub oper_status: Option<i64>,
    pub speed_mbps: Option<f64>,
}

/// Walk einer Tabellenspalte; liefert (Index, Wert).
async fn walk_col(client: &mut Client, base: Vec<u64>) -> Result<Vec<(u64, Val)>, String> {
    Ok(client.walk(&base, 10_000).await?.into_iter().filter_map(|(o, v)| Some((*o.last()?, v))).collect())
}

pub async fn interfaces(client: &mut Client) -> Result<Vec<InterfaceInfo>, String> {
    let mut map: std::collections::BTreeMap<u64, InterfaceInfo> = Default::default();
    for (i, v) in walk_col(client, col(IF_ENTRY, 2)).await? {
        map.entry(i).or_insert_with(|| InterfaceInfo { if_index: i, ..Default::default() }).descr = v.as_text();
    }
    if map.is_empty() {
        return Err("ifTable ist leer oder nicht zugänglich".into());
    }
    let fill = |map: &mut std::collections::BTreeMap<u64, InterfaceInfo>, rows: Vec<(u64, Val)>, f: &dyn Fn(&mut InterfaceInfo, Val)| {
        for (i, v) in rows {
            if let Some(e) = map.get_mut(&i) {
                f(e, v);
            }
        }
    };
    let rows = walk_col(client, col(IF_ENTRY, 3)).await.unwrap_or_default();
    fill(&mut map, rows, &|e, v| e.if_type = v.as_f64().map(|x| x as i64));
    let rows = walk_col(client, col(IF_ENTRY, 7)).await.unwrap_or_default();
    fill(&mut map, rows, &|e, v| e.admin_status = v.as_f64().map(|x| x as i64));
    let rows = walk_col(client, col(IF_ENTRY, 8)).await.unwrap_or_default();
    fill(&mut map, rows, &|e, v| e.oper_status = v.as_f64().map(|x| x as i64));
    let rows = walk_col(client, col(IF_ENTRY, 5)).await.unwrap_or_default();
    fill(&mut map, rows, &|e, v| e.speed_mbps = v.as_f64().map(|x| x / 1e6));
    if client.supports_64bit() {
        let rows = walk_col(client, col(IF_X_ENTRY, 1)).await.unwrap_or_default();
        fill(&mut map, rows, &|e, v| e.name = v.as_text());
        let rows = walk_col(client, col(IF_X_ENTRY, 18)).await.unwrap_or_default();
        fill(&mut map, rows, &|e, v| e.alias = v.as_text());
        let rows = walk_col(client, col(IF_X_ENTRY, 15)).await.unwrap_or_default();
        fill(&mut map, rows, &|e, v| {
            if let Some(s) = v.as_f64().filter(|s| *s > 0.0) {
                e.speed_mbps = Some(s);
            }
        });
    }
    Ok(map.into_values().collect())
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct StorageInfo {
    pub index: u64,
    /// hrStorageDescr, z.B. `/` oder `Physical memory`
    pub descr: String,
    /// `ram`, `virtual_memory`, `fixed_disk`, `removable_disk`, `network_disk`, `other`, …
    pub storage_type: String,
    pub total_bytes: f64,
    pub used_bytes: f64,
}

pub async fn storages(client: &mut Client) -> Result<Vec<StorageInfo>, String> {
    let rows = client.walk(HR_STORAGE_ENTRY, 10_000).await?;
    let mut by_idx: std::collections::BTreeMap<u64, HashMap<u64, Val>> = Default::default();
    for (oid, v) in rows {
        if oid.len() == HR_STORAGE_ENTRY.len() + 2 {
            by_idx.entry(oid[oid.len() - 1]).or_default().insert(oid[oid.len() - 2], v);
        }
    }
    Ok(by_idx
        .into_iter()
        .map(|(index, cols)| {
            let num = |c: u64| cols.get(&c).and_then(Val::as_f64).unwrap_or(0.0);
            let units = num(4);
            let storage_type = match cols.get(&2).map(Val::as_text).as_deref().and_then(|t| t.rsplit('.').next().map(str::to_string)).as_deref() {
                Some("2") => "ram",
                Some("3") => "virtual_memory",
                Some("4") => "fixed_disk",
                Some("5") => "removable_disk",
                Some("6") => "floppy",
                Some("7") => "compact_disc",
                Some("8") => "ram_disk",
                Some("9") => "flash_memory",
                Some("10") => "network_disk",
                _ => "other",
            }
            .to_string();
            StorageInfo {
                index,
                descr: cols.get(&3).map(Val::as_text).unwrap_or_default(),
                storage_type,
                total_bytes: unsigned32(num(5)) * units,
                used_bytes: unsigned32(num(6)) * units,
            }
        })
        .collect())
}
