// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

//! Retries and backoff.

use anthropic::transport::{Bytes, TransportError, sleep_fn};

use super::*;

#[test]
fn a_retryable_status_is_retried_after_a_backoff_on_the_injected_sleeper() {
    let (mock, sleep) = (MockHttpClient::new(), InstantSleep::new());
    mock.push_json(529, ERROR_BODY).push_json(200, OK);
    let client = client_on(&mock, &sleep, 2);
    block_on(answered(call(&client))).expect("second attempt succeeds");

    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].header("x-stainless-retry-count"), Some("0"));
    assert_eq!(requests[1].header("x-stainless-retry-count"), Some("1"));
    assert_eq!(requests[0].options.retries_taken, 0);
    assert_eq!(requests[1].options.retries_taken, 1);
    let sleeps = sleep.sleeps();
    assert_eq!(
        sleeps.len(),
        1,
        "exactly one backoff; deadlines that were met cost no sleep"
    );
    assert!(
        sleeps[0] <= Client::DEFAULT_INITIAL_RETRY_DELAY,
        "{sleeps:?}"
    );
}

#[test]
fn the_backoff_stops_growing_at_the_longest_delay() {
    let (mock, sleep) = (MockHttpClient::new(), InstantSleep::new());
    for _ in 0..=20 {
        mock.push_json(500, ERROR_BODY);
    }
    let client = client_on(&mock, &sleep, 20);
    block_on(call(&client)).expect_err("never answered");
    let longest = Client::DEFAULT_MAX_RETRY_DELAY;
    let last = sleep.sleeps()[19];
    assert!(
        (longest.mul_f64(0.75)..=longest).contains(&last),
        "{last:?}"
    );
}

#[test]
fn the_backoff_is_over_before_the_retry() {
    let over = Arc::new(AtomicUsize::new(0));
    let counted = over.clone();
    let sleeper = sleep_fn(move |duration| {
        let counted = counted.clone();
        Box::pin(async move {
            yield_times(3).await;
            if duration <= Client::DEFAULT_MAX_RETRY_DELAY {
                counted.fetch_add(1, Ordering::SeqCst);
            }
        })
    });
    let mock = MockHttpClient::new();
    let seen = over.clone();
    mock.push_json(500, ERROR_BODY)
        .push_handler(move |_request, _options| async move {
            assert_eq!(seen.load(Ordering::SeqCst), 1);
            Ok(response(200, &[], OK))
        });
    let client = builder_with_key("transport-test-key")
        .max_retries(1)
        .http_client(mock)
        .async_sleep(sleeper)
        .build()
        .expect("client");
    block_on(answered(call(&client))).expect("the retry succeeds");
}

/// The SDK's own error in the transport, which has sent another request to get an answer.
#[test]
fn an_api_error_of_the_transport_is_retried_like_any_other_failure() {
    let failure = || {
        let (mock, sleep) = (MockHttpClient::new(), InstantSleep::new());
        mock.push_json(503, ERROR_BODY);
        block_on(call(&client_on(&mock, &sleep, 0))).expect_err("a 503")
    };
    let broken = futures_util::stream::iter([Err::<&'static str, _>(failure())]);
    let (mock, sleep) = (MockHttpClient::new(), InstantSleep::new());
    mock.push_error(TransportError::io(failure()))
        .push_response(response(200, &[], Body::from_stream(broken)))
        .push_json(200, OK);
    block_on(answered(call(&client_on(&mock, &sleep, 2)))).expect("the third attempt succeeds");
}

#[test]
fn a_body_that_has_been_read_is_not_sent_again() {
    let (mock, sleep) = (MockHttpClient::new(), InstantSleep::new());
    mock.push_json(500, ERROR_BODY);
    let mut body = Body::from("abc");
    block_on(std::future::poll_fn(|cx| {
        http_body::Body::poll_frame(std::pin::Pin::new(&mut body), cx)
    }));
    let put = client_on(&mock, &sleep, 2)
        .put::<()>("/x")
        .body("text/plain", body);
    assert_eq!(status_of(&block_on(put).expect_err("a 500")), Some(500));
    assert_eq!(mock.requests().len(), 1);
}

#[test]
fn a_long_error_body_is_not_read_to_its_end_before_the_retry() {
    const PIECES: usize = 200;
    let read = Arc::new(AtomicUsize::new(0));
    let counted = read.clone();
    let long = futures_util::stream::iter(0..PIECES).map(move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
        Ok::<_, std::io::Error>(Bytes::from_static(&[b' '; 1024]))
    });
    let (mock, sleep) = (MockHttpClient::new(), InstantSleep::new());
    mock.push_response(response(500, &[], Body::from_stream(long)))
        .push_json(200, OK);
    block_on(answered(call(&client_on(&mock, &sleep, 1)))).expect("the retry succeeds");
    assert!(read.load(Ordering::SeqCst) < PIECES, "{read:?}");
}

#[test]
fn a_usable_retry_after_sets_the_wait_and_any_other_leaves_the_backoff() {
    type Headers<'a> = &'a [(&'a str, &'a str)];
    let cases: [(Headers<'_>, Option<u64>); 5] = [
        (&[("retry-after-ms", "1500")], Some(1500)),
        (&[("retry-after", "20")], Some(20_000)),
        (&[("retry-after", "0")], None),
        (&[("retry-after-ms", "0"), ("retry-after", "20")], None),
        (&[("retry-after", "soon-ish")], None),
    ];
    let first = Client::DEFAULT_INITIAL_RETRY_DELAY;
    for (headers, wait) in cases {
        let (mock, sleep) = (MockHttpClient::new(), InstantSleep::new());
        mock.push_response(response(429, headers, ERROR_BODY))
            .push_json(200, OK);
        let client = client_on(&mock, &sleep, 1);
        block_on(answered(call(&client))).expect("the retry succeeds");
        let [slept] = sleep.sleeps()[..] else {
            panic!("one wait: {:?}", sleep.sleeps());
        };
        match wait {
            Some(ms) => assert_eq!(slept, Duration::from_millis(ms), "{headers:?}"),
            None => assert!(
                (first.mul_f64(0.75)..=first).contains(&slept),
                "{headers:?}"
            ),
        }
    }
}

#[test]
fn x_should_retry_overrides_the_status() {
    let (mock, sleep) = (MockHttpClient::new(), InstantSleep::new());
    let client = client_on(&mock, &sleep, 2);
    mock.push_response(response(500, &[("x-should-retry", "false")], ERROR_BODY));
    let err = block_on(call(&client)).expect_err("not retried");
    assert_eq!((status_of(&err), mock.requests().len()), (Some(500), 1));
    mock.push_response(response(400, &[("x-should-retry", "true")], ERROR_BODY))
        .push_json(200, OK);
    block_on(answered(call(&client))).expect("retried");
    assert_eq!(mock.requests().len(), 3);
}

#[test]
fn a_terminal_status_is_returned_at_once_whatever_the_budget() {
    let (mock, sleep) = (MockHttpClient::new(), InstantSleep::new());
    mock.push_json(400, ERROR_BODY);
    let client = client_on(&mock, &sleep, 5);
    let err = block_on(answered(call(&client))).expect_err("a 400");
    assert_eq!(status_of(&err), Some(400));
    assert_eq!(mock.requests().len(), 1);
    assert!(sleep.sleeps().is_empty());
}

#[test]
fn transport_errors_are_retried_then_surface_with_their_classification() {
    let (mock, sleep) = (MockHttpClient::new(), InstantSleep::new());
    mock.push_error(TransportError::connect("no route to host"))
        .push_error(TransportError::connect("still no route"));
    let client = client_on(&mock, &sleep, 1);
    let err = block_on(call(&client)).expect_err("unreachable host");
    assert!(err.is_connect(), "got {err:?}");
    assert!(err.to_string().ends_with("still no route"), "{err}");
    assert_eq!(mock.requests().len(), 2, "one retry was allowed");
    assert_eq!(sleep.sleeps().len(), 1);

    mock.push_error(TransportError::timeout("native deadline"))
        .push_json(200, OK);
    block_on(answered(call(&client))).expect("retried into success");

    mock.push_error(TransportError::timeout("native deadline"));
    let client = client_on(&mock, &sleep, 0);
    let err = block_on(answered(call(&client))).expect_err("native timeout");
    assert!(err.is_timeout(), "got {err:?}");
    assert!(std::error::Error::source(&err).is_some(), "{err:?}");

    for error in [
        TransportError::other("misconfigured"),
        TransportError::io("broken pipe"),
    ] {
        mock.push_error(error);
        let err = block_on(call(&client)).expect_err("other / io");
        assert!(is_broken(&err), "got {err:?}");
    }
}

#[test]
fn a_mid_body_failure_on_a_buffered_response_is_retried_then_surfaces() {
    fn breaks_mid_body() -> http::Response<Body> {
        http::Response::new(Body::from_stream(futures_util::stream::iter([
            Ok(Bytes::from_static(b"{\"ok\": ")),
            Err(TransportError::io("connection reset mid-body")),
        ])))
    }
    let (mock, sleep) = (MockHttpClient::new(), InstantSleep::new());
    mock.push_response(breaks_mid_body()).push_json(200, OK);
    let client = client_on(&mock, &sleep, 1);
    block_on(answered(call(&client))).expect("the retry succeeds");
    assert_eq!(mock.requests().len(), 2);

    mock.push_response(breaks_mid_body())
        .push_response(breaks_mid_body());
    let err = block_on(answered(call(&client))).expect_err("two broken bodies");
    assert!(is_broken(&err), "got {err:?}");
    assert!(err.to_string().contains("connection reset mid-body"));
}

#[test]
fn an_error_whose_body_breaks_off_is_that_status_without_a_body() {
    let (mock, sleep) = (MockHttpClient::new(), InstantSleep::new());
    mock.push_response(response(400, &[], broken_after("{\"error\": ")));
    let client = client_on(&mock, &sleep, 2);
    let err = block_on(call(&client)).expect_err("a 400");
    assert_eq!(
        (status_of(&err), api_error(&err).raw_body()),
        (Some(400), "")
    );
    assert_eq!(mock.requests().len(), 1);
}

#[test]
fn a_mid_body_failure_after_x_should_retry_false_is_surfaced_after_one_request() {
    fn breaks_mid_body(should_retry: &'static str) -> http::Response<Body> {
        response(
            200,
            &[("x-should-retry", should_retry)],
            Body::from_stream(futures_util::stream::iter([
                Ok(Bytes::from_static(b"{\"ok\": ")),
                Err(TransportError::io("connection reset mid-body")),
            ])),
        )
    }
    let (mock, sleep) = (MockHttpClient::new(), InstantSleep::new());
    mock.push_response(breaks_mid_body("false"));
    let client = client_on(&mock, &sleep, 2);
    let err =
        block_on(answered(call(&client))).expect_err("a dropped body after x-should-retry: false");
    assert!(is_broken(&err), "got {err:?}");
    assert_eq!(
        mock.requests().len(),
        1,
        "x-should-retry: false forbids the re-send"
    );
    assert!(sleep.sleeps().is_empty(), "no backoff without a retry");
    // With `x-should-retry: true` (as with no header, above) the drop is retried.
    mock.push_response(breaks_mid_body("true"))
        .push_json(200, OK);
    block_on(answered(call(&client))).expect("the retry succeeds");
    assert_eq!(mock.requests().len(), 3);
    assert_eq!(sleep.sleeps().len(), 1, "one backoff before the re-send");

    for (should_retry, retryable) in [("false", false), ("true", true)] {
        mock.push_response(breaks_mid_body(should_retry));
        let response = block_on(call(&client).raw()).expect("a head");
        let err = block_on(response.bytes()).expect_err("a dropped body");
        assert_eq!(err.is_retryable(), retryable, "{err:?}");
    }
}

#[test]
fn an_error_status_is_not_retryable_after_a_streamed_body() {
    let (mock, sleep) = (MockHttpClient::new(), InstantSleep::new());
    mock.push_json(500, ERROR_BODY);
    let client = client_on(&mock, &sleep, 2);
    let chunks = futures_util::stream::iter([Ok::<_, std::io::Error>("once")]);
    let streamed = client
        .post::<serde_json::Value>("/v1/x")
        .body("text/plain", Body::from_stream(chunks));
    let err = block_on(streamed).expect_err("a 500");
    assert!(!err.is_retryable(), "{err:?}");
    assert_eq!(mock.requests().len(), 1);
}

#[test]
fn an_exhausted_retry_reports_only_the_final_request_id() {
    for last_id in [Some("req_last"), None] {
        let (mock, sleep) = (MockHttpClient::new(), InstantSleep::new());
        mock.push_response(response(
            503,
            &[(REQUEST_ID_HEADER, "req_first")],
            ERROR_BODY,
        ));
        let headers = last_id.map(|id| (REQUEST_ID_HEADER, id));
        mock.push_response(response(529, headers.as_slice(), ERROR_BODY));

        let error = block_on(call(&client_on(&mock, &sleep, 1))).expect_err("both attempts failed");
        assert_eq!(mock.requests().len(), 2);
        assert_eq!(status_of(&error), Some(529));
        assert_eq!(error.request_id(), last_id);
    }
}
