// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

//! Logins of profiles, and how they are refreshed.

use futures_util::{FutureExt as _, future::join_all};

use super::*;
use crate::{
    ErrorType,
    credentials::OAuthErrorCode,
    error::{ApiErrorKind, ErrorCode},
    transport::{HttpClient as _, TransportError, client_fn, sleep_fn},
};

/// A login whose profile has a base URL and a workspace.
fn staging() -> Store {
    let store = Store::new();
    store.login(3600).write(
        "configs/default.json",
        json!({
            "authentication": { "type": "user_oauth", "client_id": "client" },
            "base_url": "https://staging.test/api/",
            "workspace_id": "wrkspc_1",
        }),
    );
    store
}

#[tokio::test]
async fn a_profile_brings_its_base_url_and_workspace() {
    let store = staging();
    let mock = MockHttpClient::new();
    let client = store.client(&mock);
    assert_eq!(client.base_url(), "https://staging.test/api");
    answer(&mock);
    ask(&client).await.expect("an answer");
    let request = mock.last_request();
    assert_eq!(
        sent(&request),
        ("/api/v1/models".to_owned(), Some("stored".to_owned()))
    );
    assert_eq!(request.header("anthropic-workspace-id"), Some("wrkspc_1"));
}

#[tokio::test]
async fn another_credential_drops_the_base_url_and_workspace_of_a_profile() {
    let store = staging();
    let mock = MockHttpClient::new();
    let client = store.client(&mock);
    let copy = build(client.to_builder().api_key("key"), &mock);
    answer(&mock);
    ask(&copy).await.expect("an answer");
    let request = mock.last_request();
    assert_eq!(request.header("anthropic-workspace-id"), None);
    assert_eq!(request.uri.host(), Some("api.anthropic.com"));
}

#[tokio::test]
async fn a_login_is_not_sent_over_plain_http() {
    let store = Store::new();
    let mock = MockHttpClient::new();
    store.login(3600);
    answer(&mock);
    let client = store.client(&mock);
    ask(&client).await.expect("an answer");
    let env = store.env(&[("ANTHROPIC_BASE_URL", "http://gateway.test")]);
    let error = resolve_named(&env, "default", None)
        .err()
        .expect("not https");
    assert!(error.to_string().contains("must use https"), "{error}");
    let other = Store::new();
    other.workload(json!({ "base_url": "https://profile.test" }));
    let workload = build(named(&other.env(&[])), &mock);
    for builder in [
        client.to_builder().base_url("http://gateway.test"),
        workload.to_builder().base_url("http://gateway.test"),
    ] {
        let error = ask(&build(builder, &mock)).await.expect_err("not https");
        let shown = sign_in_error(&error).to_string();
        for why in [
            "cannot send credentials to http://gateway.test",
            "it is the client's base URL",
        ] {
            assert!(shown.contains(why), "{shown}");
        }
    }
    assert_eq!(mock.requests().len(), 1);
}

#[tokio::test]
async fn a_login_names_its_workspace_unless_the_client_does() {
    let store = Store::new();
    let mock = MockHttpClient::new();
    let env = store
        .login(3600)
        .env(&[("ANTHROPIC_WORKSPACE_ID", "wrkspc_env")]);
    let client = build(named(&env), &mock);
    let copy = build(client.to_builder(), &mock);
    let header = "anthropic-workspace-id";
    let own = build(named(&env).default_header(header, "wrkspc_own"), &mock);
    for (client, workspace) in [
        (client, "wrkspc_env"),
        (copy, "wrkspc_env"),
        (own, "wrkspc_own"),
    ] {
        answer(&mock);
        ask(&client).await.expect("an answer");
        assert_eq!(mock.last_request().header(header), Some(workspace));
    }
}

#[tokio::test]
async fn the_error_for_a_rejected_token_reaches_the_caller() {
    let without_refresh_token = Store::new();
    without_refresh_token.login(3600).write(
        "credentials/default.json",
        json!({ "access_token": "stored" }),
    );
    for store in [external_login(3600), without_refresh_token] {
        let mock = MockHttpClient::new();
        let client = store.client(&mock);
        let rejection = json!({
            "type": "error",
            "error": {
                "type": "authentication_error",
                "message": "the token was revoked",
                "details": { "error_code": "example_code" },
            },
            "request_id": "req_1",
        });
        // The request is sent again once, because another program may have replaced the token.
        for _ in 0..2 {
            mock.push_json(401, rejection.to_string());
        }
        let error = ask(&client).await.expect_err("rejected");
        let CallError::Api(error) = error else {
            panic!("not the API's error: {error:?}");
        };
        assert_eq!(error.kind(), ApiErrorKind::Authentication);
        assert_eq!(error.error_type(), Some(&ErrorType::Authentication));
        assert_eq!(error.message(), Some("the token was revoked"));
        assert_eq!(
            error.error_code().map(ErrorCode::as_str),
            Some("example_code")
        );
        assert_eq!(error.request_id(), Some("req_1"));
        assert_eq!(mock.requests().len(), 2);
    }
}

#[tokio::test]
async fn older_and_hand_written_credentials_files_are_read() {
    let store = external_login(0);
    let mock = MockHttpClient::new();
    for stored in [
        json!({ "access_token": "stored", "type": "access_token" }),
        json!({ "access_token": "stored", "expires_at": in_seconds(3600).to_string() }),
    ] {
        store.write("credentials/default.json", stored);
        answer(&mock);
        ask(&store.client(&mock)).await.expect("an answer");
    }
    let stored = json!({ "access_token": "stored", "expires_at": "2099-01-01T00:00:00Z" });
    store.write("credentials/default.json", stored);
    let error = ask(&store.client(&mock)).await.expect_err("no Unix time");
    let why = "its expires_at is not a Unix time in seconds";
    assert!(error.to_string().contains(why), "{error}");
    let file = store.path("credentials/default.json");
    let cause = sign_in_error(&error);
    assert!(matches!(cause, SignInError::CredentialsFile { path, .. } if *path == file));
}

/// A login that another program refreshes, because its profile has no client ID.
fn external_login(expires_in: i64) -> Store {
    let store = Store::new();
    store.login(expires_in).write(
        "configs/default.json",
        json!({ "authentication": { "type": "user_oauth" } }),
    );
    store
}

#[tokio::test]
async fn an_external_token_is_used_until_it_expires_and_then_read_again() {
    let store = external_login(20);
    let mock = MockHttpClient::new();
    let client = store.client(&mock);
    answer(&mock);
    ask(&client).await.expect("good until it expires");
    assert_eq!(last_token(&mock).as_deref(), Some("stored"));

    store.tokens("another", "unused", 20);
    answer(&mock);
    ask(&client).await.expect("an answer");
    assert_eq!(last_token(&mock).as_deref(), Some("another"));

    // The token that is kept has not expired, but it is about to.
    store.tokens("another", "unused", -1);
    let error = ask(&client).await.expect_err("expired");
    let why = "the access token has expired";
    assert!(error.to_string().contains(why), "{error}");
    assert_eq!(mock.requests().len(), 2);
}

#[cfg(unix)]
#[tokio::test]
async fn a_credentials_file_that_others_can_access_is_refused() {
    let store = Store::new();
    store.login(3600);
    let client = store.client(&MockHttpClient::new());
    for mode in [0o640, 0o604, 0o620, 0o602] {
        set_mode(&store.path("credentials/default.json"), mode);
        let error = ask(&client).await.expect_err("open to others");
        let why = format!("(mode {mode:04o}); run `chmod 600 ");
        assert!(error.to_string().contains(&why), "{error}");
    }
}

fn error_code(error: &SignInError) -> Option<&str> {
    match error {
        SignInError::ErrorResponse { code, .. } => code.as_ref().map(OAuthErrorCode::as_str),
        _ => None,
    }
}

#[tokio::test]
async fn a_base_url_in_code_is_for_requests_but_not_for_the_refresh() {
    let store = staging();
    store.tokens("stored", "refresh-1", 0);
    let mock = MockHttpClient::new();
    issue(&mock, "renewed");
    answer(&mock);
    let builder = named(&store.env(&[]))
        .base_url("https://set.test")
        .default_header("x-gateway", "secret");
    ask(&build(builder, &mock)).await.expect("an answer");
    let requests = mock.requests();
    let [refresh, request] = &requests[..] else {
        panic!("{requests:?}");
    };
    assert_eq!(
        refresh.uri.to_string(),
        "https://staging.test/api/v1/oauth/token"
    );
    assert_eq!(refresh.header("x-gateway"), None);
    assert_eq!(request.uri.to_string(), "https://set.test/v1/models");
}

#[tokio::test]
async fn a_copy_with_another_profile_has_nothing_of_the_first() {
    let store = Store::new();
    let mock = MockHttpClient::new();
    let env = store.env(&[]);
    store.login(0).write(
        "configs/staging.json",
        json!({ "authentication": { "type": "user_oauth" }, "base_url": "https://staging.test" }),
    );
    let staging = build(profile(Client::builder(), &env, "staging"), &mock);
    assert_eq!(staging.base_url(), "https://staging.test");
    issue(&mock, "renewed");
    answer(&mock);
    let copy = build(profile(staging.to_builder(), &env, "default"), &mock);
    ask(&copy).await.expect("an answer");
    for request in mock.requests() {
        assert_eq!(request.uri.host(), Some("api.anthropic.com"));
    }
}

#[tokio::test]
async fn an_expired_login_is_refreshed_and_saved() {
    let store = Store::new();
    let mock = MockHttpClient::new();
    store.login(20);
    issue(&mock, "renewed");
    answer(&mock);
    answer(&mock);
    let client = store.client(&mock);
    ask(&client).await.expect("an answer");
    ask(&client).await.expect("an answer");
    let requests = mock.requests();
    let [refresh, first, second] = &requests[..] else {
        panic!("one refresh, two requests: {requests:?}");
    };
    assert_eq!(
        refresh.json(),
        json!({
            "grant_type": "refresh_token",
            "refresh_token": "refresh-1",
            "client_id": "client",
        })
    );
    assert_eq!(refresh.header("anthropic-beta"), Some("oauth-2025-04-20"));
    assert_eq!(sent(first).1.as_deref(), Some("renewed"));
    assert_eq!(sent(second).1.as_deref(), Some("renewed"));
    let saved = store.credentials();
    assert_eq!(saved["access_token"], "renewed");
    assert_eq!(saved["refresh_token"], "refresh-of-renewed");
    assert_eq!(saved["account_email"], "someone@example.test");
    assert_eq!(saved["scope"], "org:admin");
    let expiry = saved["expires_at"].as_i64().expect("a number");
    assert!(
        (in_seconds(3590)..=in_seconds(3600)).contains(&expiry),
        "{saved}"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let file = fs::metadata(store.path("credentials/default.json")).expect("a file");
        assert_eq!(file.permissions().mode() & 0o777, 0o600);
    }
    let files = credentials_files(&store);
    assert_eq!(files, expected_files(true), "no temporary file is left");
}

#[tokio::test]
async fn a_login_that_the_api_rejects_is_refreshed() {
    let store = Store::new();
    let mock = MockHttpClient::new();
    store.login(3600);
    mock.push_json(401, "{}");
    issue(&mock, "renewed");
    answer(&mock);
    ask(&store.client(&mock)).await.expect("an answer");
    assert_eq!(last_token(&mock).as_deref(), Some("renewed"));
}

#[tokio::test]
async fn a_rejected_login_that_another_program_refreshed_is_read_from_the_file() {
    let store = Store::new();
    let mock = MockHttpClient::new();
    store.login(3600);
    let client = store.client(&mock);
    answer(&mock);
    ask(&client).await.expect("an answer");

    store.tokens("by another program", "refresh-2", 3600);
    mock.push_json(401, "{}");
    answer(&mock);
    ask(&client).await.expect("an answer");
    assert_eq!(last_token(&mock).as_deref(), Some("by another program"));
    assert_eq!(mock.requests().len(), 3);
}

#[tokio::test]
async fn a_rejected_refresh_names_the_file_and_advises_a_login() {
    let store = Store::new();
    let mock = MockHttpClient::new();
    store.login(0);
    mock.push_json(400, r#"{"error":"invalid_grant"}"#);
    let error = ask(&store.client(&mock)).await.expect_err("logged out");
    assert_eq!(error_code(sign_in_error(&error)), Some("invalid_grant"));
    let file = store.path("credentials/default.json");
    let expected = format!(
        "{}: the token endpoint of https://api.anthropic.com responded with 400 Bad Request, invalid_grant; run `ant auth login`, with `--profile <name>` if this is not the active profile",
        file.display()
    );
    assert!(error.to_string().ends_with(&expected), "{error}");
}

#[tokio::test]
async fn an_invalid_refresh_token_is_sent_once() {
    for (status, body, sent) in [(400, r#"{"error":"invalid_grant"}"#, 1), (403, "{}", 2)] {
        let store = Store::new();
        let mock = MockHttpClient::new();
        store.login(0);
        let client = store.client(&mock);
        for _ in 0..sent {
            mock.push_json(status, body);
        }
        for _ in 0..2 {
            let error = ask(&client).await.expect_err("logged out");
            assert!(error.to_string().contains("`ant auth login`"), "{error}");
        }
        assert_eq!(mock.requests().len(), sent);

        store.tokens("expired", "refresh-of-a-new-login", 0);
        issue(&mock, "renewed");
        answer(&mock);
        ask(&client).await.expect("the new login is used");
    }
}

#[tokio::test]
async fn a_refresh_that_may_have_been_applied_is_not_retried() {
    let store = Store::new();
    let mock = MockHttpClient::new();
    store.login(0);
    mock.push_json(500, "{}");
    let error = ask(&store.client(&mock)).await.expect_err("no token");
    let status = sign_in_error(&error).error_status();
    assert_eq!(status, Some(http::StatusCode::INTERNAL_SERVER_ERROR));
    assert_eq!(mock.requests().len(), 1);
}

#[tokio::test]
async fn a_refresh_that_did_not_connect_is_retried() {
    let store = Store::new();
    let mock = MockHttpClient::new();
    store.login(0);
    mock.push_error(TransportError::connect("nobody there"));
    issue(&mock, "renewed");
    answer(&mock);
    ask(&store.client(&mock)).await.expect("an answer");
    assert_eq!(last_token(&mock).as_deref(), Some("renewed"));
}

/// Answers a refresh when the executor polls it again.
fn issue_late(mock: &MockHttpClient) {
    mock.push_handler(|_request, _options| async {
        tokio::task::yield_now().await;
        let issued =
            r#"{"access_token": "renewed", "refresh_token": "refresh-2", "expires_in": 3600}"#;
        Ok(http::Response::new(issued.into()))
    });
}

/// A client whose timeouts never pass.
fn patient(builder: ClientBuilder, mock: &MockHttpClient) -> Client {
    let sleep = sleep_fn(|_| std::future::pending());
    builder
        .http_client(mock.clone())
        .async_sleep(sleep)
        .build()
        .expect("a client")
}

#[tokio::test]
async fn concurrent_requests_share_one_refresh() {
    let store = Store::new();
    let mock = MockHttpClient::new();
    store.login(0);
    issue_late(&mock);
    for _ in 0..20 {
        answer(&mock);
    }
    let client = patient(named(&store.env(&[])), &mock);
    let copy = patient(client.to_builder().max_retries(0), &mock);
    let asked = (0..20).map(|n| ask(if n % 2 == 0 { &client } else { &copy }));
    for answer in join_all(asked).await {
        answer.expect("an answer");
    }
    assert_eq!(mock.requests().len(), 21);
}

#[tokio::test]
async fn a_dropped_request_leaves_its_refresh_to_the_next() {
    let store = Store::new();
    let mock = MockHttpClient::new();
    store.login(0);
    issue_late(&mock);
    answer(&mock);
    let client = patient(named(&store.env(&[])), &mock);
    {
        let mut gone = std::pin::pin!(ask(&client));
        assert!(gone.as_mut().now_or_never().is_none());
    }
    assert_eq!(store.credentials()["refresh_token"], "refresh-1");
    ask(&client).await.expect("an answer");
    assert_eq!(mock.requests().len(), 2);
    assert_eq!(store.credentials()["refresh_token"], "refresh-2");
}

#[tokio::test]
async fn a_refresh_token_that_another_program_used_meanwhile_is_not_sent_again() {
    let store = Arc::new(Store::new());
    let mock = MockHttpClient::new();
    store.login(0);
    let other = Arc::clone(&store);
    mock.push_handler(move |_request, _options| {
        other.tokens("theirs", "refresh-2", 3600);
        let busy = http::Response::builder().status(429).body("{}".into());
        async { Ok(busy.expect("a response")) }
    });
    answer(&mock);
    ask(&store.client(&mock)).await.expect("an answer");
    assert_eq!(last_token(&mock).as_deref(), Some("theirs"));
    let grants = mock.requests().into_iter();
    let grants = grants.filter(|request| !request.body.is_empty());
    assert_eq!(grants.count(), 1);
}

#[tokio::test]
async fn a_refresh_token_is_checked_when_the_body_is_read() {
    let store = Arc::new(Store::new());
    let mock = MockHttpClient::new();
    store.login(0);
    answer(&mock);
    let (inner, other) = (mock.clone(), Arc::clone(&store));
    let http = client_fn(move |request, options| async move {
        other.tokens("theirs", "refresh-2", 3600);
        inner.send(request, options).await
    });
    let client = named(&store.env(&[]))
        .http_client(http)
        .async_sleep(InstantSleep::new())
        .build()
        .expect("a client");
    ask(&client).await.expect("an answer");
    assert_eq!(last_token(&mock).as_deref(), Some("theirs"));
    assert_eq!(mock.requests().len(), 1);
}

#[tokio::test]
async fn a_logout_during_a_refresh_advises_a_login() {
    let store = Store::new();
    let mock = MockHttpClient::new();
    store.login(0);
    let file = store.path("credentials/default.json");
    mock.push_handler(move |_request, _options| {
        fs::remove_file(&file).expect("removed");
        let busy = http::Response::builder().status(429).body("{}".into());
        async { Ok(busy.expect("a response")) }
    });
    answer(&mock);
    let error = ask(&store.client(&mock)).await.expect_err("logged out");
    let cause = sign_in_error(&error);
    assert!(matches!(cause, SignInError::CredentialsFile { .. }));
    assert!(cause.to_string().contains("ant auth login"), "{cause}");
}

#[tokio::test]
async fn a_file_that_is_half_written_during_an_outage_reports_the_outage() {
    for text in ["{", ""] {
        let store = Store::new();
        let mock = MockHttpClient::new();
        store.login(0);
        let file = store.path("credentials/default.json");
        mock.push_handler(move |_request, _options| {
            fs::write(&file, text).expect("written");
            let down = http::Response::builder().status(503).body("{}".into());
            async { Ok(down.expect("a response")) }
        });
        let client = store.client(&mock);
        let error = ask(&client).await.expect_err("an outage");
        let status = sign_in_error(&error).error_status();
        assert_eq!(status, Some(http::StatusCode::SERVICE_UNAVAILABLE));
        assert!(!error.is_retryable());
        let error = ask(&client).await.expect_err("still broken");
        let cause = sign_in_error(&error);
        assert!(matches!(cause, SignInError::CredentialsFile { .. }));
        assert!(!error.is_retryable());
    }
}

#[tokio::test]
async fn a_file_that_is_half_written_before_the_token_is_used_is_retryable() {
    for (connects, is_finished) in [(true, false), (false, false), (true, true)] {
        let store = Arc::new(Store::new());
        let mock = MockHttpClient::new();
        store.login(0);
        let file = store.path("credentials/default.json");
        mock.push_handler(move |_request, _options| {
            fs::write(&file, "{").expect("written");
            let busy = http::Response::builder().status(429).body("{}".into());
            std::future::ready(if connects {
                Ok(busy.expect("a response"))
            } else {
                Err(TransportError::connect("nobody there"))
            })
        });
        let (inner, other) = (mock.clone(), Arc::clone(&store));
        let http = client_fn(move |request, options| {
            let (inner, other) = (inner.clone(), Arc::clone(&other));
            async move {
                let sent = inner.send(request, options).await;
                if is_finished && sent.is_err() {
                    other.tokens("stored", "refresh-1", 0);
                }
                sent
            }
        });
        let client = named(&store.env(&[]))
            .http_client(http)
            .async_sleep(InstantSleep::new())
            .build()
            .expect("a client");
        let error = ask(&client).await.expect_err("held back");
        assert!(error.is_retryable(), "{error}");
        assert_eq!(mock.requests().len(), 1);
        let cause = sign_in_error(&error);
        assert!(matches!(cause, SignInError::CredentialsFile { .. }));
        assert!(cause.to_string().ends_with("send the request again"));
        store.tokens("stored", "refresh-1", 0);
        issue(&mock, "renewed");
        answer(&mock);
        ask(&client).await.expect("an answer");
        assert_eq!(last_token(&mock).as_deref(), Some("renewed"));
    }
}

#[tokio::test]
async fn the_request_after_a_changed_login_sends_the_new_refresh_token() {
    let store = Arc::new(Store::new());
    let mock = MockHttpClient::new();
    store.login(0);
    let other = Arc::clone(&store);
    mock.push_handler(move |_request, _options| {
        other.tokens("theirs", "refresh-9", 0);
        let busy = http::Response::builder().status(503).body("{}".into());
        async { Ok(busy.expect("a response")) }
    });
    let client = store.client(&mock);
    let error = ask(&client).await.expect_err("held back");
    assert!(error.is_retryable());
    let cause = sign_in_error(&error);
    assert!(matches!(cause, SignInError::CredentialsFile { .. }));
    assert!(cause.to_string().ends_with("send the request again"));
    issue(&mock, "renewed");
    answer(&mock);
    ask(&client).await.expect("an answer");
    assert_eq!(last_token(&mock).as_deref(), Some("renewed"));
    let grants = mock.requests().into_iter();
    let grants = grants.filter(|request| !request.body.is_empty());
    let sent: Vec<_> = grants
        .map(|grant| grant.json()["refresh_token"].clone())
        .collect();
    assert_eq!(sent, ["refresh-1", "refresh-9"]);
}

#[tokio::test]
async fn copies_for_other_hosts_share_a_refresh() {
    let store = Store::new();
    let mock = MockHttpClient::new();
    store.login(0);
    issue_late(&mock);
    let client = patient(named(&store.env(&[])), &mock);
    let clients = ["https://one.test", "https://two.test"]
        .map(|base_url| patient(client.to_builder().base_url(base_url), &mock));
    for _ in &clients {
        answer(&mock);
    }
    for answer in join_all(clients.iter().map(ask)).await {
        answer.expect("an answer");
    }
    assert_eq!(mock.requests().len(), 3);
}

#[tokio::test]
async fn a_login_that_cannot_be_saved_is_not_refreshed() {
    let store = Store::new();
    let mock = MockHttpClient::new();
    store.login(0);
    // No temporary file can have so long a name.
    let file = store.path(&"x".repeat(250));
    fs::rename(store.path("credentials/default.json"), &file).expect("moved");
    store.write(
        "configs/default.json",
        json!({
            "authentication": {
                "type": "user_oauth",
                "client_id": "client",
                "credentials_path": file,
            },
        }),
    );
    let client = store.client(&mock);
    let error = ask(&client)
        .await
        .expect_err("no place for a renewed login");
    assert!(
        error.to_string().contains("directory is writable"),
        "{error}"
    );
    assert!(mock.requests().is_empty());

    // Its access token is still used while it lasts.
    let stored = json!({
        "access_token": "stored",
        "refresh_token": "refresh-1",
        "expires_at": in_seconds(10),
    });
    fs::write(&file, stored.to_string()).expect("a file");
    mock.push_json(401, "{}").push_json(401, "{}");
    let error = ask(&client).await.expect_err("rejected");
    assert!(matches!(error, CallError::Api(_)), "{error:?}");
}

#[tokio::test]
async fn a_refresh_does_not_overwrite_a_new_login_or_undo_a_logout() {
    for signed_in in [true, false] {
        let store = Arc::new(Store::new());
        let mock = MockHttpClient::new();
        store.login(0);
        let other = Arc::clone(&store);
        mock.push_handler(move |_request, _options| async move {
            if signed_in {
                other.tokens("of a new login", "refresh-3", 3600);
            } else {
                fs::remove_file(other.path("credentials/default.json")).expect("signed out");
            }
            let issued = r#"{"access_token": "renewed", "refresh_token": "refresh-2"}"#;
            Ok(http::Response::new(issued.into()))
        });
        answer(&mock);
        let client = store.client(&mock);
        ask(&client).await.expect("an answer");
        assert_eq!(last_token(&mock).as_deref(), Some("renewed"));
        assert_eq!(credentials_files(&store), expected_files(signed_in));
        if signed_in {
            assert_eq!(store.credentials()["refresh_token"], "refresh-3");
        }
    }
}

#[tokio::test]
async fn a_refresh_waits_for_a_program_that_holds_the_lock_of_the_file() {
    for signed_in in [true, false] {
        let store = Arc::new(Store::new());
        let mock = MockHttpClient::new();
        store.login(0);
        let client = client_beside_lock_holder(&store, &mock, move |store| {
            if signed_in {
                store.tokens("of a new login", "refresh-3", 3600);
            } else {
                fs::remove_file(store.path("credentials/default.json")).expect("signed out");
            }
        });
        issue(&mock, "renewed");
        answer(&mock);
        ask(&client).await.expect("an answer");
        assert_eq!(last_token(&mock).as_deref(), Some("renewed"));
        assert_eq!(credentials_files(&store), expected_files(signed_in));
        if signed_in {
            assert_eq!(store.credentials()["refresh_token"], "refresh-3");
        }
    }
}

#[tokio::test]
async fn a_refresh_is_saved_without_the_lock_that_a_program_does_not_release() {
    let store = Store::new();
    let mock = MockHttpClient::new();
    store.login(0);
    let lock = fs::File::create(store.path("credentials/default.json.lock")).expect("a file");
    lock.lock().expect("a lock");
    issue(&mock, "renewed");
    answer(&mock);
    ask(&store.client(&mock)).await.expect("an answer");
    assert_eq!(store.credentials()["refresh_token"], "refresh-of-renewed");
}

fn credentials_files(store: &Store) -> Vec<String> {
    let files = fs::read_dir(store.path("credentials")).expect("a directory");
    let name = |file: fs::DirEntry| file.file_name().to_string_lossy().into_owned();
    let mut names: Vec<_> = files.map(|file| name(file.expect("a file"))).collect();
    names.sort();
    names
}

/// The files that a refresh leaves.
fn expected_files(signed_in: bool) -> &'static [&'static str] {
    if signed_in {
        &["default.json", "default.json.lock"]
    } else {
        &["default.json.lock"]
    }
}

#[tokio::test]
async fn an_invalid_expiry_counts_as_expired() {
    for (expiry, sent) in [
        (json!("2100-01-01T00:00:00Z"), "renewed"),
        (json!(1e300), "renewed"),
        (json!(-1), "renewed"),
        (json!("4102444800"), "stored"),
    ] {
        let store = Store::new();
        let mock = MockHttpClient::new();
        store.login(3600).write(
            "credentials/default.json",
            json!({ "access_token": "stored", "refresh_token": "refresh-1", "expires_at": expiry }),
        );
        issue(&mock, "renewed");
        answer(&mock);
        ask(&store.client(&mock)).await.expect("an answer");
        assert_eq!(last_token(&mock).as_deref(), Some(sent), "{expiry}");
    }
}

/// Answers a refresh, and puts a directory in the place of the file to save it in.
fn issue_unsaveable(mock: &MockHttpClient, store: &Store) {
    let file = store.path("credentials/default.json");
    mock.push_handler(move |_request, _options| async move {
        fs::remove_file(&file).expect("removed");
        fs::create_dir(&file).expect("a directory");
        let issued =
            r#"{"access_token": "renewed", "refresh_token": "refresh-2", "expires_in": 3600}"#;
        Ok(http::Response::new(issued.into()))
    });
}

#[tokio::test]
async fn an_unsaved_refresh_is_saved_by_the_next_request() {
    let store = Store::new();
    let mock = MockHttpClient::new();
    store.login(0);
    let client = store.client(&mock);
    issue_unsaveable(&mock, &store);
    let error = ask(&client).await.expect_err("not saved");
    let why = "could not save the refreshed login";
    assert!(error.to_string().contains(why), "{error}");

    fs::remove_dir(store.path("credentials/default.json")).expect("removed");
    store.tokens("stored", "refresh-1", 0);
    answer(&mock);
    ask(&client).await.expect("an answer");
    assert_eq!(last_token(&mock).as_deref(), Some("renewed"));
    assert_eq!(mock.requests().len(), 2, "no second refresh");
    assert_eq!(store.credentials()["refresh_token"], "refresh-2");
}

#[cfg(unix)]
#[tokio::test]
async fn a_refresh_through_a_link_updates_the_file_behind_it() {
    let store = Store::new();
    let mock = MockHttpClient::new();
    store.login(0);
    let path = store.path("credentials/default.json");
    let elsewhere = store.path("elsewhere.json");
    fs::rename(&path, &elsewhere).expect("moved");
    std::os::unix::fs::symlink(&elsewhere, &path).expect("a link");
    issue(&mock, "renewed");
    answer(&mock);
    ask(&store.client(&mock)).await.expect("an answer");
    assert!(path.is_symlink());
    assert_eq!(store.credentials()["access_token"], "renewed");
}

#[tokio::test]
async fn a_copy_for_another_host_refreshes_at_the_original_host() {
    let store = Store::new();
    let mock = MockHttpClient::new();
    store.login(0);
    issue(&mock, "renewed");
    answer(&mock);
    let client = store.client(&mock);
    let copy = build(client.to_builder().base_url("https://copy.test"), &mock);
    ask(&copy).await.expect("an answer");
    let requests = mock.requests();
    let hosts: Vec<_> = requests
        .iter()
        .filter_map(|request| request.uri.host())
        .collect();
    assert_eq!(hosts, ["api.anthropic.com", "copy.test"]);
}

#[tokio::test]
async fn an_expired_login_without_a_refresh_token_advises_a_login() {
    for refresh_token in [json!(null), json!(" ")] {
        let store = Store::new();
        let mock = MockHttpClient::new();
        store.login(0).write(
            "credentials/default.json",
            json!({ "access_token": "stored", "expires_at": 1, "refresh_token": refresh_token }),
        );
        let client = store.client(&mock);
        let error = ask(&client).await.expect_err("signed out");
        let cause = sign_in_error(&error);
        assert!(matches!(cause, SignInError::CredentialsFile { .. }));
        assert!(
            cause
                .to_string()
                .ends_with("it has no refresh_token; run `ant auth login`, with `--profile <name>` if this is not the active profile"),
            "{cause}"
        );
    }
}

#[tokio::test]
async fn a_refresh_without_a_new_refresh_token_keeps_the_old_one() {
    for issued in [
        r#"{"access_token": "renewed", "token_type": "BEARER"}"#,
        r#"{"access_token": "renewed", "refresh_token": ""}"#,
    ] {
        let store = Store::new();
        let mock = MockHttpClient::new();
        store.login(0);
        mock.push_json(200, issued);
        answer(&mock);
        let client = store.client(&mock);
        ask(&client).await.expect("an answer");
        let saved = store.credentials();
        assert_eq!(saved["refresh_token"], "refresh-1", "{issued}");
        assert_eq!(saved.get("expires_at"), None);
        let refresh = &mock.requests()[0];
        let agent = refresh.header("user-agent").expect("a user agent");
        assert!(agent.starts_with("Anthropic/Rust "), "{agent}");
    }
}

#[tokio::test]
async fn an_unknown_file_written_during_a_refresh_is_kept() {
    let store = Arc::new(Store::new());
    let mock = MockHttpClient::new();
    store.login(0);
    let other = Arc::clone(&store);
    mock.push_handler(move |_request, _options| async move {
        other.write("credentials/default.json", json!({ "type": "of tomorrow" }));
        let issued = r#"{"access_token": "renewed", "refresh_token": "refresh-2"}"#;
        Ok(http::Response::new(issued.into()))
    });
    let client = store.client(&mock);
    let error = ask(&client).await.expect_err("not saved");
    assert!(error.to_string().contains("could not save"), "{error}");
    assert_eq!(store.credentials(), json!({ "type": "of tomorrow" }));
}

#[tokio::test]
async fn a_login_without_a_base_url_is_refreshed_at_that_of_the_client() {
    let store = Store::new();
    let mock = MockHttpClient::new();
    store.login(0);
    let env = store.env(&[("ANTHROPIC_BASE_URL", "https://env.test")]);
    for (builder, host) in [
        (Client::builder(), "env.test"),
        (Client::builder().base_url("https://code.test"), "code.test"),
    ] {
        store.tokens("stored", "refresh-1", 0);
        issue(&mock, "renewed");
        answer(&mock);
        let before = mock.requests().len();
        let client = build(profile(builder, &env, "default"), &mock);
        ask(&client).await.expect("an answer");
        for request in &mock.requests()[before..] {
            assert_eq!(request.uri.host(), Some(host));
        }
    }
}

#[tokio::test]
async fn a_login_of_another_type_is_used_and_saved_as_an_oauth_token() {
    let store = Store::new();
    let mock = MockHttpClient::new();
    let mut saved = store.login(0).credentials();
    saved["type"] = "access_token".into();
    store.write("credentials/default.json", saved);
    issue(&mock, "renewed");
    answer(&mock);
    ask(&store.client(&mock)).await.expect("an answer");
    assert_eq!(store.credentials()["type"], "oauth_token");
}
