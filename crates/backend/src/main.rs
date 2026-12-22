mod bot;
mod commands;
mod data;
mod events;
mod server;
mod sharding;
mod state;

use std::{
    sync::{Arc, OnceLock},
    time::Duration,
};

use sqlx::{migrate::Migrator, postgres::PgPool};
use tracing_subscriber::EnvFilter;
use twilight_model::channel::message::AllowedMentions;
use twilight_util::builder::interaction_response::ChannelMessageBuilder;

use crate::{data::DataCache, state::AppState};

#[allow(dead_code)]
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

fn message_response() -> ChannelMessageBuilder {
    ChannelMessageBuilder::new().allowed_mentions(AllowedMentions::default())
}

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
        environment: Arc::new(env),
        pool: pool,
        cache: Arc::new(cache),
        application_id: Arc::new(OnceLock::new()),
        http: Arc::new(OnceLock::new()),
        standby: Arc::new(OnceLock::new()),
        storage: Arc::new(OnceLock::new()),
        commands: Arc::new(OnceLock::new()),
    };

    let server_state = state.clone();
    tokio::spawn(async move {
        if let Err(error) = server::run(server_state).await {
            tracing::error!(%error, "web server failed");
        }
    });
    bot::run(state).await
}

#[test]
fn message_mentions_require_explicit_permission() {
    use twilight_model::id::Id;

    let response = message_response()
        .content("<@123> <@&456> @everyone @here")
        .build();
    let payload = serde_json::to_value(response).unwrap();
    assert_eq!(
        payload["data"]["allowed_mentions"],
        serde_json::json!({"parse": []})
    );

    let allowed = AllowedMentions {
        users: vec![Id::new(123)],
        ..Default::default()
    };
    let response = message_response()
        .allowed_mentions(allowed.clone())
        .content("<@123>")
        .build();
    assert_eq!(response.data.unwrap().allowed_mentions, Some(allowed));
}
