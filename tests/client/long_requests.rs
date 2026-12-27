// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

//! Requests that could take longer than the default timeout.

use std::time::Duration;

use anthropic::{
    Client, Error,
    error::RequestError,
    types::{
        beta::messages as beta,
        messages::{MessageCreateParams, MessageParam},
    },
};
use serde_json::json;

use crate::{
    client::{builder, client, sent},
    common::{messages::MODEL, mocked::mocked},
};

fn with_max_tokens(model: &str, max_tokens: i64) -> MessageCreateParams {
    MessageCreateParams::builder()
        .model(model)
        .messages([MessageParam::user("Hi")])
        .max_tokens(max_tokens)
        .build()
}

#[track_caller]
fn assert_streaming_required<T>(result: Result<T, impl Into<anthropic::Error>>, row: &str) {
    let result: anthropic::Result<T> = result.map_err(Into::into);
    let Err(Error::Request(error)) = result else {
        panic!("{row}: sent");
    };
    assert!(
        matches!(error, RequestError::StreamingRequired { .. }),
        "{row}"
    );
    let sentence = "streaming is required for operations that may take longer than 10 minutes";
    assert!(error.to_string().starts_with(sentence), "{error}");
}

#[tokio::test]
async fn a_request_over_the_limit_of_its_model_requires_streaming() {
    let (client, mock) = client();
    for (model, limit) in [
        ("claude-opus-5-5", 21_333),
        ("anthropic.claude-opus-4-1-20250805-v1:0", 8192),
    ] {
        let create = |max_tokens| client.messages().create(with_max_tokens(model, max_tokens));
        let beta_create = |max_tokens| {
            let params = beta::MessageCreateParams::builder()
                .model(model)
                .messages([])
                .max_tokens(max_tokens)
                .build();
            client.beta().messages().create(params)
        };
        sent(&mock, create(limit)).await;
        sent(&mock, beta_create(limit)).await;
        assert_streaming_required(create(limit + 1).await, model);
        assert_streaming_required(beta_create(limit + 1).await, model);
    }
}

#[tokio::test]
async fn only_a_timeout_allows_a_long_request_without_streaming() {
    let minute = Duration::from_secs(60);
    let long = |client: &Client| client.messages().create(with_max_tokens(MODEL, 128_000));
    let (untimed, mock) = client();
    for (row, call) in [
        ("default", long(&untimed)),
        ("header", long(&untimed).header("x-team", "batch")),
        ("max_retries", long(&untimed).max_retries(0)),
        ("read_timeout", long(&untimed).read_timeout(minute)),
        ("total_timeout", long(&untimed).total_timeout(minute * 11)),
    ] {
        assert_streaming_required(call.await, row);
    }
    sent(&mock, long(&untimed).timeout(minute)).await;
    sent(&mock, long(&untimed).total_timeout(minute)).await;

    let (unlimited, _) = mocked(builder().total_timeout(None));
    assert_streaming_required(long(&unlimited).await, "total_timeout(None)");

    let (timed, mock) = mocked(builder().timeout(Client::DEFAULT_TIMEOUT));
    for client in [timed.to_builder().build().unwrap(), timed] {
        sent(&mock, long(&client)).await;
    }
}

#[tokio::test]
async fn a_long_request_whose_body_asks_for_a_stream_is_sent() {
    let (client, mock) = client();
    let long = |stream| {
        let params = with_max_tokens(MODEL, 128_000).extra_field("stream", stream);
        client.messages().create(params)
    };
    assert_streaming_required(long(false).raw().await, "stream: false");
    assert_eq!(sent(&mock, long(true)).await.json()["stream"], true);
}

#[tokio::test]
async fn a_long_request_is_sent_as_a_stream() {
    let (client, mock) = client();
    let params = with_max_tokens(MODEL, 128_000);
    sent(&mock, client.messages().create_stream(params)).await;
}

#[tokio::test]
async fn only_the_top_level_max_tokens_counts() {
    let (client, mock) = client();
    let history = "Hi, \"max_tokens\":128000,\"max_tokens\":128000".repeat(100);
    let nested = json!({ "a": 1, "max_tokens": 128_000 });
    for (text, nested) in [
        ("Hi", json!({ "max_tokens": 128_000 })),
        ("Hi", nested.clone()),
        (&*history, nested),
    ] {
        let with_nested = |max_tokens| {
            let mut params = with_max_tokens(MODEL, max_tokens);
            params.messages.push(MessageParam::user(text));
            client
                .messages()
                .create(params.extra_field("nested", nested.clone()))
        };
        sent(&mock, with_nested(1)).await;
        assert_streaming_required(with_nested(128_000).await, text);
    }
}

#[tokio::test]
async fn max_tokens_is_found_after_long_messages() {
    let (client, mock) = client();
    let create = |max_tokens| {
        let mut params = with_max_tokens(MODEL, max_tokens);
        params
            .messages
            .push(MessageParam::user("Hi, ".repeat(10_000)));
        client.messages().create(params)
    };
    sent(&mock, create(21_333)).await;
    assert_streaming_required(create(21_334).await, MODEL);
}
