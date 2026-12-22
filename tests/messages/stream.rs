// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

//! `create_stream(…).accumulate()`

use anthropic::{
    StreamError,
    streaming::{AccumulateError, MessageEvent, MessageStream},
    transport::{Body, Bytes, http, mock::MockHttpClient},
};
use futures_util::StreamExt;
use serde_json::json;

use crate::messages::support::*;

async fn stream(body: impl Into<Body>) -> MessageStream {
    let mock = MockHttpClient::new();
    mock.push_response(event_stream(body));
    let call = mock.client().messages().create_stream(params());
    call.accumulate().await.unwrap()
}

#[tokio::test]
async fn the_request_names_the_helper() {
    let mock = MockHttpClient::new();
    for _ in 0..2 {
        mock.push_response(event_stream(frames(&hello())));
    }
    let client = mock.client();
    let stable = client.messages().create_stream(params()).accumulate();
    let stable = stable.header("x-team", "search").await.unwrap();
    assert_eq!(stable.final_message().await.unwrap().text(), "Hello world");
    let beta = client.beta().messages().create_stream(beta_params());
    let beta = beta.header("x-team", "search").accumulate().await.unwrap();
    assert_eq!(beta.final_message().await.unwrap().text(), "Hello world");

    for (request, resource) in mock.requests().iter().zip(["messages", "beta.messages"]) {
        assert_eq!(request.header("x-stainless-helper-method"), Some("stream"));
        assert_eq!(request.header("x-stainless-stream-helper"), Some(resource));
        assert_eq!(request.header("x-team"), Some("search"));
        assert_eq!(request.json()["stream"], true);
    }
}

#[tokio::test]
async fn a_stream_yields_its_events_and_builds_the_message() {
    let mut stream = stream(frames(&mixed())).await;
    assert_eq!(stream.request_id(), Some("req_1"));
    assert!(stream.message_so_far().is_none());
    let mut text = String::new();
    for event in mixed() {
        let received = stream.try_next().await.unwrap().unwrap();
        assert_eq!(json!(received), event);
        text.extend(received.text_delta());
        assert_eq!(stream.message_so_far().unwrap().text(), text);
    }
    assert!(stream.try_next().await.unwrap().is_none());

    // The future is `Send`.
    let message = tokio::spawn(stream.final_message()).await.unwrap().unwrap();
    assert_eq!(message.text(), "It is green");
    assert_eq!(message.request_id(), Some("req_1"));
}

#[tokio::test]
async fn the_message_so_far_has_the_ids_of_the_response() {
    /// Reads to the end, where the stream breaks off, and checks the ids after each event.
    async fn check<E: MessageEvent>(
        mut stream: MessageStream<E>,
        ids: fn(&E::Message) -> [Option<&str>; 2],
    ) {
        let expected = [Some("req_1"), Some("wrkspc_1")];
        let mut events = 0;
        while let Ok(event) = stream.try_next().await {
            let event = event.expect("the stream breaks off");
            let message = stream.message_so_far().unwrap();
            assert_eq!(ids(message), expected, "after {event:?}");
            events += 1;
        }
        assert_eq!(events, 6);
        assert_eq!(ids(stream.message_so_far().unwrap()), expected);
    }

    let mock = MockHttpClient::new();
    for _ in 0..2 {
        // The last event that arrives is the `message_delta`.
        let mut response = event_stream(then_reset(frames(&hello()[..6])));
        let workspace = http::HeaderValue::from_static("wrkspc_1");
        (response.headers_mut()).insert("anthropic-workspace-id", workspace);
        mock.push_response(response);
    }
    let client = mock.client();
    let stable = client.messages().create_stream(params()).accumulate();
    check(stable.await.unwrap(), |message| {
        [message.request_id(), message.request_workspace_id()]
    })
    .await;
    let beta = client.beta().messages().create_stream(beta_params());
    check(beta.accumulate().await.unwrap(), |message| {
        [message.request_id(), message.request_workspace_id()]
    })
    .await;
}

#[tokio::test]
async fn the_first_error_ends_the_stream() {
    type Ending = (fn(String) -> Body, fn(&StreamError) -> bool);
    let endings: [Ending; 5] = [
        (
            |events| {
                (events + &frame(&api_error("overloaded_error", "No")) + &frame(&stop())).into()
            },
            |error| matches!(error, StreamError::Event(error) if error.message() == Some("No")),
        ),
        (
            |events| (events + "event: content_block_delta\ndata: {\n\n" + &frame(&stop())).into(),
            |error| matches!(error, StreamError::Decode(_)),
        ),
        (
            then_reset,
            |error| matches!(error, StreamError::Connection(error) if error.is_incomplete_body()),
        ),
        (
            Body::from,
            |error| matches!(error, StreamError::Connection(error) if error.is_incomplete_body()),
        ),
        // The mock does not wait, so the read times out at once.
        (then_stall, |error| matches!(error, StreamError::Timeout(_))),
    ];
    for (ending, is_expected) in endings {
        let body = || ending(frames(&hello()[..3]));
        let error = stream(body()).await.final_message().await.unwrap_err();
        assert!(is_expected(&error), "{error:?}");

        let mut read = stream(body()).await;
        let mut items: Vec<_> = read.by_ref().collect().await;
        let error = items.pop().unwrap().unwrap_err();
        assert!(is_expected(&error), "{error:?}");
        assert_eq!(items.len(), 3);
        assert_eq!(read.message_so_far().unwrap().text(), "Hello");
        let again = read.final_message().await.unwrap_err();
        assert!(is_expected(&again), "{again:?}");
        assert_eq!(again.request_id(), Some("req_1"));
    }
}

#[tokio::test]
async fn final_message_repeats_an_api_error_from_the_body() {
    let mock = MockHttpClient::new();
    mock.push_json(400, api_error("invalid_request_error", "No"));
    let error = mock.client().messages().create(params()).await.unwrap_err();
    let chunks = futures_util::stream::iter([Err::<Bytes, _>(error)]);

    let mut read = stream(Body::from_stream(chunks)).await;
    let error = read.try_next().await.unwrap_err();
    let again = read.final_message().await.unwrap_err();
    assert!(matches!(again, StreamError::Other(_)), "{again:?}");
    assert_eq!(again.to_string(), error.to_string());
    assert!(!again.is_retryable());
}

#[tokio::test]
async fn an_error_after_the_last_event_is_not_hidden() {
    let late = || frames(&hello()) + &frame(&api_error("overloaded_error", "No"));
    stream(late()).await.final_message().await.unwrap_err();

    let mut read = stream(late()).await;
    let errors = read
        .by_ref()
        .filter(|item| std::future::ready(item.is_err()));
    assert_eq!(errors.count().await, 1);
    assert_eq!(read.message_so_far().unwrap().text(), "Hello world");
    read.final_message().await.unwrap_err();
}

#[tokio::test]
async fn a_fallback_block_names_the_model_that_continues() {
    let events = [
        start(),
        block(0, json!({ "type": "text", "text": "" })),
        text(0, "I won't."),
        stop_block(0),
        block(1, fallback("claude-opus-5-5", "claude-sonnet-5")),
        stop_block(1),
        block(2, json!({ "type": "text", "text": "" })),
        text(2, "Here."),
        stop_block(2),
        end("end_turn"),
        stop(),
    ];
    let mock = MockHttpClient::new();
    for _ in 0..2 {
        mock.push_response(event_stream(frames(&events)));
    }
    let client = mock.client();
    let stable = client.messages().create_stream(params()).accumulate();
    let beta = client.beta().messages().create_stream(beta_params());
    let mut stable = stable.await.unwrap();
    let mut beta = beta.accumulate().await.unwrap();

    // The `fallback` block is the last event that arrived.
    for _ in 0..5 {
        stable.try_next().await.unwrap().expect("an event");
        beta.try_next().await.unwrap().expect("an event");
    }
    let continuing = "claude-sonnet-5";
    assert_eq!(stable.message_so_far().unwrap().model.as_str(), continuing);
    assert_eq!(beta.message_so_far().unwrap().model.as_str(), continuing);
    assert_eq!(
        stable.final_message().await.unwrap().model.as_str(),
        continuing
    );
    assert_eq!(
        beta.final_message().await.unwrap().model.as_str(),
        continuing
    );
}

#[tokio::test]
async fn a_message_with_a_missing_block_is_an_error() {
    let mut events = hello();
    events.remove(1);
    let error = stream(frames(&events)).await.final_message().await;
    let error = error.unwrap_err();
    let error = error.downcast_ref::<AccumulateError>();
    assert_eq!(error, Some(&AccumulateError::OutOfOrder));
}
