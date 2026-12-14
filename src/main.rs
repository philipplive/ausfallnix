mod api;
mod config;
mod engine;
mod models;
mod sensors;
mod sysmon;

use std::sync::Arc;

use anyhow::Context;
use sha2::{Digest, Sha256};
use sqlx::postgres::PgPoolOptions;
use tracing_subscriber::EnvFilter;

/// Versionsnummer der Anwendung (aus der Datei `VERSION` im Projektverzeichnis, beim Build eingebettet)
pub const VERSION: &str = include_str!("../VERSION").trim_ascii();

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info,sqlx=warn".into()))
        .init();

    let _ = rustls::crypto::ring::default_provider().install_default();
    tracing::info!(version = VERSION, "starting ausfallnix");

    let cfg = config::Config::from_env()?;

    let pool = PgPoolOptions::new()
        .max_connections(cfg.db_max_connections)
        .connect(&cfg.database_url)
        .await
        .context("connecting to database")?;

    sqlx::migrate!("./migrations").run(&pool).await.context("running migrations")?;
    tracing::info!("database migrated");

    if let Some(key) = &cfg.bootstrap_api_key {
        bootstrap_key(&pool, key).await?;
    }

    // Vor der Engine: der Sensor `system` liest daraus
    let sysmon = sysmon::SysMon::start_global();
    sensors::system::init(pool.clone());
    let engine = engine::Engine::start(pool.clone(), cfg.max_concurrent_checks).await?;

    let ui = api::UiOptions { enabled: cfg.ui_enabled, read_only: cfg.ui_read_only, auth: cfg.ui_auth };
    let app = api::router(api::AppState { pool, engine: Arc::clone(&engine), sysmon, ui, auth_cache: Default::default(), health_cache: Default::default() });
    match (cfg.ui_enabled, cfg.ui_auth) {
        (false, _) => {}
        (true, api::auth::UiAuth::Key) => tracing::info!(read_only = cfg.ui_read_only, "web UI enabled at / (login with API key)"),
        (true, api::auth::UiAuth::None) => tracing::warn!(
            read_only = cfg.ui_read_only,
            "web UI enabled at / WITHOUT login (UI_AUTH=none) - anyone who can reach it has full access!"
        ),
    }
    let listener = tokio::net::TcpListener::bind(&cfg.listen_addr).await?;
    tracing::info!(addr = %cfg.listen_addr, "API listening");

    // Beim Signal sofort die Engine-Token auslösen: Checks stoppen, Live-Verbindungen (SSE) enden.
    // Ohne das würde der Server auf offene Browser-Verbindungen warten und dabei weiter prüfen.
    let token = engine.shutdown_token();
    let server = axum::serve(listener, app).with_graceful_shutdown({
        let token = token.clone();
        async move {
            shutdown_signal().await;
            token.cancel();
        }
    });
    tokio::select! {
        r = server => r?,
        _ = async {
            token.cancelled().await;
            tokio::time::sleep(std::time::Duration::from_secs(10)).await;
        } => tracing::warn!("open connections did not close within 10 s, shutting down anyway"),
    }

    engine.shutdown().await;
    tracing::info!("stopped");
    Ok(())
}

/// Admin-Key aus `BOOTSTRAP_API_KEY`:
/// - Ist der Key `bootstrap` aktiv, wird er auf den Wert aus der Umgebung gesetzt (Rotation per Neustart).
/// - Wurde er widerrufen und gibt es andere aktive Admin-Keys, bleibt er widerrufen.
/// - Gibt es keinen aktiven Admin-Key (erster Start oder ausgesperrt), wird er (wieder) angelegt.
async fn bootstrap_key(pool: &sqlx::PgPool, key: &str) -> anyhow::Result<()> {
    let hash = Sha256::digest(key.as_bytes()).to_vec();
    let prefix: String = key.chars().take(4).collect();
    let mut tx = pool.begin().await?;
    let active: Option<(i64, Vec<u8>)> =
        sqlx::query_as("SELECT id, key_hash FROM api_keys WHERE name = 'bootstrap' AND revoked_at IS NULL")
            .fetch_optional(&mut *tx)
            .await?;
    if let Some((id, old_hash)) = active {
        if old_hash != hash {
            // Ein früher widerrufener Key mit demselben Wert würde den eindeutigen Hash blockieren
            sqlx::query("DELETE FROM api_keys WHERE key_hash = $1 AND id <> $2 AND revoked_at IS NOT NULL")
                .bind(&hash)
                .bind(id)
                .execute(&mut *tx)
                .await?;
            // Neuer Wert: Logins mit dem alten Key beenden (er könnte der Grund für den Wechsel sein)
            let ended = sqlx::query("DELETE FROM ui_sessions WHERE api_key_id = $1").bind(id).execute(&mut *tx).await?;
            tracing::info!(sessions_ended = ended.rows_affected(), "bootstrap API key changed");
        }
        sqlx::query("UPDATE api_keys SET key_hash = $1, prefix = $2, role = 'admin', expires_at = NULL WHERE id = $3")
            .bind(&hash)
            .bind(&prefix)
            .bind(id)
            .execute(&mut *tx)
            .await
            .context("setting bootstrap API key (is the same value already used by another active key?)")?;
        tx.commit().await?;
        tracing::info!("bootstrap API key ensured");
        return Ok(());
    }
    let has_admin: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM api_keys WHERE role = 'admin' AND revoked_at IS NULL
                        AND (expires_at IS NULL OR expires_at > now()))",
    )
    .fetch_one(&mut *tx)
    .await?;
    if has_admin {
        tracing::info!("bootstrap API key is revoked and other admin keys exist - BOOTSTRAP_API_KEY is ignored");
        return Ok(());
    }
    // Ein früher widerrufener Bootstrap-Key mit demselben Wert wird reaktiviert (key_hash ist eindeutig)
    sqlx::query(
        "INSERT INTO api_keys (name, key_hash, prefix, role) VALUES ('bootstrap', $1, $2, 'admin')
         ON CONFLICT (key_hash) DO UPDATE
         SET name = 'bootstrap', prefix = EXCLUDED.prefix, role = 'admin', revoked_at = NULL, expires_at = NULL",
    )
    .bind(&hash)
    .bind(&prefix)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    tracing::warn!("no active admin API key found - bootstrap API key created from BOOTSTRAP_API_KEY");
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            s.recv().await;
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! { _ = ctrl_c => {}, _ = term => {} }
    tracing::info!("shutting down");
}
