// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

use super::*;
use crate::streaming::lines::find_line_break;

async fn collect_lines(bytes: BodyChunks) -> Vec<Result<serde_json::Value, StreamError>> {
    jsonl_stream(bytes, "req_jsonl", DEFAULT_MAX_EVENT_BYTES)
        .collect()
        .await
}

fn ok_values(items: &[Result<serde_json::Value, StreamError>]) -> Vec<serde_json::Value> {
    items
        .iter()
        .map(|i| i.as_ref().expect("decodes").clone())
        .collect()
}

#[tokio::test]
async fn jsonl_lines_split_across_chunks_and_every_terminator_decode_whole() {
    let items = collect_lines(chunked_response(vec![
        b"{\"n\": 1}\r\n{\"n\"",
        b": 2}\n\n   \n{\"n\": 3}\r{\"n\": 4}",
        b"\n",
    ]))
    .await;
    assert_eq!(
        ok_values(&items),
        [
            serde_json::json!({ "n": 1 }),
            serde_json::json!({ "n": 2 }),
            serde_json::json!({ "n": 3 }),
            serde_json::json!({ "n": 4 })
        ]
    );
}

#[tokio::test]
async fn a_multibyte_character_split_across_chunks_is_not_torn() {
    let items = collect_lines(chunked_response(vec![b"{\"s\": \"caf\xC3", b"\xA9\"}\n"])).await;
    assert_eq!(ok_values(&items), [serde_json::json!({ "s": "caf\u{e9}" })]);
}

#[tokio::test]
async fn an_unterminated_final_line_is_a_line_on_a_clean_end() {
    let items = collect_lines(chunked_response(vec![b"{\"n\": 1}\n{\"n\": 2}"])).await;
    assert_eq!(
        ok_values(&items),
        [serde_json::json!({ "n": 1 }), serde_json::json!({ "n": 2 })]
    );
    let items = collect_lines(response_from("")).await;
    assert!(items.is_empty(), "{items:?}");
    let items = collect_lines(response_from("\n\r\n  \n")).await;
    assert!(items.is_empty(), "{items:?}");
}

#[tokio::test]
async fn a_body_that_ends_inside_a_value_is_incomplete() {
    for cut in ["\"a", "\"\\ud800\", \"m\": "] {
        let body = format!("{{\"n\": 1}}\n\n{{\"n\": {cut}");
        let items = collect_lines(response_from(body)).await;
        assert!(
            matches!(&items[..], [Ok(_), Err(StreamError::Connection(e))] if e.is_incomplete_body()),
            "{items:?}"
        );
    }
    for body in ["{\"n\": \"a\n", "not json"] {
        let items = collect_lines(response_from(body)).await;
        assert!(
            matches!(items[..], [Err(StreamError::Decode(_))]),
            "{items:?}"
        );
    }
}

#[tokio::test]
async fn an_undecodable_line_is_an_item_error_and_the_stream_continues() {
    let items = collect_lines(chunked_response(vec![
        b"{\"n\": 1}\nnot json\n{\"n\": 3}\n",
        // Not UTF-8.
        b"{\"s\": \"\x80\"}\n{\"n\": 5}\n",
    ]))
    .await;
    assert_eq!(items.len(), 5, "{items:?}");
    assert_eq!(items[0].as_ref().unwrap(), &serde_json::json!({ "n": 1 }));
    assert!(
        matches!(&items[1], Err(StreamError::Decode(error))
            if error.raw_body() == "not json" && error.request_id() == Some("req_jsonl")),
        "{:?}",
        items[1]
    );
    assert_eq!(items[2].as_ref().unwrap(), &serde_json::json!({ "n": 3 }));
    assert_eq!(
        items[3].as_ref().unwrap(),
        &serde_json::json!({ "s": "\u{fffd}" })
    );
    assert_eq!(items[4].as_ref().unwrap(), &serde_json::json!({ "n": 5 }));
}

#[tokio::test]
async fn a_transport_error_mid_line_is_a_connection_error_and_the_partial_line_is_never_decoded() {
    // What came of the line, 12, would be JSON by itself.
    let body = broken_after(b"{\"n\": 1}\n12");
    let mut stream =
        JsonlStream::<serde_json::Value>::from_response(http::Response::new(test_bytes(body)));
    assert_eq!(
        stream.next().await.expect("first line").expect("decodes"),
        serde_json::json!({ "n": 1 })
    );
    assert!(
        matches!(stream.next().await, Some(Err(StreamError::Connection(e))) if e.is_incomplete_body()),
        "the transport error, not a decode of the partial line"
    );
    assert!(stream.next().await.is_none(), "nothing after the error");
    assert!(stream.is_terminated());
    assert!(stream.next().await.is_none());
}

#[tokio::test]
async fn a_line_beyond_the_limit_ends_the_stream() {
    let items: Vec<Result<serde_json::Value, StreamError>> = jsonl_stream(
        chunked_response(vec![
            b"{\"n\": 1}\n{\"pad\": \"",
            b"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx",
            b"\"}\n",
        ]),
        "req_cap",
        16,
    )
    .collect()
    .await;
    assert_eq!(items.len(), 2, "{items:?}");
    assert!(items[0].is_ok());
    assert!(
        matches!(items[1], Err(StreamError::Decode(_))),
        "{:?}",
        items[1]
    );
}

#[tokio::test]
async fn a_line_beyond_the_limit_fails_however_it_arrives() {
    let body = b"1\n12345678\n1\n";
    for size in [1, 4, body.len()] {
        let read = |limit| {
            let chunks = chunked_response(body.chunks(size).collect());
            jsonl_stream(chunks, "req", limit).collect::<Vec<_>>()
        };
        let items = read(7).await;
        assert!(
            matches!(items[..], [Ok(_), Err(StreamError::Decode(_))]),
            "{size}"
        );
        assert!(matches!(read(8).await[..], [Ok(_), Ok(_), Ok(_)]), "{size}");
    }
}

#[tokio::test]
async fn a_jsonl_stream_exposes_its_envelope_and_debug_before_the_first_line() {
    let mut response = http::Response::new(test_bytes(Body::from("{\"n\": 1}\n")));
    *response.status_mut() = http::StatusCode::OK;
    response
        .headers_mut()
        .insert(REQUEST_ID, http::HeaderValue::from_static("req_env"));
    response
        .headers_mut()
        .insert("X-Thing", http::HeaderValue::from_static("v"));
    let stream = JsonlStream::<serde_json::Value>::from_response(response);
    assert_eq!(stream.status(), 200);
    assert_eq!(stream.request_id(), Some("req_env"));
    assert_eq!(stream.header("x-thing"), Some("v"));
    assert!(stream.headers().iter().any(|(n, _)| n == "x-thing"));
    let shown = format!("{stream:?}");
    assert!(shown.contains("JsonlStream"), "{shown}");
    assert!(shown.contains("req_env"), "{shown}");
}

#[test]
fn the_first_line_break_is_found_at_any_position() {
    // `\x0b`, `\x0e` and `\u{8a}` differ from a line break in one bit or by one.
    let text = "ab\x0b\x0e\t\u{8a}".repeat(5);
    for skipped in 0..=text.len() {
        let line = &text.as_bytes()[skipped..];
        assert_eq!(find_line_break(line), None);
        for rest in ["\n", "\r", "\r\n", "\n\x0b\x0e\r\n\x0bab"] {
            let bytes = [line, rest.as_bytes()].concat();
            assert_eq!(find_line_break(&bytes), Some(line.len()), "{bytes:?}");
        }
    }
}
