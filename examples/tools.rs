// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

//! Gives Claude a tool, and lets a tool runner run the calls until Claude has its answer.
//!
//! ```sh
//! ANTHROPIC_API_KEY=... cargo run --example tools --features schemars
//! ```

use std::convert::Infallible;

use anthropic::{
    Client,
    types::messages::{MessageCreateParams, MessageParam, Model, RunnableTool, ToolCall},
};

#[derive(serde::Deserialize, schemars::JsonSchema)]
struct Place {
    /// A city, such as Paris
    city: String,
}

#[tokio::main]
async fn main() -> anthropic::Result<()> {
    let client = Client::from_env()?;

    let weather = RunnableTool::for_type("get_weather", |call: ToolCall<Place>| async move {
        Ok::<_, Infallible>(format!("It is 14°C and raining in {}.", call.input.city))
    })
    .description("The current weather in a city");
    let question = MessageParam::user("Should I take an umbrella in Paris today?");
    let params = MessageCreateParams::new(Model::ClaudeOpus5_5, [question], 1024);

    // Each reply in turn, with its text. Awaiting the runner instead returns the last reply.
    let mut runner = client.messages().tool_runner(params).add_tool(weather);
    while let Some(reply) = runner.try_next().await? {
        println!("{}", reply.text());
    }
    Ok(())
}
