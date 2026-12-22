use crate::Result;
use std::{
    collections::HashMap,
    env,
    net::SocketAddr,
    sync::{Arc, OnceLock},
};

#[derive(Clone)]
pub struct Environment {
    // Discord
    pub discord_bot_token: String,
    pub sync_global_commands: bool,
    pub shard_count: Option<u32>,

    // Database
    pub database_url: String,
    pub cache_ttl_seconds: u64,

    pub web_address: SocketAddr,
}

impl Environment {
    pub fn load() -> Result<Self> {
        if let Err(error) = dotenvy::dotenv()
            && !error.not_found()
        {
            return Err(error.into());
        }
        Ok(Self {
            discord_bot_token: env::var("DISCORD_BOT_TOKEN")
                .map_err(|_| "Missing DISCORD_BOT_TOKEN in env values")?,
            shard_count: env::var("SHARD_COUNT")
                .ok()
                .and_then(|value| value.trim().parse::<u32>().ok())
                .filter(|count| *count > 0),
            sync_global_commands: env::var("SYNC_GLOBAL_COMMANDS")
                .map(|value| value.parse::<bool>().unwrap_or(false))
                .unwrap_or(false),
            database_url: env::var("DATABASE_URL")
                .map_err(|_| "Missing DATABASE_URL in env values")?,
            cache_ttl_seconds: parse_or("CACHE_TTL_SECONDS", 300),
            web_address: parse_or("WEB_ADDRESS", SocketAddr::from(([127, 0, 0, 1], 3400))),
        })
    }
}

#[derive(Clone)]
pub struct AppState {
    pub environment: Arc<Environment>,
    pub pool: sqlx::Pool<sqlx::Postgres>,
    pub cache: Arc<crate::data::DataCache>,
    pub application_id:
        Arc<OnceLock<twilight_model::id::Id<twilight_model::id::marker::ApplicationMarker>>>,
    pub http: Arc<OnceLock<twilight_http::Client>>,
    pub standby: Arc<OnceLock<twilight_standby::Standby>>,
    pub storage: Arc<OnceLock<twilight_cache_inmemory::DefaultInMemoryCache>>,
    pub commands: Arc<OnceLock<HashMap<String, String>>>,
}

impl AppState {
    pub fn application_id(
        &self,
    ) -> Result<twilight_model::id::Id<twilight_model::id::marker::ApplicationMarker>> {
        self.application_id
            .get()
            .copied()
            .ok_or("application_id not set".into())
    }

    pub fn http(&self) -> Result<&twilight_http::Client> {
        self.http.get().ok_or("http not set".into())
    }

    pub fn standby(&self) -> Result<&twilight_standby::Standby> {
        self.standby.get().ok_or("standby not set".into())
    }

    pub fn storage(&self) -> Result<&twilight_cache_inmemory::DefaultInMemoryCache> {
        self.storage.get().ok_or("storage not set".into())
    }

    pub fn commands(&self) -> Result<&HashMap<String, String>> {
        self.commands.get().ok_or("commands not set".into())
    }
}

fn parse_or<T: std::str::FromStr>(key: &str, default: T) -> T {
    env::var(key)
        .ok()
        .and_then(|value| value.trim().parse::<T>().ok())
        .unwrap_or(default)
}
