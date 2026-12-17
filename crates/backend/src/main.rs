mod bot;
mod commands;
mod data;
mod events;
mod server;
mod sharding;
mod state;

use std::sync::{Arc, OnceLock};

use sqlx::{Pool, Postgres, migrate::Migrator, postgres::PgPool};
use tracing_subscriber::EnvFilter;

use crate::data::DataCache;

#[allow(dead_code)]
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[tokio::main]
async fn main() -> Result<()> {
    rustls::crypto::ring::default_provider()
        .install_default()
        .expect("[RustLS] (Ring) couldnt install");
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let env = state::Environment::load()?;

    // Connect to Database
    let migrator: Migrator = sqlx::migrate!("./src/migrations");
    let pool = PgPool::connect(&env.database_url).await?;
    migrator.run(&pool).await?;

    let cache = DataCache::new(Duration::from_secs(env.cache_ttl_seconds.max(1)));

    let state = AppState {
        environment: Arc::new(env)
        pool: pool,
        cache: Arc::new(cache),
        application_id: Arc::new(OnceLock::new()),
        http: Arc::new(OnceLock::new()),
        standby: Arc::new(OnceLock::new()),
        storage: Arc::new(OnceLock::new()),
        commands: Arc::new(OnceLock::new()),
    };

    bot::run(state.clone()).await?;
    server::run(state.clone()).await?;
    Ok(())
}
