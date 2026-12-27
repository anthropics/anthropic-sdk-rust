// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

//! `beta_max_resumes` and `beta_resume_if`

use std::sync::{Arc, Mutex};

use anthropic::{
    Client, Error, ErrorType,
    transport::{TransportError, mock::MockHttpClient},
    types::beta::messages::{BetaMessage, BetaMessageParam, BetaStopReason},
};
use futures_util::{FutureExt, TryStreamExt};
use serde_json::{Value, json};

use crate::{
    common::mocked::{DropFlag, headers, mocked, sent},
    messages::support::*,
    support::response,
};

const BETA: &str = "resumption-2026-10-08";

fn client() -> (Client, MockHttpClient) {
    mocked(Client::builder().api_key("test-key").beta_max_resumes(2))
}

#[tokio::test]
async fn a_turn_is_resumed_until_it_ends() {
    let unknown = json!({ "type": "future_block", "n": u64::MAX });
    let mut first = paused("max_tokens", "a", [unknown.clone()]);
    first["container"] = json!({ "id": "c_1", "expires_at": "2026-01-01T00:00:00Z" });
    for is_raw in [false, true] {
        let (client, api) = client();
        api.push_json(200, first.clone())
            .push_api_error(529, ErrorType::Overloaded, "Overloaded")
            .push_json(200, paused("pause_turn", "b", []))
            .push_json(200, message());
        let params = beta_params().add_message(BetaMessageParam::assistant("So"));
        let call = client.beta().messages().create(params);
        let message = match is_raw {
            true => call.raw().await.unwrap().parse().await.unwrap(),
            false => call.await.unwrap(),
        };

        assert_eq!(json!(message.content), json!([unknown, text_block("Hi!")]));
        assert_eq!(message.container.unwrap().id, "c_1");
        assert_eq!(message.usage.output_tokens, 6);
        assert_eq!(message.usage.iterations.unwrap().len(), 3);
        let with = |token| json!({ "type": "enabled", "token": token });
        let resumptions = [
            json!({ "type": "enabled" }),
            with("a"),
            with("a"),
            with("b"),
        ];
        assert_eq!(sent(&api, "resumption"), resumptions.map(Some));
        assert_eq!(headers(&api, "anthropic-beta"), vec![Some(BETA.into()); 4]);
        let helper = headers(&api, "x-stainless-helper");
        assert_eq!(helper, vec![Some("auto-resume-middleware".into()); 4]);
        let last = api.last_request().json();
        assert_eq!(
            last["messages"][1]["content"],
            json!([text_block("So"), unknown])
        );
        assert_eq!(last["container"], "c_1");
    }
}

#[tokio::test]
async fn a_stream_continues_the_block_that_was_cut_off() {
    let ping = json!({ "type": "ping" });
    let running = message_delta(json!({ "stop_reason": null, "stop_sequence": null }));
    let mut replayed = text(0, "Hel");
    replayed["replayed"] = true.into();
    let fallback = fallback(MODEL, "claude-sonnet-5");
    for (blocks, shown, output_tokens) in [
        (
            vec![
                block(0, text_block("")),
                replayed,
                ping.clone(),
                text(0, "lo"),
                stop_block(0),
            ],
            vec![ping, text(1, "lo"), stop_block(1)],
            24,
        ),
        (
            vec![block(0, fallback.clone()), stop_block(0)],
            vec![cut_block(1), block(1, fallback), stop_block(1)],
            12,
        ),
        (vec![running.clone()], vec![running, cut_block(1)], 24),
    ] {
        let (client, api) = client();
        let second = [vec![start()], blocks, vec![end("end_turn"), stop()]].concat();
        api.push_response(event_stream(then_reset(frames(&paused_events()))))
            .push_response(event_stream(frames(&second)));
        let call = client.beta().messages().create_stream(beta_params());
        let mut stream = call.raw().await.unwrap().into_events();
        let mut events: Vec<Value> = Vec::new();
        while let Some(event) = stream.try_next().await.unwrap() {
            events.push(event.data().parse().unwrap());
        }

        assert_eq!(events.pop(), Some(stop()));
        assert_eq!(
            events.pop().unwrap()["usage"]["output_tokens"],
            output_tokens
        );
        assert_eq!(events, [&paused_events()[..5], &shown].concat());
    }
}

#[tokio::test]
async fn a_stream_keeps_a_resume_that_arrives_whole_in_message_start() {
    let mut code = tool_use("srvtoolu_1", "code_execution", json!({}));
    code["type"] = "server_tool_use".into();
    let first: BetaMessage = read(&paused("pause_turn", "a", [code.clone()]));
    let weather = tool_use("toolu_1", "weather", json!({ "city": "Paris" }));
    let mut second = reply("msg_2", "tool_use", [weather.clone()]);
    second["container"] = json!({ "id": "c_1", "expires_at": "2026-01-01T00:00:00Z" });
    second["usage"]["output_tokens"] = 12.into();
    let start = frame(&json!({ "type": "message_start", "message": second }));
    for rest in [vec![stop()], vec![end("tool_use"), stop()]] {
        let (client, api) = client();
        api.push_message_stream(&first)
            .push_response(event_stream(start.clone() + &frames(&rest)));
        let call = client.beta().messages().create_stream(beta_params());
        let stream = call.accumulate().await.unwrap();
        let message = stream.final_message().await.unwrap();

        assert_eq!(json!(message.content), json!([code, weather]));
        assert_eq!(message.stop_reason, Some(BetaStopReason::ToolUse));
        assert_eq!(message.container.unwrap().id, "c_1");
        assert_eq!(message.usage.output_tokens, 14);
    }
}

#[tokio::test]
async fn a_response_without_message_stop_is_a_retryable_error() {
    for resumes in 0..2 {
        let (client, api) = client();
        for _ in 0..resumes {
            api.push_response(event_stream(frames(&paused_events())));
        }
        api.push_response(response(200, &[("request-id", "req_2")], frame(&start())));
        let call = client.beta().messages().create_stream(beta_params());
        let stream = call.accumulate().await.unwrap();
        let error = stream.final_message().await.unwrap_err();

        assert!(error.is_retryable(), "{error}");
        assert!(error.to_string().contains("api.anthropic.com"), "{error}");
        assert_eq!(error.request_id(), Some("req_2"));
    }
}

#[tokio::test]
async fn an_event_without_a_name_is_skipped() {
    let (client, api) = client();
    let unnamed = format!("data: {}\n\n", text(0, "!"));
    let body = frames(&hello()[..3]) + &unnamed + &frames(&hello()[3..]);
    api.push_response(event_stream(body));
    let call = client.beta().messages().create_stream(beta_params());
    let message = call.accumulate().await.unwrap().final_message().await;
    assert_eq!(message.unwrap().text(), "Hello world");
}

#[tokio::test]
async fn blocks_keep_their_bytes_unless_the_turn_resumes() {
    let (client, api) = client();
    let blocks = r#"event: content_block_start
data: {"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}

event: content_block_delta
data: {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "\u0048i"}}

event: content_block_stop
data: {"type": "content_block_stop", "index": 0}

"#;
    let body = frames(&hello()[..1]) + blocks + &frames(&hello()[5..]);
    api.push_response(event_stream(body));

    let call = client.beta().messages().create_stream(beta_params());
    let mut stream = call.raw().await.unwrap().into_events();
    let mut received = String::new();
    while let Some(event) = stream.try_next().await.unwrap() {
        received += str::from_utf8(event.as_bytes()).unwrap();
    }

    assert!(received.contains(blocks), "{received}");
}

#[tokio::test]
async fn the_maximum_is_checked_before_the_predicate() {
    for (max_resumes, allows, expected, requests) in [
        (0, true, vec![], 1),
        (3, false, vec![(2, 0)], 1),
        (3, true, vec![(2, 0), (4, 1), (6, 2)], 4),
    ] {
        let (client, api) = client();
        for _ in 0..requests {
            api.push_json(200, paused("max_tokens", "a", []));
        }
        let asked = Arc::new(Mutex::new(Vec::new()));
        let record = Arc::clone(&asked);
        let call = client.beta().messages().create(beta_params());
        let call = call
            .beta_max_resumes(max_resumes)
            .beta_resume_if(move |turn| {
                let taken = turn.resumes_taken[&BetaStopReason::MaxTokens];
                record
                    .lock()
                    .unwrap()
                    .push((turn.message.usage.output_tokens, taken));
                allows
            });

        assert_eq!(
            call.await.unwrap().stop_reason,
            Some(BetaStopReason::MaxTokens)
        );
        assert_eq!(*asked.lock().unwrap(), expected);
        assert_eq!(api.requests().len(), requests);
    }
}

#[tokio::test]
async fn some_requests_do_not_get_resumption() {
    let server_call = json!([{ "role": "assistant", "content": [{ "type": "server_tool_use" }] }]);
    let (client, api) = client();
    for (field, value, beta) in [
        ("resumption", json!({ "type": "disabled" }), Some(BETA)),
        ("messages", server_call, Some(BETA)),
        ("thread", json!({ "type": "create" }), None),
    ] {
        api.push_json(200, message());
        let params = beta_params().extra_field(field, value);
        client.beta().messages().create(&params).await.unwrap();
        assert_eq!(api.last_request().json(), json!(params), "{field}");
        assert_eq!(api.last_request().header("anthropic-beta"), beta, "{field}");
    }
    api.push_json(200, message());
    client.messages().create(params()).await.unwrap();
    assert_eq!(api.last_request().json(), json!(params()));
}

#[tokio::test]
async fn a_failed_resume_names_its_request_and_final_message_repeats_it() {
    let error = api_error("overloaded_error", "Overloaded");
    let id = [("request-id", "req_2")];
    for (response, request_id) in [
        (Ok(response(529, &id, error.clone())), Some("req_2")),
        (Ok(response(200, &id, frame(&error))), Some("req_2")),
        (Ok(response(200, &id, frame(&start()))), Some("req_2")),
        (Err(TransportError::io("reset")), None),
    ] {
        let (client, api) = client();
        api.push_response(event_stream(frames(&paused_events())))
            .push_handler(|_, _| async { response });
        let call = client.beta().messages().create_stream(beta_params());
        let mut stream = call.max_retries(0).accumulate().await.unwrap();
        let error = Error::from((&mut stream).try_collect::<Vec<_>>().await.unwrap_err());
        assert_eq!(error.request_id(), request_id, "{error}");

        let again = Error::from(stream.final_message().await.unwrap_err());
        assert_eq!(again.status(), error.status(), "{again}");
        assert_eq!(again.is_retryable(), error.is_retryable(), "{again}");
    }
}

#[cfg(feature = "rt-tokio")]
#[tokio::test(start_paused = true)]
async fn total_timeout_covers_the_turn_and_timeout_each_request() {
    use anthropic::CallError;
    use tokio::time::{Duration, Instant};

    let api = MockHttpClient::new();
    for _ in 0..3 {
        api.push_handler(|_, _| async {
            tokio::time::sleep(Duration::from_secs(4)).await;
            Ok(response(200, &[], paused("max_tokens", "a", [])))
        });
    }
    let client = Client::builder().api_key("test-key").http_client(api);
    let client = client.build().unwrap();
    let call = client.beta().messages().create(beta_params());
    let call = call
        .timeout(Duration::from_secs(5))
        .total_timeout(Duration::from_secs(10));
    let started = Instant::now();
    let result = call.beta_resume_if(|_| true).await;
    assert!(matches!(result, Err(CallError::Timeout(_))), "{result:?}");
    assert_eq!(started.elapsed(), Duration::from_secs(10));
}

#[tokio::test]
async fn dropping_a_stream_cancels_its_resume() {
    let (client, api) = client();
    let dropped = DropFlag::default();
    let guard = dropped.guard();
    api.push_response(event_stream(frames(&paused_events())))
        .push_handler(|_, _| async move {
            let _guard = guard;
            std::future::pending().await
        });
    let call = client.beta().messages().create_stream(beta_params());
    let mut stream = call.timeout(None).await.unwrap();
    while let Some(Ok(Some(_))) = stream.try_next().now_or_never() {}
    assert!(!dropped.is_set());
    drop(stream);
    assert!(dropped.is_set());
}
