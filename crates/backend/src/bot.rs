use crate::{Result, commands, sharding, state::AppState};

use std::collections::HashMap;

use twilight_cache_inmemory::{DefaultInMemoryCache, ResourceType};
use twilight_gateway::Intents;
use twilight_http::Client;
use twilight_model::channel::message::AllowedMentions;
use twilight_standby::Standby;

pub async fn run(state: AppState) -> Result<()> {
    let intents = Intents::GUILDS
        | Intents::GUILD_MESSAGES
        | Intents::DIRECT_MESSAGES
        | Intents::MESSAGE_CONTENT;
    let _ = state.http.set(
        Client::builder()
            .token(state.environment.discord_bot_token.clone())
            .default_allowed_mentions(AllowedMentions::default()) // Does this mean its disables all mentions unless spesified else?
            .build(),
    );
    let _ = state.standby.set(Standby::new());
    let _ = state.storage.set(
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
    let _ = state.commands.set(all_global_commands);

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

    let _ = state.application_id.set(
        state
            .http()?
            .current_user_application()
            .await?
            .model()
            .await?
            .id,
    );

    // At some point build a better command manager for global commands
    if state.environment.sync_global_commands {
        println!("syncing global commands");
        state
            .http()?
            .interaction(state.application_id()?)
            .set_global_commands(&built_global_commands)
            .await?;
    }

    let shard_count = state.environment.shard_count.clone();
    sharding::run(state, intents, shard_count).await
}
