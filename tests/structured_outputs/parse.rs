// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

//! `messages().parse()`.

use std::time::Duration;

use anthropic::{
    CallError, Client,
    error::RefusalError,
    transport::{http, mock::MockHttpClient},
    types::{
        beta::messages::{BetaJsonOutputFormat, BetaOutputConfig},
        messages::{EffortLevel, JsonOutputFormat, MessageParam, OutputConfig, ParsedMessage},
    },
};

use super::*;

/// Returns a client whose next request is answered with `reply`.
fn client(reply: &Value) -> (Client, MockHttpClient) {
    let mock = MockHttpClient::new();
    let response = http::Response::builder()
        .header("request-id", "req_1")
        .header("anthropic-workspace-id", "wrkspc_1");
    mock.push_response(response.body(reply.to_string()).unwrap());
    (mock.client(), mock)
}

fn order() -> Value {
    reply("msg_1", "end_turn", [text_block(ORDER)])
}

fn format() -> Value {
    json!(JsonOutputFormat::for_type::<Order>())
}

#[tokio::test]
async fn parse_sends_the_schema_and_parses_the_reply() {
    let (client, mock) = client(&order());
    let parsed = client
        .messages()
        .parse::<Order>(params())
        .timeout(Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(parsed.parsed_output.unwrap(), tea());
    assert_eq!(parsed.message.id, "msg_1");
    assert_eq!(parsed.message.request_id(), Some("req_1"));
    assert_eq!(parsed.message.request_workspace_id(), Some("wrkspc_1"));
    let request = mock.last_request();
    assert_eq!(request.options.timeout, Some(Duration::from_secs(5)));
    assert_eq!(request.uri.path(), "/v1/messages");
    assert_eq!(
        request.json()["output_config"],
        json!({ "format": format() })
    );
    assert_eq!(request.header("x-stainless-helper"), Some("messages.parse"));
}

#[tokio::test]
async fn beta_parse_sends_no_beta_header() {
    let (client, mock) = client(&order());
    let parsed = client
        .beta()
        .messages()
        .parse::<Order>(beta_params())
        .await
        .unwrap();
    assert_eq!(parsed.parsed_output.unwrap(), tea());
    let request = mock.last_request();
    assert_eq!(
        request.json()["output_config"],
        json!({ "format": format() })
    );
    assert_eq!(request.header("anthropic-beta"), None);
    assert_eq!(
        request.header("x-stainless-helper"),
        Some("beta.messages.parse")
    );
}

#[tokio::test]
async fn parse_sends_what_create_sends_with_the_format() {
    let mock = MockHttpClient::new();
    for _ in 0..4 {
        mock.push_json(200, order());
    }
    let stable = mock.client().messages();
    let params = params().workspace_id("wrkspc_1");
    stable.parse::<Order>(&params).await.unwrap();
    let config = OutputConfig::new().format(JsonOutputFormat::for_type::<Order>());
    stable.create(params.output_config(config)).await.unwrap();
    let beta = mock.client().beta().messages();
    let params = beta_params().workspace_id("wrkspc_1").add_beta("a-beta");
    beta.parse::<Order>(&params).await.unwrap();
    let config = BetaOutputConfig::new().format(BetaJsonOutputFormat::for_type::<Order>());
    beta.create(params.output_config(config)).await.unwrap();

    for pair in mock.requests().chunks_mut(2) {
        let [parsed, created] = pair else {
            unreachable!()
        };
        parsed.headers.remove("x-stainless-helper");
        assert_eq!(parsed.uri, created.uri);
        assert_eq!(parsed.headers, created.headers);
        assert_eq!(parsed.options.timeout, created.options.timeout);
        assert_eq!(parsed.options.max_retries, created.options.max_retries);
        assert_eq!(parsed.json(), created.json());
    }
}

#[tokio::test]
async fn parse_adds_the_format_to_the_output_config() {
    let (client, mock) = client(&order());
    let params = params().output_config(OutputConfig::new().effort(EffortLevel::Low));
    client.messages().parse::<Order>(params).await.unwrap();
    assert_eq!(
        mock.last_request().json()["output_config"],
        json!({ "effort": "low", "format": format() })
    );
    let body = String::from_utf8(mock.last_request().body.to_vec()).unwrap();
    assert_eq!(body.matches("output_config").count(), 1);
}

#[tokio::test]
async fn parse_sends_a_custom_format_unchanged() {
    let custom = json!({ "type": "object", "title": "Mine" });
    let (client, mock) = client(&order());
    let config = OutputConfig::new().format(JsonOutputFormat::new(custom.clone()));
    let params = params().output_config(config);
    let parsed = client.messages().parse::<Order>(params).await.unwrap();
    assert_eq!(parsed.parsed_output.unwrap(), tea());
    let format = &mock.last_request().json()["output_config"]["format"];
    assert_eq!(format["schema"], custom);

    let (client, mock) = self::client(&order());
    let params = beta_params().extra_field("output_config", json!({ "format": format }));
    let messages = client.beta().messages();
    messages.parse::<Order>(params).await.unwrap();
    assert_eq!(
        mock.last_request().json()["output_config"]["format"],
        *format
    );
}

#[tokio::test]
async fn parse_sends_the_deprecated_output_format_unchanged() {
    let custom = json!({ "type": "object", "title": "Mine" });
    let (client, mock) = client(&order());
    let format = json!({ "type": "json_schema", "schema": custom });
    let params = beta_params().extra_field("output_format", format);
    let messages = client.beta().messages();
    messages.parse::<Order>(params).await.unwrap();
    let sent = mock.last_request().json();
    assert_eq!(sent["output_format"]["schema"], custom);
    assert_eq!(sent.get("output_config"), None);
}

#[tokio::test]
async fn parse_replaces_an_output_config_only_if_it_is_null() {
    for (given, sent) in [
        (json!("mine"), json!("mine")),
        (Value::Null, json!({ "format": format() })),
    ] {
        let (client, mock) = client(&order());
        let params = params().extra_field("output_config", given);
        client.messages().parse::<Order>(params).await.unwrap();
        assert_eq!(mock.last_request().json()["output_config"], sent);
    }
}

#[tokio::test]
async fn a_reply_without_an_output_is_returned_whole() {
    let (client, _) = client(&reply("msg_1", "refusal", [text_block("I won't.")]));
    let parsed = client.messages().parse::<Order>(params()).await.unwrap();
    assert!(matches!(parsed.parsed_output, Err(OutputError::Refusal(_))));
    assert_eq!(parsed.message.text(), "I won't.");
    assert_eq!(parsed.message.request_id(), Some("req_1"));
}

#[tokio::test]
async fn the_error_for_a_missing_output_has_the_request_id() {
    async fn stable(client: &Client) -> anthropic::Result<Order> {
        let reply = client.messages().parse::<Order>(params()).await?;
        Ok(reply.parsed_output?)
    }
    async fn beta(client: &Client) -> anthropic::Result<Order> {
        let reply = client
            .beta()
            .messages()
            .parse::<Order>(beta_params())
            .await?;
        Ok(reply.parsed_output?)
    }

    for (stop_reason, is_refusal) in [
        ("refusal", true),
        ("max_tokens", false),
        ("end_turn", false),
    ] {
        let reply = reply("msg_1", stop_reason, []);
        for error in [
            stable(&client(&reply).0).await.unwrap_err(),
            beta(&client(&reply).0).await.unwrap_err(),
        ] {
            assert_eq!(matches!(error, Error::Refusal(_)), is_refusal, "{error:?}");
            assert_eq!(error.request_id(), Some("req_1"));
            assert!(
                error.to_string().ends_with("(request_id: req_1)"),
                "{error}"
            );
            let wrapped = <Error>::from(CallError::other(error));
            assert_eq!(wrapped.is::<RefusalError>(), is_refusal);
            assert_eq!(wrapped.request_id(), Some("req_1"));
        }
    }
}

#[tokio::test]
async fn the_incomplete_output_error_has_the_request_id() {
    let mut reply = reply("msg_1", "end_turn", [text_block("{")]);
    reply["stop_reason"] = Value::Null;
    for beta in [false, true] {
        let (client, _) = client(&reply);
        let error: Error = if beta {
            let parsed = client
                .beta()
                .messages()
                .parse::<Order>(beta_params())
                .await
                .unwrap();
            parsed.parsed_output.unwrap_err().into()
        } else {
            let parsed = client.messages().parse::<Order>(params()).await.unwrap();
            parsed.parsed_output.unwrap_err().into()
        };
        assert!(matches!(error, Error::Other(_)), "{error:?}");
        assert_eq!(error.request_id(), Some("req_1"));
        assert!(
            error.to_string().ends_with("(request_id: req_1)"),
            "{error}"
        );
    }
}

#[tokio::test]
async fn an_output_that_does_not_parse_is_the_same_error_everywhere() {
    let mock = MockHttpClient::new();
    for _ in 0..3 {
        let reply = json!(Message::mock("Sunny."));
        let response = http::Response::builder().header("request-id", "req_1");
        mock.push_response(response.body(reply.to_string()).unwrap());
    }
    let stable = mock.client().messages();
    let beta = mock.client().beta().messages();
    let message = stable.create(params()).await.unwrap();

    let parsed = stable.parse::<Order>(params()).await.unwrap();
    let beta = beta.parse::<Order>(beta_params()).await.unwrap();

    for error in [
        mismatch(message.parse_output::<Order>()),
        mismatch(parsed.parsed_output),
        mismatch(beta.parsed_output),
    ] {
        assert_eq!(error.raw_text(), "Sunny.");
        assert_eq!(<Error>::from(error).request_id(), Some("req_1"));
    }
}

#[test]
fn a_parsed_message_converts_from_a_message_and_into_a_turn() {
    let message = message("end_turn", [text_block(ORDER)]);
    let parsed = ParsedMessage::<Order>::from(message.clone());
    assert_eq!(parsed.message, message);
    assert_eq!(*parsed.parsed_output.as_ref().unwrap(), tea());
    assert_eq!(MessageParam::from(parsed), MessageParam::from(message));
}
