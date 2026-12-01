use anyhow::Context;

use crate::api::auth::UiAuth;

pub struct Config {
    pub database_url: String,
    pub listen_addr: String,
    pub bootstrap_api_key: Option<String>,
    pub max_concurrent_checks: usize,
    pub db_max_connections: u32,
    pub ui_enabled: bool,
    pub ui_read_only: bool,
    pub ui_auth: UiAuth,
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        Ok(Self {
            database_url: std::env::var("DATABASE_URL").context("DATABASE_URL is required")?,
            listen_addr: env_or("LISTEN_ADDR", "0.0.0.0:8080"),
            bootstrap_api_key: bootstrap_key(std::env::var("BOOTSTRAP_API_KEY").ok())?,
            max_concurrent_checks: env_or("MAX_CONCURRENT_CHECKS", "500")
                .parse::<usize>()
                .ok()
                .filter(|n| *n >= 1)
                .context("MAX_CONCURRENT_CHECKS must be a number >= 1")?,
            db_max_connections: env_or("DB_MAX_CONNECTIONS", "20").parse().context("DB_MAX_CONNECTIONS")?,
            ui_enabled: env_bool("UI_ENABLED", true)?,
            ui_read_only: env_bool("UI_READ_ONLY", false)?,
            ui_auth: match env_or("UI_AUTH", "key").trim().to_lowercase().as_str() {
                "" | "key" => UiAuth::Key,
                "none" => UiAuth::None,
                _ => anyhow::bail!("UI_AUTH must be 'key' or 'none'"),
            },
        })
    }
}

/// Der Bootstrap-Key ist ein Admin-Key und der einzige, den ein Mensch wählt: kurze Werte und der
/// Platzhalter aus `.env.example` werden abgelehnt (die API hat keine Bremse gegen Durchprobieren).
fn bootstrap_key(v: Option<String>) -> anyhow::Result<Option<String>> {
    let Some(k) = v.map(|k| k.trim().to_string()).filter(|k| !k.is_empty()) else { return Ok(None) };
    if k.len() < MIN_BOOTSTRAP_KEY_LEN || k.starts_with("change-me") {
        anyhow::bail!(
            "BOOTSTRAP_API_KEY must be a random value of at least {MIN_BOOTSTRAP_KEY_LEN} characters \
             (e.g. `openssl rand -hex 32`), not the placeholder from .env.example"
        );
    }
    Ok(Some(k))
}

const MIN_BOOTSTRAP_KEY_LEN: usize = 24;

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}

fn env_bool(key: &str, default: bool) -> anyhow::Result<bool> {
    match std::env::var(key) {
        Err(_) => Ok(default),
        Ok(v) => match v.trim().to_lowercase().as_str() {
            "" => Ok(default),
            "1" | "true" | "yes" | "on" => Ok(true),
            "0" | "false" | "no" | "off" => Ok(false),
            _ => anyhow::bail!("{key} must be true or false"),
        },
    }
}
