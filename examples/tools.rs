// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

//! Gives Claude a tool, runs the calls and sends the results back until Claude has its answer.
//!
//! ```sh
//! ANTHROPIC_API_KEY=... cargo run --example tools --features schemars
//! ```

use anthropic::{
    Client,
    types::messages::{
        ContentBlock, MessageCreateParams, MessageParam, Model, StopReason, Tool,
        ToolResultBlockParam, ToolUseBlock,
    },
};

#[derive(serde::Deserialize, schemars::JsonSchema)]
struct Place {
    /// A city, such as Paris
    city: String,
}

fn get_weather(call: &ToolUseBlock) -> ToolResultBlockParam {
    match call.parse_input::<Place>() {
        Ok(place) => call.result(format!("It is 14°C and raining in {}.", place.city)),
        Err(error) => call.error_result(error.to_string()),
    }
}

#[tokio::main]
async fn main() -> anthropic::Result<()> {
    let client = Client::from_env()?;

    let weather =
        Tool::for_type::<Place>("get_weather").description("The current weather in a city");
    let question = MessageParam::user("Should I take an umbrella in Paris today?");
    let mut params =
        MessageCreateParams::new(Model::ClaudeOpus5_5, [question], 1024).add_tool(weather);

    for _ in 0..10 {
        // After an error, send `params` again. Starting over would run the tools twice.
        let mut reply = client.messages().create(&params).await?;
        println!("{}", reply.text());
        // A reply that stopped for another reason can contain an unfinished tool call.
        if reply.stop_reason != Some(StopReason::ToolUse) {
            return Ok(());
        }
        let results: Vec<_> = reply.tool_uses().map(get_weather).collect();
        // The API rejects empty text in a request.
        reply.content.retain(|block| match block {
            ContentBlock::Text(text) => !text.text.is_empty(),
            _ => true,
        });
        params = params
            .add_message(reply)
            .add_message(MessageParam::user(results));
    }
    println!("Stopped after 10 replies.");
    Ok(())
}
