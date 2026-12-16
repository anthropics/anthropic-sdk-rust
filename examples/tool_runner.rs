// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

//! Gives Claude a tool, and lets the beta tool runner run the calls until Claude has its answer.
//!
//! ```sh
//! ANTHROPIC_API_KEY=... cargo run --example tool_runner --features schemars
//! ```

use std::convert::Infallible;

use anthropic::{
    Client,
    types::{
        beta::messages::{BetaMessageParam, BetaRunnableTool, BetaToolCall, MessageCreateParams},
        messages::Model,
    },
};

#[derive(serde::Deserialize, schemars::JsonSchema)]
struct Place {
    /// A city, such as Paris
    city: String,
}

#[tokio::main]
async fn main() -> anthropic::Result<()> {
    let client = Client::from_env()?;

    let weather =
        BetaRunnableTool::for_type("get_weather", |call: BetaToolCall<Place>| async move {
            Ok::<_, Infallible>(format!("It is 14°C and raining in {}.", call.input.city))
        })
        .description("The current weather in a city");
    let question = BetaMessageParam::user("Should I take an umbrella in Paris today?");
    let params = MessageCreateParams::new(Model::ClaudeOpus5_5, [question], 1024);

    // Each reply in turn. Awaiting the runner instead returns only the last reply.
    let mut runner = client
        .beta()
        .messages()
        .tool_runner(params)
        .add_tool(weather)
        .max_iterations(10);
    while let Some(reply) = runner.try_next().await? {
        println!("{}", reply.text());
    }
    Ok(())
}
