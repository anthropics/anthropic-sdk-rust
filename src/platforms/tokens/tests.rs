// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

use std::{
    sync::atomic::{AtomicUsize, Ordering},
    time::SystemTime,
};

use tokio::time::{Instant, sleep, timeout};

use super::*;
use crate::transport::{TokioSleep, mock::MockHttpClient};

/// A client that sends nothing, with the default ten-minute request timeout.
fn client() -> Client {
    Client::builder()
        .without_auth()
        .http_client(MockHttpClient::new())
        .async_sleep(TokioSleep::new())
        .build()
        .unwrap()
}

#[tokio::test(start_paused = true)]
async fn a_shared_token_that_a_dropped_call_asked_for_is_used_only_if_still_valid() {
    let [second, hour] = [1, 3600].map(Duration::from_secs);
    for (pause, expiry, used) in [
        (second, None, "token-1"),
        (hour, None, "token-2"),
        (hour, Some(SystemTime::now() - hour), "token-2"),
        (hour, Some(SystemTime::now() + hour * 2), "token-1"),
    ] {
        let asked = Arc::new(AtomicUsize::new(0));
        let source = move || {
            let number = asked.fetch_add(1, Ordering::SeqCst) + 1;
            let token = AccessToken::new(format!("token-{number}"));
            async move {
                sleep(5 * second).await;
                std::io::Result::Ok(expiry.into_iter().fold(token, AccessToken::expires_at))
            }
        };
        let tokens = Tokens::new(source, "no token");
        let client = Client::builder()
            .without_auth()
            .http_client(MockHttpClient::new())
            .async_sleep(TokioSleep::new())
            .build()
            .unwrap();

        assert!(timeout(second, tokens.lease(&client)).await.is_err());
        sleep(pause).await;
        let (lease, _) = tokens.lease(&client).await.unwrap();

        assert_eq!(lease.token.value(), used, "{pause:?} {expiry:?}");
    }
}

/// Version 0.3.0 gives up on a token provider after two minutes, however long the request's timeout
/// is. See [token providers](crate::platforms#token-providers).
#[tokio::test(start_paused = true)]
async fn a_token_provider_is_given_up_after_two_minutes() {
    let client = client();
    assert_eq!(client.timeout(), Some(Duration::from_secs(600)));
    let tokens = Tokens::provided(|| async {
        sleep(Duration::from_secs(180)).await;
        std::io::Result::Ok("token")
    });

    let asked_at = Instant::now();
    let Err(error) = tokens.lease(&client).await else {
        panic!("the provider takes longer than the limit");
    };

    assert_eq!(asked_at.elapsed(), Duration::from_secs(120));
    assert!(matches!(error, RequestError::Credentials(_)), "{error:?}");
    assert!(
        error.to_string().contains("could not get a token"),
        "{error}"
    );
}

/// The limit is two minutes, not the request's own timeout: a provider that answers sooner returns
/// its token.
#[tokio::test(start_paused = true)]
async fn a_token_provider_that_answers_within_two_minutes_is_used() {
    let client = client();
    let tokens = Tokens::provided(|| async {
        sleep(Duration::from_secs(119)).await;
        std::io::Result::Ok("token")
    });

    let (lease, _) = tokens.lease(&client).await.expect("within the limit");

    assert_eq!(lease.token.value(), "token");
}
