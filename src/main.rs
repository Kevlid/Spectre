mod commands;
mod data;
mod environment;
mod events;
mod sharding;

use std::{collections::HashMap, sync::Arc};

use std::time::Duration;

use sqlx::{
    Pool, Postgres,
    migrate::Migrator,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use tracing_subscriber::EnvFilter;
use twilight_cache_inmemory::{DefaultInMemoryCache, ResourceType};
use twilight_gateway::Intents;
use twilight_http::Client;
use twilight_model::{
    channel::message::AllowedMentions,
    id::{Id, marker::ApplicationMarker},
};
use twilight_standby::Standby;
use twilight_util::builder::interaction_response::ChannelMessageBuilder;

#[allow(dead_code)]
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Clone)]
pub struct BotState {
    pub pool: Arc<Pool<Postgres>>,
    pub application_id: Arc<Id<ApplicationMarker>>,
    pub http: Arc<Client>,
    pub standby: Arc<Standby>,
    pub commands: Arc<HashMap<String, String>>,
    pub cache: Arc<DefaultInMemoryCache>,
    pub data: Arc<data::DataCache>,
}

fn message_response() -> ChannelMessageBuilder {
    ChannelMessageBuilder::new().allowed_mentions(AllowedMentions::default())
}

#[tokio::main]
async fn main() -> Result<()> {
    rustls::crypto::ring::default_provider()
        .install_default()
        .expect("[RustLS] (Ring) couldnt install");

    let env = environment::Environment::load()?;
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    // Connect to Database
    let migrator: Migrator = sqlx::migrate!("./src/migrations");
    let connect_options = env
        .database_url
        .parse::<PgConnectOptions>()?
        .statement_cache_capacity(256);
    let pool = PgPoolOptions::new()
        .max_connections(env.database_max_connections.max(1))
        .min_connections(1)
        .acquire_timeout(Duration::from_secs(5))
        .connect_with(connect_options)
        .await?;
    migrator.run(&pool).await?;
    let pool = Arc::new(pool);

    let data = Arc::new(data::DataCache::new(Duration::from_secs(
        env.cache_ttl_seconds.max(1),
    )));

    let intents = Intents::GUILDS
        | Intents::GUILD_MESSAGES
        | Intents::DIRECT_MESSAGES
        | Intents::MESSAGE_CONTENT;
    let http = Arc::new(
        Client::builder()
            .token(env.discord_bot_token.clone())
            .default_allowed_mentions(AllowedMentions::default())
            .build(),
    );
    let standby = Arc::new(Standby::new());
    let cache = Arc::new(
        DefaultInMemoryCache::builder()
            .resource_types(
                ResourceType::GUILD
                    | ResourceType::CHANNEL
                    | ResourceType::ROLE
                    | ResourceType::USER_CURRENT,
            )
            .message_cache_size(0)
            .build(),
    );

    // Get commands
    let mut built_global_commands = vec![];
    let mut all_global_commands = HashMap::new();
    for (_, command) in commands::GLOBALLY_REGISTERED.iter() {
        if let Some(chat_input) = &command.chat_input {
            all_global_commands.insert(
                format!("chatinput-{}", chat_input.name),
                command.internal_command_id.to_string(),
            );
            built_global_commands.push(chat_input.build(None));
        }
        if let Some(user) = &command.user {
            all_global_commands.insert(
                format!("user-{}", user.name),
                command.internal_command_id.to_string(),
            );
            built_global_commands.push(user.build(None));
        }
        if let Some(message) = &command.message {
            all_global_commands.insert(
                format!("message-{}", message.name),
                command.internal_command_id.to_string(),
            );
            built_global_commands.push(message.build(None));
        }
    }

    let mut all_guild_commands = HashMap::new();
    for (_, command) in commands::GUILD_REGISTERED.iter() {
        if let Some(chat_input) = &command.chat_input {
            all_guild_commands.insert(
                format!("chatinput-{}", chat_input.name),
                command.internal_command_id.to_string(),
            );
        }
        if let Some(user) = &command.user {
            all_guild_commands.insert(
                format!("user-{}", user.name),
                command.internal_command_id.to_string(),
            );
        }
        if let Some(message) = &command.message {
            all_guild_commands.insert(
                format!("message-{}", message.name),
                command.internal_command_id.to_string(),
            );
        }
    }

    let application_id = Arc::new(http.current_user_application().await?.model().await?.id);
    let state = BotState {
        pool: pool,
        application_id: application_id,
        http: http,
        standby: standby,
        commands: Arc::new(all_global_commands),
        cache,
        data,
    };

    // At some point build a better command manager for global commands
    if env.sync_global_commands {
        println!("syncing global commands");
        state
            .http
            .interaction(*state.application_id)
            .set_global_commands(&built_global_commands)
            .await?;
    }

    sharding::run(state, env.discord_bot_token, intents, env.shard_count).await
}

#[test]
fn message_mentions_require_explicit_permission() {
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
