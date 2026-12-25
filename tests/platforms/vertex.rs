// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

//! Vertex AI.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

use anthropic::{
    CallError, Client, ConfigError, ErrorType,
    credentials::{AccessToken, Credentials, TokenRequest},
    error::RequestError,
    middleware,
    platforms::{vertex, vertex::Auth},
    transport::{Body, BoxError, TransportError},
    types::messages::{Message, MessageCountTokensParams, MessageParam},
};
use serde_json::{Value, json};

use crate::{
    common::platforms::*,
    platforms::every_platform::{Case, SECRET},
};

pub const MODEL: &str = "claude-sonnet-4-5@20250929";
pub const MODELS: &str = "/v1/projects/my-project/locations/us-east5/publishers/anthropic/models";

/// Returns a builder without credentials.
fn settings() -> vertex::ClientBuilder {
    vertex::ClientBuilder::from_env()
        .region("us-east5")
        .project("my-project")
}

pub fn builder() -> vertex::ClientBuilder {
    settings().auth(Auth::AccessToken("google-token".into()))
}

pub fn case() -> Case {
    let builder = || settings().auth(Auth::AccessToken(SECRET.into()));
    Case {
        builder: any(builder()),
        header: "authorization",
        credential: "Bearer cloud-secret",
        shown: format!(
            "{:?} {:?} {:?}",
            Auth::AccessToken(SECRET.into()),
            builder(),
            mocked(builder()).0
        ),
        without_auth: any(settings().auth(Auth::None)),
        with_provider: Some(|provider| any(settings().auth(Auth::TokenProvider(provider)))),
        host: "us-east5-aiplatform.googleapis.com",
        span: ("vertex", "gcp.vertex_ai"),
    }
}

#[test]
fn the_region_decides_the_host() {
    for (region, base_url) in [
        ("us-east5", "https://us-east5-aiplatform.googleapis.com"),
        (
            "europe-west1",
            "https://europe-west1-aiplatform.googleapis.com",
        ),
        ("global", "https://aiplatform.googleapis.com"),
        ("us", "https://aiplatform.us.rep.googleapis.com"),
        ("eu", "https://aiplatform.eu.rep.googleapis.com"),
    ] {
        let (client, _) = build(builder().region(region));
        assert_eq!(client.base_url(), base_url);
    }
}

#[tokio::test]
async fn a_message_goes_to_raw_predict() {
    let request = sent(builder(), hello(MODEL)).await;

    assert_eq!(request.method, "POST");
    assert_eq!(
        request.uri.to_string(),
        format!("https://us-east5-aiplatform.googleapis.com{MODELS}/{MODEL}:rawPredict")
    );
    assert_eq!(request.header("authorization"), Some("Bearer google-token"));
    assert_eq!(request.header("x-api-key"), None);
    assert_eq!(request.header("anthropic-version"), None);
    let first_party = sent(Client::builder().api_key("key"), hello(MODEL)).await;
    assert_eq!(
        request.json(),
        json!({
            "anthropic_version": first_party.header("anthropic-version"),
            "max_tokens": 1024,
            "messages": [{ "role": "user", "content": "Hello" }],
        })
    );
}

#[tokio::test]
async fn no_header_is_added_but_the_token() {
    let request = sent(builder(), hello(MODEL)).await;
    let first_party = sent(Client::builder().api_key("key"), hello(MODEL)).await;

    for name in request.headers.keys() {
        assert!(first_party.headers.contains_key(name), "{name}");
    }
    let version = env!("CARGO_PKG_VERSION");
    assert_eq!(
        request.header("user-agent"),
        Some(format!("AnthropicVertex/Rust {version}").as_str())
    );
}

#[tokio::test]
async fn a_stream_goes_to_stream_raw_predict() {
    let (client, mock) = build(builder());
    mock.push_message_stream(Message::mock("Hello"));

    let mut events = client.messages().create_stream(hello(MODEL)).await.unwrap();
    let mut text = String::new();
    while let Some(event) = events.try_next().await.unwrap() {
        text.extend(event.text_delta());
    }

    assert_eq!(text, "Hello");
    let request = mock.last_request();
    assert_eq!(
        request.uri.path(),
        format!("{MODELS}/{MODEL}:streamRawPredict")
    );
    assert_eq!(request.json()["stream"], true);
    assert_eq!(request.json().get("model"), None);
}

#[tokio::test]
async fn counting_tokens_keeps_the_model_in_the_body() {
    let (client, mock) = build(builder());
    mock.push_json(200, r#"{"input_tokens":3}"#);

    let params = MessageCountTokensParams::builder()
        .messages([MessageParam::user("Hello")])
        .model(MODEL)
        .build();
    let count = client.messages().count_tokens(params).await.unwrap();

    assert_eq!(count.input_tokens, 3);
    let request = mock.last_request();
    assert_eq!(
        request.uri.path(),
        format!("{MODELS}/count-tokens:rawPredict")
    );
    assert_eq!(request.json()["model"], MODEL);
    assert!(request.json()["anthropic_version"].is_string());
}

#[tokio::test]
async fn betas_stay_in_one_header() {
    let (client, mock) = build(builder());
    mock.push_json(200, MESSAGE);

    let params = beta_hello(MODEL).betas(["one", "two"]);
    client.beta().messages().create(params).await.unwrap();

    let request = mock.last_request();
    assert_eq!(request.uri.path(), format!("{MODELS}/{MODEL}:rawPredict"));
    assert_eq!(request.uri.query(), None);
    let betas: Vec<_> = request.headers.get_all("anthropic-beta").iter().collect();
    assert_eq!(betas, ["one,two"]);
    assert_eq!(request.json().get("anthropic_beta"), None);

    mock.push_json(200, MESSAGE);
    let params = beta_hello(MODEL).betas(["one"]);
    client.beta().messages().create(params).await.unwrap();
    let request = mock.last_request();
    assert_eq!(request.header("anthropic-beta"), Some("one"));
    assert!(!request.headers["anthropic-beta"].is_sensitive());
}

#[tokio::test]
async fn separate_beta_headers_are_merged() {
    let second = middleware::from_fn(|mut request: middleware::Request, next: middleware::Next| {
        let beta = http::HeaderValue::from_static("one,two");
        request.headers_mut().append("anthropic-beta", beta);
        next.run(request)
    });

    let builder = builder().default_header("anthropic-beta", "one");
    let request = sent(builder.middleware(second), hello(MODEL)).await;

    let betas: Vec<_> = request.headers.get_all("anthropic-beta").iter().collect();
    assert_eq!(betas, ["one,two"]);
}

#[tokio::test]
async fn the_beta_marker_of_a_custom_request_is_dropped() {
    let (client, mock) = build(builder());
    for path in ["/v1/messages", "/v1/messages/count_tokens"] {
        mock.push_json(200, "{}");

        let call = client.post::<Value>(format!("{path}?beta=true&bet%61=true&kept=1"));
        call.json_body(&json!({ "model": MODEL })).await.unwrap();

        assert_eq!(mock.last_request().uri.query(), Some("kept=1"), "{path}");
    }
}

#[tokio::test]
async fn a_streamed_message_body_is_rewritten_too() {
    let (client, mock) = build(builder());
    for (path, model) in [
        ("/v1/messages", "m:rawPredict"),
        ("/v1/messages/count_tokens", "count-tokens:rawPredict"),
    ] {
        mock.push_json(200, "{}");
        let chunks = [r#"{"model""#, r#":"m"}"#].map(std::io::Result::Ok);
        let body = Body::from_stream(futures_util::stream::iter(chunks));

        let call = client.post::<Value>(path);
        call.body("application/json", body).await.unwrap();

        let request = mock.last_request();
        assert_eq!(request.uri.path(), format!("{MODELS}/{model}"));
        assert_eq!(request.json()["anthropic_version"], Client::API_VERSION);
    }
}

#[tokio::test]
async fn a_long_request_to_an_opus_4_model_requires_streaming() {
    let streaming_required = |error: &CallError| {
        matches!(
            error,
            CallError::Request(RequestError::StreamingRequired { .. })
        )
    };
    for model in ["claude-opus-4@20250514", "claude-opus-4-1@20250805"] {
        let (client, mock) = build(builder());
        mock.push_json(200, MESSAGE).push_json(200, MESSAGE);

        client
            .messages()
            .create(hello(model).max_tokens(8192))
            .await
            .unwrap();
        let beta = beta_hello(model).max_tokens(8192);
        client.beta().messages().create(beta).await.unwrap();
        let error = client
            .messages()
            .create(hello(model).max_tokens(8193))
            .await
            .unwrap_err();
        assert!(streaming_required(&error), "{model}: {error:?}");
        let beta = beta_hello(model).max_tokens(8193);
        let error = client.beta().messages().create(beta).await.unwrap_err();
        assert!(streaming_required(&error), "{model}: {error:?}");

        let sent: Vec<_> = mock
            .requests()
            .iter()
            .map(|request| request.json()["max_tokens"].clone())
            .collect();
        assert_eq!(sent, [8192, 8192], "{model}");
    }
}

#[tokio::test]
async fn a_body_without_an_object_is_refused_only_if_the_model_is_needed() {
    let (client, mock) = build(builder());
    let call = client.post::<Value>("/v1/messages").json_body(&[1]);
    assert_says(&call.await.unwrap_err(), &["JSON object", "model"]);
    assert!(mock.requests().is_empty());

    mock.push_json(200, "{}");
    let path = "/v1/messages/count_tokens";
    client.post::<Value>(path).json_body(&[1]).await.unwrap();
    assert_eq!(mock.last_request().json(), json!([1]));
}

#[tokio::test]
async fn the_callers_api_version_wins() {
    let by_header = builder().default_header("anthropic-version", "2030-01-01");
    let request = sent(by_header, hello(MODEL)).await;
    assert_eq!(request.json()["anthropic_version"], "2030-01-01");
    assert_eq!(request.header("anthropic-version"), None);

    let without = builder().remove_default_header("anthropic-version");
    let request = sent(without, hello(MODEL)).await;
    assert_eq!(request.json().get("anthropic_version"), None);

    let in_body = hello(MODEL).extra_field("anthropic_version", "vertex-2030-01-01");
    let request = sent(builder(), in_body).await;
    assert_eq!(request.json()["anthropic_version"], "vertex-2030-01-01");
}

#[tokio::test]
async fn a_base_url_keeps_its_path_and_the_region_stays_in_the_route() {
    let request = sent(
        builder().base_url("https://proxy.test/google/v1/"),
        hello(MODEL),
    )
    .await;

    assert_eq!(
        request.uri.to_string(),
        format!("https://proxy.test/google{MODELS}/{MODEL}:rawPredict")
    );
}

#[tokio::test]
async fn the_model_stays_one_path_segment() {
    for (model, segment) in [
        ("../../x", "..%2F..%2Fx"),
        ("a;b", "a%3Bb"),
        ("a b?c#d", "a%20b%3Fc%23d"),
        ("%2e%2e", "%252e%252e"),
        ("..", ".."),
        ("publisher:model", "publisher:model"),
    ] {
        let request = sent(builder(), hello(model)).await;
        assert_eq!(
            request.uri.path(),
            format!("{MODELS}/{segment}:rawPredict"),
            "{model}"
        );
    }
}

#[tokio::test]
async fn a_model_that_would_change_the_route_is_refused() {
    for model in ["", ";x", ".;x", "..;x"] {
        let (client, mock) = build(builder());
        let error = client.messages().create(hello(model)).await.unwrap_err();
        assert!(
            matches!(
                error,
                CallError::Request(RequestError::InvalidPathParam { .. })
            ),
            "{error:?}"
        );
        assert_says(&error, &["model"]);
        assert!(mock.requests().is_empty());
    }
}

#[tokio::test]
async fn project_and_region_are_one_path_segment_each() {
    let vertex = builder().project("a/b;c").region("d?e;f");
    let builder = vertex.base_url("https://proxy.test");
    let request = sent(builder, hello("m;n")).await;

    assert_eq!(
        request.uri.path(),
        "/projects/a%2Fb;c/locations/d%3Fe;f/publishers/anthropic/models/m%3Bn:rawPredict"
    );
}

#[test]
fn a_project_or_region_that_would_change_the_route_is_refused() {
    for value in ["", ".", "..", ";x", "..;x"] {
        let proxied = || builder().base_url("https://proxy.test");
        let why = if value.starts_with('.') {
            "dot segment"
        } else {
            "non-empty"
        };
        for (name, builder) in [
            ("region", proxied().region(value)),
            ("project", proxied().project(value)),
        ] {
            let error = build_error(builder);
            assert!(
                matches!(error, ConfigError::InvalidSetting { .. }),
                "{error:?}"
            );
            assert_says(&error, &[name, why]);
        }
    }
}

#[test]
fn a_region_that_would_change_the_host_is_refused() {
    for region in ["evil.test/", "evil.test#", "a.b", "user@evil.test/x"] {
        let error = build_error(builder().region(region));
        assert!(
            matches!(error, ConfigError::InvalidSetting { .. }),
            "{error:?}"
        );
        assert_says(&error, &["region"]);
    }
}

#[tokio::test]
async fn unsupported_methods_are_refused() {
    let (provider, asked) = counting_provider();
    let (client, mock) = build(settings().auth(Auth::token_provider(provider)));

    let batch = client.messages().batches().retrieve("b").await;
    assert_says(
        &batch.unwrap_err(),
        &["Vertex AI", "/v1/messages/batches/b"],
    );
    let batch = client.beta().messages().batches().retrieve("b").await;
    assert_says(
        &batch.unwrap_err(),
        &["Vertex AI", "/v1/messages/batches/b"],
    );
    let profile = client.user_profiles().retrieve("p").await;
    assert_says(&profile.unwrap_err(), &["Vertex AI", "user_profile_id"]);
    let error = client.models().retrieve("m").await.unwrap_err();
    assert!(
        matches!(error, CallError::Request(RequestError::Unsupported { .. })),
        "{error:?}"
    );

    assert!(mock.requests().is_empty());
    assert_eq!(asked.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn other_paths_are_sent_as_written() {
    let (client, mock) = build(builder());
    mock.push_json(200, "{}").push_json(200, "{}");

    let path = "/v1/projects/my-project/locations/us-east5/endpoints/1:rawPredict";
    let raw = &b"\x89PNG not JSON"[..];
    let call = client.post::<Value>(path).body("image/png", raw);
    call.await.unwrap();
    let request = mock.last_request();
    assert_eq!(request.uri.path(), path);
    assert_eq!(request.body, raw);
    assert_eq!(request.header("authorization"), Some("Bearer google-token"));

    let body = json!({ "model": "m" });
    let call = client.post::<Value>(path).json_body(&body);
    call.await.unwrap();
    assert_eq!(mock.last_request().json(), body);

    let (client, mock) = build(builder().base_url("https://gateway.test"));
    mock.push_json(200, "{}");
    client.get::<Value>("/v1/models").await.unwrap();
}

#[tokio::test]
async fn middleware_sees_the_anthropic_request_without_the_token() {
    let seen = Arc::new(Mutex::new(None));
    let slot = Arc::clone(&seen);
    let watch = middleware::from_fn(
        move |request: middleware::Request, next: middleware::Next| {
            let body: Value = serde_json::from_slice(request.body().as_bytes().unwrap()).unwrap();
            let headers = request.headers().clone();
            *slot.lock().unwrap() = Some((request.uri().path().to_owned(), headers, body));
            next.run(request)
        },
    );

    let request = sent(builder().middleware(watch), hello(MODEL)).await;

    let (path, headers, body) = seen.lock().unwrap().take().unwrap();
    assert_eq!(path, "/v1/messages");
    assert_eq!(body["model"], MODEL);
    assert!(headers.contains_key("anthropic-version"));
    assert!(!headers.contains_key("authorization"));
    assert_eq!(request.uri.path(), format!("{MODELS}/{MODEL}:rawPredict"));
}

#[tokio::test]
async fn a_callers_api_key_does_not_stop_the_rewrite() {
    let (client, mock) = build(builder());
    mock.push_json(200, MESSAGE);

    let create = client.messages().create(hello(MODEL));
    create.header("x-api-key", "caller-key").await.unwrap();

    let request = mock.last_request();
    assert_eq!(request.uri.path(), format!("{MODELS}/{MODEL}:rawPredict"));
    assert_eq!(request.header("authorization"), Some("Bearer google-token"));
}

#[tokio::test]
async fn a_request_that_middleware_moved_off_the_api_is_left_alone() {
    let moved = move_to("https://proxy.test/custom", None);

    let request = sent(builder().middleware(moved), hello(MODEL)).await;

    assert_eq!(request.uri, "https://proxy.test/custom");
    assert_eq!(request.json()["model"], MODEL);
}

#[tokio::test]
async fn the_provider_is_asked_for_every_attempt() {
    let (provider, _) = counting_provider();
    let (client, mock) = build(settings().auth(Auth::token_provider(provider)));
    mock.push_api_error(529, ErrorType::Overloaded, "Overloaded")
        .push_error(TransportError::connect("refused"))
        .push_json(200, MESSAGE);

    client.messages().create(hello(MODEL)).await.unwrap();

    let requests = mock.requests();
    let tokens: Vec<_> = requests
        .iter()
        .map(|request| request.header("authorization").unwrap())
        .collect();
    assert_eq!(
        tokens,
        ["Bearer token-1", "Bearer token-2", "Bearer token-3"]
    );
    assert_eq!(requests[0].uri, requests[2].uri);
    assert_eq!(requests[0].body, requests[2].body);
}

#[tokio::test]
async fn a_provider_is_retried_if_its_error_is_retryable() {
    let asks_the_api = OverloadedOnce::default();
    let (client, mock) = build(settings().auth(Auth::token_provider(asks_the_api)));
    mock.push_json(200, MESSAGE);

    client.messages().create(hello(MODEL)).await.unwrap();

    let failing = || async { Err::<String, _>(std::io::Error::other("not signed in")) };
    let (client, mock) = build(settings().auth(Auth::token_provider(failing)));
    let error = client.messages().create(hello(MODEL)).await.unwrap_err();
    assert!(!error.is_retryable());
    assert!(error.is::<std::io::Error>(), "{error:?}");
    assert!(mock.requests().is_empty());
}

/// Fails once, as a call of this crate does when the API is overloaded.
#[derive(Default)]
struct OverloadedOnce {
    asked: AtomicUsize,
}

impl Credentials for OverloadedOnce {
    async fn token(&self, _request: TokenRequest) -> Result<AccessToken, BoxError> {
        if self.asked.fetch_add(1, Ordering::SeqCst) == 0 {
            let (client, mock) = build(Client::builder().api_key("key").max_retries(0));
            mock.push_api_error(529, ErrorType::Overloaded, "Overloaded");
            client.get::<Value>("/token").await?;
        }
        Ok(AccessToken::new("recovered"))
    }
}

#[tokio::test]
async fn a_handed_out_credential_can_be_invalidated() {
    let (provider, asked) = counting_provider();
    let (client, _) = build(settings().auth(Auth::token_provider(provider)));

    assert!(client.authorization().await.unwrap().invalidate());
    client.authorization().await.unwrap();

    assert_eq!(asked.load(Ordering::SeqCst), 2);
    let (fixed, _) = build(builder());
    assert!(!fixed.authorization().await.unwrap().invalidate());
}

#[tokio::test]
async fn a_request_that_middleware_sent_to_anthropic_gets_no_google_token() {
    let to_anthropic = move_to("https://api.anthropic.com/v1/messages", Some("own-key"));

    let request = sent(builder().middleware(to_anthropic), hello(MODEL)).await;

    assert_eq!(request.uri, "https://api.anthropic.com/v1/messages");
    assert_eq!(request.header("authorization"), None);
    assert_eq!(request.json()["model"], MODEL);
    assert!(request.header("anthropic-version").is_some());
}

#[tokio::test]
async fn a_copy_keeps_the_settings_and_can_change_them() {
    let (client, _) = mocked(builder());

    let copy = sent(client.to_builder().max_retries(0), hello(MODEL)).await;
    assert_eq!(copy.uri.path(), format!("{MODELS}/{MODEL}:rawPredict"));

    let (moved, mock) = mocked(client.to_builder().region("eu"));
    mock.push_json(200, MESSAGE);
    moved.messages().create(hello(MODEL)).await.unwrap();
    let request = mock.last_request();
    assert_eq!(request.uri.host(), Some("aiplatform.eu.rep.googleapis.com"));
    assert!(request.uri.path().contains("/locations/eu/"));
    assert_eq!(request.header("authorization"), Some("Bearer google-token"));
    assert!(request.uri.path().contains("/projects/my-project/"));
    assert_eq!(moved.region(), "eu");
}

#[tokio::test]
async fn a_credential_set_on_a_copy_replaces_any_other() {
    let provider = counting_provider().0;
    let (client, _) = mocked(settings().auth(Auth::token_provider(provider)));

    let request = sent(
        client.to_builder().auth(Auth::AccessToken("new".into())),
        hello(MODEL),
    )
    .await;

    assert_eq!(request.header("authorization"), Some("Bearer new"));
}

#[tokio::test]
async fn a_credential_header_gives_way_to_a_credential_set_on_a_copy() {
    let with_header = settings()
        .auth(Auth::None)
        .default_header("authorization", "Bearer header");
    let (client, _) = mocked(with_header);
    for (auth, bearer) in [
        (Auth::AccessToken("new".into()), "Bearer new"),
        (Auth::None, "Bearer header"),
    ] {
        let request = sent(client.to_builder().auth(auth), hello(MODEL)).await;
        assert_eq!(request.header("authorization"), Some(bearer));
    }
}

#[tokio::test]
async fn a_base_url_set_on_a_copy_gets_no_version() {
    let (client, _) = mocked(builder().base_url("https://proxy.test/v1"));

    let copy = client.to_builder().base_url("https://proxy.test");
    let request = sent(copy, hello(MODEL)).await;

    assert!(request.uri.path().starts_with("/projects/"));
}

#[tokio::test]
async fn a_copy_of_a_proxied_client_keeps_its_base_url_and_version() {
    for (base_url, path) in [
        ("https://proxy.test/v1", "/v1/projects"),
        ("https://proxy.test/v1/", "/v1/projects"),
        ("https://Proxy.test:443/v1", "/v1/projects"),
        ("https://proxy.test", "/projects"),
    ] {
        let (client, _) = mocked(builder().base_url(base_url));
        assert_eq!(client.base_url(), "https://proxy.test");
        let (copy, _) = mocked(client.to_builder());

        let request = sent(copy.to_builder(), hello(MODEL)).await;

        assert!(request.uri.path().starts_with(path), "{}", request.uri);
    }
}

#[tokio::test]
async fn a_copy_keeps_the_v1_of_a_proxys_own_path() {
    let (client, _) = mocked(builder().base_url("https://proxy.test/v1/v1"));

    let request = sent(client.to_builder(), hello(MODEL)).await;

    assert_eq!(
        request.uri.path(),
        format!("/v1{MODELS}/{MODEL}:rawPredict")
    );
}

#[tokio::test]
async fn the_version_is_stripped_from_a_base_url_with_a_query() {
    let builder = builder().base_url("https://gateway.test/v1?tenant=a");
    let (client, mock) = build(builder);
    mock.push_json(200, MESSAGE);

    client.messages().create(hello(MODEL)).await.unwrap();

    assert_eq!(client.base_url(), "https://gateway.test");
    let uri = mock.last_request().uri.to_string();
    assert!(
        uri.starts_with("https://gateway.test/v1/projects/my-project/"),
        "{uri}"
    );
    assert!(uri.ends_with("?tenant=a"), "{uri}");
}

#[test]
fn a_blank_token_fails_the_build() {
    let vertex = vertex::Client::builder().region("us").project("p");
    let blank = vertex.auth(Auth::AccessToken(" ".into()));
    let error = build_error(blank);
    assert!(
        matches!(error, ConfigError::InvalidSetting { .. }),
        "{error:?}"
    );
    assert_says(&error, &["`auth`", "blank"]);
}

#[test]
fn a_missing_setting_is_named() {
    let vertex = vertex::Client::builder;
    let token = Auth::AccessToken("token".into());
    for (builder, says) in [
        (
            vertex().project("p").auth(token.clone()),
            ["region", "CLOUD_ML_REGION"],
        ),
        (
            vertex().region("us").auth(token),
            ["project", "ANTHROPIC_VERTEX_PROJECT_ID"],
        ),
        (
            vertex().region("us").project("p"),
            ["credentials", "`auth`"],
        ),
        #[cfg(not(any(feature = "google-cloud", feature = "vertex")))]
        (
            vertex::ClientBuilder::from_env().region("us").project("p"),
            ["`auth`", "Cargo feature `vertex`"],
        ),
    ] {
        let error = build_error(builder);
        assert!(
            matches!(error, ConfigError::MissingSetting { .. }),
            "{error:?}"
        );
        assert_says(&error, &says);
    }
}
