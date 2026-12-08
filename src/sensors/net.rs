//! Gemeinsame Netzwerk-Bausteine der Sensoren.
//!
//! Namensauflösung läuft asynchron über hickory statt über `getaddrinfo`: tokio führt `getaddrinfo`
//! im Blocking-Pool aus, und bei einem DNS-Ausfall würde jeder hängende Lookup dort einen Thread belegen.

use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use hickory_resolver::TokioAsyncResolver;
use hickory_resolver::error::ResolveErrorKind;
use tokio::net::TcpStream;

static RESOLVER: OnceLock<Result<TokioAsyncResolver, String>> = OnceLock::new();

fn resolver() -> Result<&'static TokioAsyncResolver, String> {
    RESOLVER
        .get_or_init(|| {
            let (conf, mut opts) = hickory_resolver::system_conf::read_system_conf()
                .map_err(|e| format!("System-Resolver-Konfiguration nicht lesbar: {e}"))?;
            // Cache entlastet die Nameserver bei vielen Sensoren auf denselben Hosts; TTLs werden
            // respektiert, aber nach oben begrenzt, damit geänderte Adressen rasch greifen.
            opts.cache_size = 4096;
            opts.positive_max_ttl = Some(Duration::from_secs(300));
            opts.negative_max_ttl = Some(Duration::from_secs(30));
            Ok(TokioAsyncResolver::tokio(conf, opts))
        })
        .as_ref()
        .map_err(Clone::clone)
}

/// Löst `host` auf (IP-Literale ohne DNS). IPv4-Adressen kommen zuerst.
pub async fn resolve(host: &str, port: u16) -> Result<Vec<SocketAddr>, String> {
    let h = host.trim();
    let literal = h.strip_prefix('[').and_then(|x| x.strip_suffix(']')).unwrap_or(h);
    if let Ok(ip) = literal.parse::<IpAddr>() {
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    let lookup = resolver()?.lookup_ip(h).await.map_err(|e| match e.kind() {
        // Standardtext enthält die ganze Query als Debug-Ausgabe
        ResolveErrorKind::NoRecordsFound { response_code, .. } => format!("{h}: Name nicht auflösbar ({response_code})"),
        _ => format!("{h}: {e}"),
    })?;
    let addrs: Vec<SocketAddr> = lookup.iter().map(|ip| SocketAddr::new(ip, port)).collect();
    if addrs.is_empty() {
        return Err(format!("{h}: keine Adresse"));
    }
    Ok(addrs)
}

/// Erste aufgelöste Adresse
pub async fn resolve_one(host: &str, port: u16) -> Result<SocketAddr, String> {
    Ok(resolve(host, port).await?[0])
}

/// TCP-Verbindung zum ersten erreichbaren aufgelösten Ziel.
pub async fn connect_tcp(host: &str, port: u16) -> Result<TcpStream, String> {
    let addrs = resolve(host, port).await?;
    let mut last = None;
    for a in addrs {
        match TcpStream::connect(a).await {
            Ok(s) => return Ok(s),
            Err(e) => last = Some(e),
        }
    }
    Err(format!("Port {port}: {}", last.map_or_else(|| "keine Adresse".into(), |e| e.to_string())))
}

/// Resolver für reqwest (HTTP-Sensor, Benachrichtigungen)
pub struct Resolve;

impl reqwest::dns::Resolve for Resolve {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(async move {
            // reqwest setzt den Port selbst
            let addrs = resolve(name.as_str(), 0).await.map_err(|e| -> Box<dyn std::error::Error + Send + Sync> { e.into() })?;
            Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

pub fn reqwest_resolver() -> Arc<Resolve> {
    Arc::new(Resolve)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn ip_literals_need_no_dns() {
        assert_eq!(resolve("192.0.2.1", 80).await.unwrap(), vec!["192.0.2.1:80".parse().unwrap()]);
        assert_eq!(resolve("[2001:db8::1]", 443).await.unwrap(), vec!["[2001:db8::1]:443".parse().unwrap()]);
        assert_eq!(resolve("2001:db8::1", 443).await.unwrap(), vec!["[2001:db8::1]:443".parse().unwrap()]);
    }
}
