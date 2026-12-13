use twilight_gateway::Event;
use twilight_model::gateway::payload::incoming::InteractionCreate;
use twilight_model::{application::interaction::InteractionData, channel::message::MessageFlags};
use twilight_util::builder::interaction_response::ChannelMessageBuilder;

use crate::{BotState, Result};

pub fn expired_component(event: &Event) -> Option<&InteractionCreate> {
    if let Event::InteractionCreate(interaction) = event
        && let Some(InteractionData::MessageComponent(component)) = &interaction.data
        && component.custom_id.starts_with('$')
    {
        return Some(interaction);
    }
    None
}

pub async fn respond_expired(state: &BotState, interaction: &InteractionCreate) -> Result<()> {
    let response = ChannelMessageBuilder::new()
        .content("This item has expired or you cannot use it")
        .flags(MessageFlags::EPHEMERAL)
        .build();

    state
        .http
        .interaction(*state.application_id)
        .create_response(interaction.id, &interaction.token, &response)
        .await?;

    Ok(())
}
