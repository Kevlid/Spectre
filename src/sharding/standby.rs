use twilight_gateway::Event;
use twilight_model::{application::interaction::InteractionData, channel::message::MessageFlags};
use twilight_util::builder::interaction_response::ChannelMessageBuilder;

use crate::{BotState, Result};

pub fn is_expired_component(event: &Event) -> bool {
    let Event::InteractionCreate(interaction) = event else {
        return false;
    };
    let Some(InteractionData::MessageComponent(component)) = interaction.data.as_ref() else {
        return false;
    };
    component.custom_id.starts_with('$')
}

pub async fn respond_expired(state: &BotState, event: &Event) -> Result<()> {
    let Event::InteractionCreate(interaction) = event else {
        return Ok(());
    };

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
