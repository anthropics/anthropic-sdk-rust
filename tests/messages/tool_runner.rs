// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

//! `Messages::tool_runner`.

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use anthropic::{
    ErrorType,
    transport::mock::MockHttpClient,
    types::messages::{
        ContentBlockParam, Message, MessageCreateParams, MessageParam, Model, RunnableTool,
        StopReason, TextBlockParam, Tool, ToolCall, ToolInputSchema, ToolUseBlockParam,
    },
};
use serde_json::{Value, json};

fn call(id: &str, name: &str, input: Value) -> ContentBlockParam {
    let call = ToolUseBlockParam::builder().id(id).name(name);
    call.input(input).build().into()
}

fn params() -> MessageCreateParams {
    MessageCreateParams::new(Model::ClaudeOpus5_5, [MessageParam::user("Weather?")], 1024)
}

/// A tool named `weather` that counts its calls, and fails for the city "Nowhere".
fn weather(calls: &Arc<AtomicUsize>) -> RunnableTool {
    let schema = ToolInputSchema::from_raw(json!({
        "type": "object",
        "properties": { "city": { "type": "string" } },
        "required": ["city"]
    }));
    let definition = Tool::builder().name("weather").input_schema(schema).build();
    let calls = Arc::clone(calls);
    RunnableTool::new(definition, move |call: ToolCall| {
        calls.fetch_add(1, Ordering::SeqCst);
        async move {
            match call.input["city"].as_str() {
                Some("Nowhere") => Err("no such city".to_owned()),
                Some(city) => Ok(format!("Rain in {city}.")),
                None => Err("no city".to_owned()),
            }
        }
    })
}

/// The `tool_result` blocks of the last message of a request.
fn results(request: &Value) -> Vec<Value> {
    let messages = request["messages"].as_array().cloned().unwrap_or_default();
    let last = messages.last().cloned().unwrap_or_default();
    assert_eq!(last["role"], "user");
    last["content"].as_array().cloned().unwrap_or_default()
}

#[tokio::test]
async fn the_runner_sends_tool_results_back_until_the_model_answers() {
    let api = MockHttpClient::new();
    api.push_message(Message::mock([call(
        "toolu_1",
        "weather",
        json!({ "city": "Paris" }),
    )]))
    .push_message(Message::mock("Take an umbrella."));
    let count = Arc::new(AtomicUsize::new(0));

    let reply = api
        .client()
        .messages()
        .tool_runner(params())
        .add_tool(weather(&count))
        .await;

    assert_eq!(
        reply.map(|reply| reply.text()).ok().as_deref(),
        Some("Take an umbrella.")
    );
    assert_eq!(count.load(Ordering::SeqCst), 1);
    let requests = api.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].json()["tools"][0]["name"], "weather");
    let sent = requests[1].json();
    assert_eq!(sent["messages"][1]["role"], "assistant");
    assert_eq!(
        results(&sent),
        [json!({ "type": "tool_result", "tool_use_id": "toolu_1", "content": "Rain in Paris." })]
    );
}

#[tokio::test]
async fn a_failed_tool_bad_input_or_unknown_tool_becomes_an_error_result() {
    let api = MockHttpClient::new();
    api.push_message(Message::mock([
        call("toolu_1", "weather", json!({ "city": "Nowhere" })),
        call("toolu_2", "weather", json!({ "town": "Paris" })),
        call("toolu_3", "clock", json!({})),
    ]))
    .push_message(Message::mock("Sorry."));
    let count = Arc::new(AtomicUsize::new(0));

    let reply = api
        .client()
        .messages()
        .tool_runner(params())
        .add_tool(weather(&count))
        .await;

    assert!(reply.is_ok());
    let results = results(&api.last_request().json());
    let errors: Vec<_> = results
        .iter()
        .map(|result| (&result["tool_use_id"], &result["is_error"]))
        .collect();
    assert_eq!(
        errors,
        [
            (&json!("toolu_1"), &json!(true)),
            (&json!("toolu_2"), &json!(true)),
            (&json!("toolu_3"), &json!(true)),
        ]
    );
    assert_eq!(results[0]["content"], "no such city");
    assert_eq!(results[2]["content"], "There is no tool named \"clock\".");
}

#[tokio::test]
async fn the_runner_drops_empty_text_before_sending_a_reply_back() {
    let api = MockHttpClient::new();
    let empty: ContentBlockParam = TextBlockParam::new("").into();
    api.push_message(Message::mock([
        empty,
        call("toolu_1", "weather", json!({ "city": "Oslo" })),
    ]))
    .push_message(Message::mock("Snow."));
    let count = Arc::new(AtomicUsize::new(0));

    let mut runner = api
        .client()
        .messages()
        .tool_runner(params())
        .add_tool(weather(&count));
    let first = runner.try_next().await.ok().flatten();
    assert_eq!(first.map(|reply| reply.content.len()), Some(2));
    assert!(runner.try_next().await.is_ok());

    let sent = api.last_request().json();
    let blocks = sent["messages"][1]["content"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let kinds: Vec<_> = blocks.iter().map(|block| block["type"].clone()).collect();
    assert_eq!(kinds, [json!("tool_use")]);
}

#[tokio::test]
async fn the_runner_stops_after_max_iterations() {
    let api = MockHttpClient::new();
    for id in ["toolu_1", "toolu_2", "toolu_3"] {
        api.push_message(Message::mock([call(
            id,
            "weather",
            json!({ "city": "Rome" }),
        )]));
    }
    let count = Arc::new(AtomicUsize::new(0));

    let runner = api
        .client()
        .messages()
        .tool_runner(params())
        .add_tool(weather(&count));
    let reply = runner.max_iterations(2).await;

    assert_eq!(reply.ok().map(|reply| reply.tool_uses().count()), Some(1));
    assert_eq!(api.requests().len(), 2);
    assert_eq!(api.remaining(), 1);
}

#[tokio::test]
async fn zero_max_iterations_is_an_error_without_a_request() {
    let api = MockHttpClient::new();
    let runner = api
        .client()
        .messages()
        .tool_runner(params())
        .max_iterations(0);
    assert!(runner.await.is_err());
    assert!(api.requests().is_empty());
}

#[tokio::test]
async fn after_an_error_the_runner_sends_the_same_request_without_running_tools_twice() {
    let api = MockHttpClient::new();
    api.push_message(Message::mock([call(
        "toolu_1",
        "weather",
        json!({ "city": "Lima" }),
    )]))
    .push_api_error(400, ErrorType::InvalidRequest, "Bad")
    .push_message(Message::mock("Sunny."));
    let count = Arc::new(AtomicUsize::new(0));

    let mut runner = api
        .client()
        .messages()
        .tool_runner(params())
        .add_tool(weather(&count));
    assert!(runner.try_next().await.is_ok());
    assert!(runner.try_next().await.is_err());
    let reply = runner.try_next().await.ok().flatten();

    assert_eq!(reply.map(|reply| reply.text()).as_deref(), Some("Sunny."));
    assert_eq!(count.load(Ordering::SeqCst), 1);
    let requests = api.requests();
    assert_eq!(requests[1].json(), requests[2].json());
    assert!(runner.try_next().await.ok().flatten().is_none());
}

fn paused(text: &str) -> Message {
    let mut reply = Message::mock(text);
    reply.stop_reason = Some(StopReason::PauseTurn);
    reply
}

#[tokio::test]
async fn a_paused_turn_is_sent_back_as_it_came_so_the_model_goes_on() {
    let api = MockHttpClient::new();
    api.push_message(paused("Searching"))
        .push_message(Message::mock("Found it."));
    let count = Arc::new(AtomicUsize::new(0));

    let reply = api
        .client()
        .messages()
        .tool_runner(params())
        .add_tool(weather(&count))
        .await;

    assert_eq!(
        reply.map(|reply| reply.text()).ok().as_deref(),
        Some("Found it.")
    );
    assert_eq!(count.load(Ordering::SeqCst), 0);
    let requests = api.requests();
    assert_eq!(requests.len(), 2);
    let messages = requests[1].json()["messages"].clone();
    assert_eq!(messages.as_array().map(Vec::len), Some(2));
    assert_eq!(messages[1]["role"], "assistant");
    assert_eq!(messages[1]["content"][0]["text"], "Searching");
}

#[tokio::test]
async fn a_paused_turn_counts_toward_max_iterations() {
    let api = MockHttpClient::new();
    api.push_message(paused("Searching"))
        .push_message(Message::mock("Found it."));

    let runner = api
        .client()
        .messages()
        .tool_runner(params())
        .max_iterations(1);
    let reply = runner.await;

    assert_eq!(
        reply.ok().and_then(|reply| reply.stop_reason),
        Some(StopReason::PauseTurn)
    );
    assert_eq!(api.requests().len(), 1);
}
