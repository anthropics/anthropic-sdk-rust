// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

//! `beta().messages().tool_runner()`.

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use anthropic::{
    ErrorType,
    transport::mock::MockHttpClient,
    types::{
        beta::messages::{
            BetaContentBlockParam, BetaMessage, BetaMessageParam, BetaRunnableTool, BetaStopReason,
            BetaTextBlockParam, BetaTool, BetaToolCall, BetaToolInputSchema, BetaToolRunner,
            BetaToolUseBlockParam, MessageCreateParams,
        },
        messages::Model,
    },
};
use serde_json::{Value, json};
use tokio::sync::Notify;

fn call(id: &str, name: &str, input: Value) -> BetaContentBlockParam {
    let call = BetaToolUseBlockParam::builder().id(id).name(name);
    call.input(input).build().into()
}

fn stopped(text: &str, reason: BetaStopReason) -> BetaMessage {
    let mut reply = BetaMessage::mock(text);
    reply.stop_reason = Some(reason);
    reply
}

/// A runner with a tool named `weather` that counts its calls, and fails for the city "Nowhere" or
/// without a city.
fn runner(api: &MockHttpClient, calls: &Arc<AtomicUsize>) -> BetaToolRunner {
    let schema = BetaToolInputSchema::from_raw(json!({
        "type": "object",
        "properties": { "city": { "type": "string" } }
    }));
    let calls = Arc::clone(calls);
    let weather = BetaRunnableTool::new(
        BetaTool::new("weather", schema),
        move |call: BetaToolCall| {
            calls.fetch_add(1, Ordering::SeqCst);
            async move {
                let city = call.input["city"].as_str().ok_or("no city")?;
                if city == "Nowhere" {
                    return Err("no such city".into());
                }
                Ok(format!("Rain in {city}."))
            }
        },
    );
    let question = BetaMessageParam::user("Weather?");
    let params = MessageCreateParams::new(Model::ClaudeOpus5_5, [question], 1024);
    api.client()
        .beta()
        .messages()
        .tool_runner(params)
        .add_tool(weather)
}

/// The messages of a request.
fn messages(request: &Value) -> Vec<Value> {
    request["messages"].as_array().cloned().unwrap_or_default()
}

/// The content of the last message of a request.
fn last_content(request: &Value) -> Vec<Value> {
    let last = messages(request).last().cloned().unwrap_or_default();
    last["content"].as_array().cloned().unwrap_or_default()
}

#[tokio::test]
async fn the_runner_sends_tool_results_back_until_the_model_answers() {
    let api = MockHttpClient::new();
    api.push_message(BetaMessage::mock([call(
        "toolu_1",
        "weather",
        json!({ "city": "Paris" }),
    )]))
    .push_message(BetaMessage::mock("Take an umbrella."));
    let count = Arc::new(AtomicUsize::new(0));

    let reply = runner(&api, &count).await;

    assert_eq!(
        reply.map(|reply| reply.text()).ok().as_deref(),
        Some("Take an umbrella.")
    );
    assert_eq!(count.load(Ordering::SeqCst), 1);
    let requests = api.requests();
    assert_eq!(requests.len(), 2);
    for request in &requests {
        assert_eq!(request.header("x-stainless-helper"), Some("BetaToolRunner"));
    }
    assert_eq!(requests[0].json()["tools"][0]["name"], "weather");
    let sent = requests[1].json();
    assert_eq!(messages(&sent)[1]["role"], "assistant");
    assert_eq!(
        last_content(&sent),
        [json!({ "type": "tool_result", "tool_use_id": "toolu_1", "content": "Rain in Paris." })]
    );
}

#[tokio::test]
async fn a_failed_tool_or_an_unknown_tool_becomes_an_error_result() {
    let api = MockHttpClient::new();
    api.push_message(BetaMessage::mock([
        call("toolu_1", "weather", json!({ "city": "Nowhere" })),
        call("toolu_2", "weather", json!(["not", "an", "object"])),
        call("toolu_3", "clock", json!({})),
        call("toolu_4", "weather", json!({})),
    ]))
    .push_message(BetaMessage::mock("Sorry."));
    let count = Arc::new(AtomicUsize::new(0));

    assert!(runner(&api, &count).await.is_ok());

    let results = last_content(&api.last_request().json());
    let ids_and_errors: Vec<_> = (results.iter())
        .map(|result| (result["tool_use_id"].clone(), result["is_error"].clone()))
        .collect();
    assert_eq!(
        ids_and_errors,
        [
            (json!("toolu_1"), json!(true)),
            (json!("toolu_2"), json!(true)),
            (json!("toolu_3"), json!(true)),
            (json!("toolu_4"), json!(true)),
        ]
    );
    assert_eq!(results[0]["content"], "Error: no such city");
    let not_an_object = results[1]["content"].as_str().unwrap_or_default();
    assert!(not_an_object.starts_with("Error: "), "{not_an_object}");
    assert_eq!(results[2]["content"], "Error: Tool 'clock' not found");
    // An error that `?` returns.
    assert_eq!(results[3]["content"], "Error: no city");
    // The input that is no object does not reach the function.
    assert_eq!(count.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn the_runner_drops_empty_text_before_sending_a_reply_back() {
    let api = MockHttpClient::new();
    let empty: BetaContentBlockParam = BetaTextBlockParam::new("").into();
    let first = BetaMessage::mock([empty, call("toolu_1", "weather", json!({ "city": "Oslo" }))]);
    api.push_message(first)
        .push_message(BetaMessage::mock("Snow."));
    let count = Arc::new(AtomicUsize::new(0));

    let mut runner = runner(&api, &count);
    let first = runner.try_next().await.ok().flatten();
    assert_eq!(first.map(|reply| reply.content.len()), Some(2));
    assert!(runner.try_next().await.is_ok());

    let sent = messages(&api.last_request().json());
    let blocks = sent[1]["content"].as_array().cloned().unwrap_or_default();
    let kinds: Vec<_> = blocks.iter().map(|block| block["type"].clone()).collect();
    assert_eq!(kinds, [json!("tool_use")]);
}

#[tokio::test]
async fn a_paused_or_compacted_turn_is_sent_back_so_the_model_goes_on() {
    for reason in [BetaStopReason::PauseTurn, BetaStopReason::Compaction] {
        let api = MockHttpClient::new();
        api.push_message(stopped("Working", reason))
            .push_message(BetaMessage::mock("Done."));
        let count = Arc::new(AtomicUsize::new(0));

        let reply = runner(&api, &count).await;

        assert_eq!(
            reply.map(|reply| reply.text()).ok().as_deref(),
            Some("Done.")
        );
        assert_eq!(count.load(Ordering::SeqCst), 0);
        let sent = messages(&api.last_request().json());
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[1]["role"], "assistant");
        assert_eq!(sent[1]["content"][0]["text"], "Working");
    }
}

#[tokio::test]
async fn the_runner_stops_at_another_stop_reason() {
    let api = MockHttpClient::new();
    api.push_message(stopped("Cut", BetaStopReason::MaxTokens))
        .push_message(BetaMessage::mock("Not sent."));
    let count = Arc::new(AtomicUsize::new(0));

    let reply = runner(&api, &count).await;

    assert_eq!(reply.map(|reply| reply.text()).ok().as_deref(), Some("Cut"));
    assert_eq!(api.requests().len(), 1);
}

#[tokio::test]
async fn the_runner_has_no_limit_unless_max_iterations_sets_one() {
    let api = MockHttpClient::new();
    for id in ["toolu_1", "toolu_2", "toolu_3"] {
        api.push_message(BetaMessage::mock([call(
            id,
            "weather",
            json!({ "city": "Rome" }),
        )]));
    }
    api.push_message(BetaMessage::mock("Done."));
    let count = Arc::new(AtomicUsize::new(0));

    assert!(runner(&api, &count).await.is_ok());
    assert_eq!(count.load(Ordering::SeqCst), 3);
    assert_eq!(api.requests().len(), 4);

    let api = MockHttpClient::new();
    for id in ["toolu_1", "toolu_2", "toolu_3"] {
        api.push_message(BetaMessage::mock([call(
            id,
            "weather",
            json!({ "city": "Rome" }),
        )]));
    }
    let reply = runner(&api, &count).max_iterations(2).await;
    assert_eq!(reply.ok().map(|reply| reply.tool_uses().count()), Some(1));
    assert_eq!(api.requests().len(), 2);
}

#[tokio::test]
async fn zero_max_iterations_is_an_error_without_a_request() {
    let api = MockHttpClient::new();
    let count = Arc::new(AtomicUsize::new(0));
    assert!(runner(&api, &count).max_iterations(0).await.is_err());
    assert!(api.requests().is_empty());
}

#[tokio::test]
async fn params_mut_changes_the_next_request() {
    let api = MockHttpClient::new();
    api.push_message(BetaMessage::mock([call(
        "toolu_1",
        "weather",
        json!({ "city": "Kyiv" }),
    )]))
    .push_message(BetaMessage::mock("Done."));
    let count = Arc::new(AtomicUsize::new(0));

    let mut runner = runner(&api, &count);
    assert!(runner.try_next().await.is_ok());
    let note = BetaMessageParam::user("Answer in one word.");
    runner.params_mut().messages.push(note);
    assert!(runner.try_next().await.is_ok());

    let sent = messages(&api.last_request().json());
    assert_eq!(sent.len(), 4);
    assert_eq!(sent[3]["content"], "Answer in one word.");
}

#[tokio::test]
async fn after_an_error_the_runner_sends_the_same_request_without_running_tools_twice() {
    let api = MockHttpClient::new();
    api.push_message(BetaMessage::mock([call(
        "toolu_1",
        "weather",
        json!({ "city": "Lima" }),
    )]))
    .push_api_error(400, ErrorType::InvalidRequest, "Bad")
    .push_message(BetaMessage::mock("Sunny."));
    let count = Arc::new(AtomicUsize::new(0));

    let mut runner = runner(&api, &count);
    assert!(runner.try_next().await.is_ok());
    assert!(runner.try_next().await.is_err());
    let reply = runner.try_next().await.ok().flatten();

    assert_eq!(reply.map(|reply| reply.text()).as_deref(), Some("Sunny."));
    assert_eq!(count.load(Ordering::SeqCst), 1);
    let requests = api.requests();
    assert_eq!(requests[1].json(), requests[2].json());
    assert!(runner.try_next().await.ok().flatten().is_none());
}

#[tokio::test]
async fn a_reply_whose_tools_are_cancelled_does_not_count() {
    let api = MockHttpClient::new();
    for _ in 0..2 {
        api.push_message(BetaMessage::mock([call("toolu_1", "slow", json!({}))]));
    }
    let started = Arc::new(Notify::new());
    let calls = Arc::new(AtomicUsize::new(0));
    let (tool_started, tool_calls) = (Arc::clone(&started), Arc::clone(&calls));
    let schema = BetaToolInputSchema::from_raw(json!({ "type": "object" }));
    // The first call never ends, and the next ones answer at once.
    let slow = BetaRunnableTool::new(BetaTool::new("slow", schema), move |_call: BetaToolCall| {
        let first = tool_calls.fetch_add(1, Ordering::SeqCst) == 0;
        let started = Arc::clone(&tool_started);
        async move {
            if first {
                started.notify_one();
                std::future::pending::<()>().await;
            }
            Ok("Done.")
        }
    });
    let question = BetaMessageParam::user("Go.");
    let params = MessageCreateParams::new(Model::ClaudeOpus5_5, [question], 1024);
    let mut runner = (api.client().beta().messages().tool_runner(params))
        .add_tool(slow)
        .max_iterations(1);

    tokio::select! {
        biased;
        () = started.notified() => {}
        reply = runner.try_next() => panic!("the tool did not start: {reply:?}"),
    }
    let reply = runner.try_next().await.ok().flatten();

    assert!(reply.is_some());
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let requests = api.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].json(), requests[1].json());
    assert!(runner.try_next().await.ok().flatten().is_none());
}
