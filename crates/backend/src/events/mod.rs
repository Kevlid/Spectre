mod interaction_create;
mod ready;

use twilight_gateway::Event;

use crate::{Result, state::AppState};

pub async fn handle_event(state: AppState, event: Event) -> Result<()> {
    match event {
        Event::InteractionCreate(interaction_create) => {
            interaction_create::on_interaction_create(state, interaction_create).await?;
        }
        Event::Ready(ready) => ready::on_ready(state, ready).await?,
        Event::GuildDelete(guild_delete) if guild_delete.unavailable != Some(true) => {
            state
                .cache
                .invalidate_guild(guild_delete.id.get() as i64)
                .await;
        }
        _ => {}
    }

    Ok(())
}
