// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

use futures_util::{FutureExt, Stream, StreamExt};
use serde_json::json;

use super::*;
use crate::{
    client::{Client, ClientBuilder},
    dispatch::RequestParts,
    error::CallError,
    transport::mock::MockHttpClient,
};
use futures_util::stream::FusedStream;

const BY_ID: Scheme = Scheme {
    items: "items",
    requires_items: true,
    has_more: Some("more"),
    forward: Some(Cursor {
        field: "last",
        param: "after",
    }),
    backward: Some(Cursor {
        field: "first",
        param: "before",
    }),
    in_body: false,
    empty_page_ends_list: true,
};
const IN_BODY: Scheme = Scheme {
    in_body: true,
    ..BY_ID
};
const PAST_EMPTY: Scheme = Scheme {
    empty_page_ends_list: false,
    ..BY_ID
};
const ALONE: Scheme = Scheme {
    forward: None,
    backward: None,
    ..BY_ID
};

fn serving(pages: impl IntoIterator<Item = Value>) -> (Client, MockHttpClient) {
    let mock = MockHttpClient::new();
    for page in pages {
        mock.push_json(200, page.to_string());
    }
    let builder = ClientBuilder::for_tests().max_retries(0);
    let sleep = crate::transport::sleep_fn(|_| std::future::pending());
    (
        builder
            .http_client(mock.clone())
            .async_sleep(sleep)
            .build()
            .expect("a client"),
        mock,
    )
}

fn list(client: &Client, scheme: &'static Scheme) -> Call<Page<i64>> {
    Call::new_page(
        client,
        RequestParts::new(http::Method::GET, "/x").query("limit", &2),
        scheme,
    )
}

fn queries(mock: &MockHttpClient) -> Vec<String> {
    mock.requests()
        .iter()
        .map(|request| request.uri.query().unwrap_or_default().to_owned())
        .collect()
}

fn three_pages() -> [Value; 3] {
    [
        json!({ "items": [1, 2], "first": "1", "last": "2", "more": true }),
        json!({ "items": [3, 4], "first": "3", "last": "4" }),
        json!({ "items": [5], "first": "5", "last": "5", "more": false }),
    ]
}

#[tokio::test]
async fn items_and_pages_read_to_the_end_and_stay_there() {
    let (client, mock) = serving(three_pages().into_iter().chain(three_pages()));
    let mut items = list(&client, &BY_ID).auto_pager();
    assert!(mock.requests().is_empty());
    let mut seen = Vec::new();
    while let Some(item) = items.try_next().await.expect("an item") {
        seen.push((item, mock.requests().len()));
    }
    assert_eq!(seen, [(1, 1), (2, 1), (3, 2), (4, 2), (5, 3)]);
    assert!(items.is_terminated() && items.next().await.is_none());
    assert_eq!(
        queries(&mock),
        ["limit=2", "limit=2&after=2", "limit=2&after=4"]
    );

    let mut pages = list(&client, &BY_ID).pages();
    let mut sizes = Vec::new();
    while let Some(page) = pages.try_next().await.expect("a page") {
        sizes.push(page.data.len());
    }
    assert_eq!(sizes, [2, 2, 1]);
    assert!(pages.is_terminated() && pages.next().await.is_none());
}

#[tokio::test]
async fn a_page_in_hand_reads_on_however_it_was_got() {
    for how in ["plain", "raw", "with_response"] {
        let (client, _) = serving(three_pages());
        let call = list(&client, &BY_ID);
        let page = match how {
            "plain" => call.await,
            "raw" => call
                .raw()
                .await
                .expect("a head")
                .parse()
                .await
                .map_err(crate::StreamError::into_call),
            _ => call.with_response().await.map(http::Response::into_body),
        };
        let all: Vec<_> = page
            .expect("a page")
            .into_auto_pager()
            .try_collect()
            .await
            .expect("items");
        assert_eq!(all, [1, 2, 3, 4, 5], "{how}");
    }
}

#[tokio::test]
async fn pages_go_on_from_a_page_in_hand() {
    let (client, _) = serving(three_pages());
    let pages = list(&client, &BY_ID).await.expect("a page").into_pages();
    let sizes: Vec<_> = pages
        .map(|page| page.expect("a page").data.len())
        .collect()
        .await;
    assert_eq!(sizes, [2, 2, 1]);
}

#[tokio::test]
async fn a_cursor_that_repeats_ends_the_list() {
    let page = json!({ "items": [], "last": "a" });
    let (client, mock) = serving([page.clone(), page]);
    let page = list(&client, &PAST_EMPTY).await.expect("a page");
    assert_eq!(page.next_cursor_param(), Some("after"));
    assert!(page.into_auto_pager().next().await.is_none());
    assert_eq!(mock.requests().len(), 2);
}

#[tokio::test]
async fn a_cursor_in_the_path_sets_the_direction() {
    let (client, mock) = serving(three_pages());
    let request = RequestParts::new(http::Method::GET, "/x?before=9");
    let page: Page<i64> = Call::new_page(&client, request, &BY_ID)
        .await
        .expect("a page");
    page.next_page()
        .expect("a next page")
        .await
        .expect("a page");
    assert_eq!(queries(&mock), ["before=9", "before=1"]);
}

#[tokio::test]
async fn a_cursor_in_the_path_counts_unless_the_call_removes_it() {
    type Adjust = fn(Call<Page<i64>>) -> Call<Page<i64>>;
    let cases: [(Adjust, &str); 2] = [
        (|call| call.query("limit", 2), "before"),
        (|call| call.remove_query("before"), "after"),
    ];
    for (adjust, param) in cases {
        let (client, _) = serving(three_pages());
        let request = RequestParts::new(http::Method::GET, "/x?before=9");
        let page = adjust(Call::new_page(&client, request, &BY_ID)).await;
        assert_eq!(page.expect("a page").next_cursor_param(), Some(param));
    }
}

#[tokio::test]
async fn a_client_s_options_are_on_each_page_once() {
    let (client, mock) = serving(three_pages());
    let options = crate::RequestOptions::new().append_header("x-a", "1");
    let list = list(&client.with_options(options), &BY_ID).auto_pager();
    assert_eq!(list.count().await, 5);
    let once = |sent: &crate::transport::mock::RecordedRequest| {
        sent.headers.get_all("x-a").iter().count() == 1
    };
    assert!(mock.requests().iter().all(once));
}

#[tokio::test]
async fn where_a_list_ends() {
    let cases = [
        (&BY_ID, json!({ "items": [1], "last": "1" }), Some("1")),
        (&BY_ID, json!({ "items": [1], "last": 7 }), Some("7")),
        (
            &BY_ID,
            json!({ "items": [1], "last": "1", "more": false }),
            None,
        ),
        (
            &BY_ID,
            json!({ "items": [1], "last": "", "more": true }),
            None,
        ),
        (
            &BY_ID,
            json!({ "items": [1], "last": null, "more": true }),
            None,
        ),
        (
            &BY_ID,
            json!({ "items": [1], "last": false, "more": true }),
            None,
        ),
        (
            &BY_ID,
            json!({ "items": [1], "first": "1", "more": true }),
            None,
        ),
        (
            &BY_ID,
            json!({ "items": [], "last": "1", "more": true }),
            None,
        ),
        (&BY_ID, json!({ "items": null, "last": "1" }), None),
        (&PAST_EMPTY, json!({ "items": [], "last": "1" }), Some("1")),
        (
            &PAST_EMPTY,
            json!({ "items": [], "last": "1", "more": false }),
            None,
        ),
        (&PAST_EMPTY, json!({ "last": "1" }), Some("1")),
        (&PAST_EMPTY, json!({}), None),
        (
            &ALONE,
            json!({ "items": [1], "last": "1", "more": true }),
            None,
        ),
    ];
    for (scheme, json, cursor) in cases {
        let (client, _) = serving([json.clone()]);
        let page = list(&client, scheme).lenient_responses(true);
        let page = page.await.expect("a page");
        assert_eq!(page.next_cursor(), cursor, "{json}");
        assert_eq!(page.has_next_page(), cursor.is_some(), "{json}");
        assert_eq!(page.next_page().is_some(), cursor.is_some(), "{json}");
    }
}

#[tokio::test]
async fn a_cursor_given_on_the_call_is_replaced_and_sets_the_direction() {
    for (param, value, expected) in [
        ("after", "0", ["limit=2&after=0", "limit=2&after=2"]),
        ("before", "9", ["limit=2&before=9", "limit=2&before=1"]),
        ("before", "", ["limit=2&before=", "limit=2&after=2&before="]),
    ] {
        let (client, mock) = serving(three_pages());
        let page = list(&client, &BY_ID)
            .query(param, value)
            .await
            .expect("a page");
        page.next_page()
            .expect("a next page")
            .await
            .expect("a page");
        assert_eq!(queries(&mock), expected);
    }
}

#[tokio::test]
async fn a_cursor_in_the_base_url_is_replaced_and_sets_the_direction() {
    let (client, mock) = serving(three_pages());
    let builder = client.to_builder().base_url("https://api.test?before=9");
    let client = builder.build().expect("a client");
    let page = list(&client, &BY_ID).await.expect("a page");
    let next = page.next_page().expect("a next page");
    next.await.expect("a page");
    assert_eq!(queries(&mock), ["before=9&limit=2", "limit=2&before=1"]);
}

#[tokio::test]
async fn the_other_params_of_the_query_go_with_every_page() {
    let (client, mock) = serving(three_pages());
    let builder = client.to_builder().base_url("https://api.test?team=a");
    let client = builder.build().expect("a client");

    let items = list(&client, &BY_ID).query("mine", 1).auto_pager();

    assert_eq!(items.count().await, 5);
    assert_eq!(
        queries(&mock),
        [
            "team=a&limit=2&mine=1",
            "team=a&limit=2&after=2&mine=1",
            "team=a&limit=2&after=4&mine=1"
        ]
    );
}

#[tokio::test]
async fn a_cursor_can_go_in_the_body() {
    for (body, next) in [
        (None, json!({ "after": "2" })),
        (Some(json!(null)), json!({ "after": "2" })),
        (
            Some(json!({ "before": "" })),
            json!({ "before": "", "after": "2" }),
        ),
        (
            Some(json!({ "q": 1, "before": null })),
            json!({ "q": 1, "before": null, "after": "2" }),
        ),
        (Some(json!({ "before": "9" })), json!({ "before": "1" })),
    ] {
        let (client, mock) = serving(three_pages());
        let mut request = RequestParts::new(http::Method::POST, "/x");
        if let Some(body) = &body {
            request = request.json(body);
        }
        let page: Page<i64> = Call::new_page(&client, request, &IN_BODY)
            .await
            .expect("a page");
        page.next_page()
            .expect("a next page")
            .await
            .expect("a page");
        assert_eq!(mock.last_request().json(), next);
    }
}

#[tokio::test]
async fn a_body_that_can_be_sent_once_is_sent_and_ends_the_list() {
    let (client, mock) = serving(three_pages());
    let once = crate::transport::Body::from_stream(futures_util::stream::iter([Ok::<
        _,
        std::io::Error,
    >("abc")]));
    let page = list(&client, &BY_ID)
        .body("text/plain", once)
        .await
        .expect("a page");
    assert_eq!(
        mock.last_request().header("content-type"),
        Some("text/plain")
    );
    assert!(!page.has_next_page());
}

#[tokio::test]
async fn a_failed_page_ends_a_stream_and_can_be_asked_for_again_by_hand() {
    let [first, second, _] = three_pages();
    let (client, mock) = serving([first.clone()]);
    mock.push_json(500, "{}")
        .push_json(200, first.to_string())
        .push_json(500, "{}")
        .push_json(200, second.to_string());
    let mut items = list(&client, &BY_ID).auto_pager();
    let results: Vec<_> = items.by_ref().take(3).collect().await;
    assert!(matches!(results[..], [Ok(1), Ok(2), Err(_)]), "{results:?}");
    assert!(items.is_terminated() && items.next().await.is_none());

    let page = list(&client, &BY_ID).await.expect("a page");
    assert!(page.next_page().expect("a next page").await.is_err());
    assert_eq!(
        page.clone()
            .next_page()
            .expect("a next page")
            .await
            .expect("a page")
            .data,
        [3, 4]
    );
}

#[tokio::test]
async fn an_error_body_in_place_of_a_page_is_an_api_error() {
    const OPTIONAL: Scheme = Scheme {
        requires_items: false,
        ..BY_ID
    };
    let [first, ..] = three_pages();
    let body = json!({ "type": "error", "error": { "type": "busy" } });
    let (client, _) = serving([body.clone(), body.clone(), first, body.clone()]);
    for scheme in [&BY_ID, &OPTIONAL] {
        match list(&client, scheme).await {
            Err(CallError::Api(error)) => {
                assert_eq!(
                    (error.status(), error.raw_body()),
                    (http::StatusCode::OK, &*body.to_string())
                );
            }
            other => panic!("{other:?}"),
        }
    }
    let results: Vec<_> = list(&client, &BY_ID).auto_pager().collect().await;
    assert!(
        matches!(results[..], [Ok(1), Ok(2), Err(CallError::Api(_))]),
        "{results:?}"
    );
}

#[tokio::test]
async fn a_dropped_try_next_loses_nothing() {
    let (client, mock) = serving([]);
    mock.push_handler(|_, _| async {
        tokio::task::yield_now().await;
        Ok(http::Response::new(r#"{"items":[1]}"#.into()))
    });
    let mut items = list(&client, &BY_ID).auto_pager();
    assert!(items.try_next().now_or_never().is_none());
    assert_eq!(items.try_next().await.expect("an item"), Some(1));
    assert_eq!(mock.requests().len(), 1);
}

#[tokio::test]
async fn items_that_are_refused_count_as_left() {
    let (client, _) = serving([json!({ "items": [1, "x", 3] })]);
    let mut items = list(&client, &BY_ID).auto_pager();
    assert_eq!(items.try_next().await.expect("an item"), Some(1));
    assert_eq!(items.size_hint(), (2, Some(2)));
    assert!(!items.is_terminated());
}

#[tokio::test]
async fn a_stream_goes_on_past_any_number_of_refused_items() {
    let mut items = vec![json!("x"); 150];
    items.push(json!(1));
    let (client, _) = serving([json!({ "items": items })]);
    let read: Vec<_> = list(&client, &BY_ID).auto_pager().collect().await;
    assert!(matches!(read.last(), Some(Ok(1))), "{:?}", read.last());
    assert_eq!(read.len(), 151);
}

#[tokio::test]
async fn a_page_reserves_little_room_for_items_that_it_may_refuse() {
    let (client, _) = serving([json!({ "items": vec!["x"; 10_000] })]);

    let page = list(&client, &BY_ID).for_stream().await.expect("a page");

    assert!(page.data.capacity() < 2_000, "{}", page.data.capacity());
}

#[tokio::test]
async fn refused_items_share_the_headers_of_their_page() {
    let (client, _) = serving([json!({ "items": ["x", "y"] })]);

    let read: Vec<_> = list(&client, &BY_ID).auto_pager().collect().await;

    let [Err(CallError::Decode(x)), Err(CallError::Decode(y))] = &read[..] else {
        panic!("{read:?}");
    };
    assert!(std::ptr::eq(x.headers(), y.headers()));
}

#[tokio::test]
#[allow(dead_code, unreachable_pub, reason = "the macro writes public methods")]
async fn unvalidated_items_share_the_request_id_of_their_page() {
    #[derive(Clone)]
    struct Note {
        rest: crate::wire::Rest,
    }
    crate::wire::object! { reply Note {} }
    let (client, mock) = serving([]);
    let response = http::Response::builder().header("request-id", "req_1");
    mock.push_response(response.body(r#"{"items":[{},{}]}"#).expect("a response"));
    let request = RequestParts::new(http::Method::GET, "/x");
    let list: Call<Page<Note>> = Call::new_page(&client, request, &BY_ID);

    let page = list.unvalidated().await.expect("a page");

    let id = |index: usize| page.data[index].request_id().expect("an id");
    assert!(std::ptr::eq(id(0), id(1)));
}

#[tokio::test]
async fn a_custom_list_goes_on_past_a_refused_item() {
    let Scheme { items, forward, .. } = KNOWN[0];
    let cursor = forward.as_ref().expect("a cursor").field;
    let first = json!({ *items: [1, "x", 3], cursor: "3" });
    let raw_body = |error: &CallError| match error {
        CallError::Decode(error) => error.raw_body().to_owned(),
        other => panic!("{other:?}"),
    };

    let (client, _) = serving([first.clone(), json!({ *items: [4] })]);
    let read: Vec<_> = client.get::<Page<i64>>("/x").auto_pager().collect().await;
    let read: Vec<_> = read
        .iter()
        .map(|item| item.as_ref().copied().map_err(raw_body))
        .collect();
    assert_eq!(read, [Ok(1), Err(r#""x""#.into()), Ok(3), Ok(4)]);

    let (client, _) = serving([first.clone()]);
    let refused = client.get::<Page<i64>>("/x").await.expect_err("refused");
    assert_eq!(raw_body(&refused), first.to_string());
    assert!(refused.to_string().contains("expected i64"), "{refused}");
}

/// The known schemes and their cursors, without those whose cursor field an earlier one has.
fn known_cursors() -> Vec<(&'static Scheme, &'static Cursor)> {
    let mut fields = std::collections::HashSet::new();
    let cursors = KNOWN
        .iter()
        .map(|known| (*known, known.forward.as_ref().expect("a cursor")));
    cursors
        .filter(|(_, cursor)| fields.insert(cursor.field))
        .collect()
}

#[tokio::test]
async fn a_custom_list_goes_on_like_the_list_whose_cursor_it_has() {
    for (scheme, Cursor { field, param }) in known_cursors() {
        let page = |items: &[i64], cursor| json!({ scheme.items: items, *field: cursor });
        let (client, mock) = serving([page(&[1], "a"), page(&[], "b"), page(&[2], "")]);

        let list = client.get::<Page<i64>>(format!("/x?{param}=old"));
        let items: Vec<_> = list.auto_pager().try_collect().await.expect("items");

        let (expected, cursors): (&[i64], &[&str]) = if scheme.empty_page_ends_list {
            (&[1], &["old", "a"])
        } else {
            (&[1, 2], &["old", "a", "b"])
        };
        let sent = mock
            .requests()
            .into_iter()
            .flat_map(|sent| sent.query_pairs());
        let sent: Vec<_> = sent.map(|(_, cursor)| cursor).collect();
        assert_eq!(items, expected);
        assert_eq!(sent, cursors);
    }
}

#[tokio::test]
async fn a_null_or_empty_cursor_does_not_decide_how_a_custom_list_goes_on() {
    let known = known_cursors();
    let ((scheme, cursor), earlier) = known.split_last().expect("a scheme");
    for nothing in [json!(null), json!("")] {
        let mut page = json!({ scheme.items: [1], cursor.field: "a" });
        for (_, cursor) in earlier {
            page[cursor.field] = nothing.clone();
        }
        let (client, _) = serving([page.clone()]);

        let list = client.get::<Page<i64>>("/x").await.expect("a page");

        assert_eq!(list.next_cursor_param(), Some(cursor.param), "{page}");
    }
}

#[tokio::test]
async fn a_page_that_has_more_but_lacks_its_cursor_goes_on_by_a_known_one() {
    for (known, Cursor { field, param }) in known_cursors() {
        let Some(more) = known.has_more.filter(|_| *field != "last") else {
            continue;
        };
        for (mut page, next) in [
            (json!({ more: true }), Some(*param)),
            (json!({ more: false }), None),
            (json!({ more: null }), None),
            (json!({ more: true, "last": "b" }), Some("after")),
            (json!({ more: true, "last": null }), None),
        ] {
            page["items"] = json!([1]);
            page[field] = json!("a");
            let (client, _) = serving([page.clone()]);

            let list = list(&client, &BY_ID).await.expect("a page");

            assert_eq!(list.next_cursor_param(), next, "{page}");
        }
    }
}

#[test]
fn a_page_made_of_items_serializes_like_a_response() {
    let page: Page<_> = vec![1, 2].into();
    assert_eq!(json!(page), json!({ "data": [1, 2] }));
}

#[tokio::test]
async fn a_stream_goes_on_past_an_item_that_the_parser_refuses() {
    let deep = format!("{}{}", "[".repeat(200), "]".repeat(200));
    for odd in ["1e999", &deep] {
        let (client, mock) = serving([]);
        let first = format!(r#"{{"items": [1, {odd}, 3], "last": "3"}}"#);
        mock.push_json(200, first)
            .push_json(200, r#"{"items": [4]}"#);
        let read: Vec<_> = list(&client, &BY_ID).auto_pager().collect().await;
        assert!(
            matches!(
                &read[..],
                [Ok(1), Err(CallError::Decode(error)), Ok(3), Ok(4)] if error.raw_body() == odd
            ),
            "{read:?}"
        );
    }
}

#[tokio::test]
async fn a_parse_error_says_whether_the_page_or_an_item_is_broken() {
    for (page, message) in [
        (
            "{\"items\": [1,\n2 3]}",
            "could not parse the response: expected `,` or `]` at line 2 column 3",
        ),
        (
            r#"{"items": [1, 1e999]}"#,
            "could not parse an item: number out of range at line 1 column 5",
        ),
    ] {
        let (client, mock) = serving([]);
        mock.push_json(200, page);
        let error = list(&client, &BY_ID).await.expect_err("refused");
        assert_eq!(error.to_string(), message);
    }
}

#[tokio::test]
async fn a_refused_page_names_up_to_a_hundred_fields() {
    let (client, _) = serving([json!({ "items": vec!["x"; 150] })]);
    let refused = list(&client, &BY_ID).await;
    assert!(
        matches!(&refused, Err(CallError::Decode(error)) if error.invalid_fields().len() == 100),
        "{refused:?}"
    );
}

#[tokio::test]
async fn a_refused_page_says_how_to_read_its_valid_items() {
    let (client, _) = serving([json!({ "items": [1, "x"] })]);
    let refused = list(&client, &BY_ID).await.expect_err("refused");
    assert!(
        refused.to_string().contains("use auto_pager()"),
        "{refused}"
    );
}

#[test]
fn a_page_made_of_items_is_the_last() {
    let mut page: Page<_> = vec![0, 1].into();
    for item in &mut page {
        *item += 1;
    }
    assert_eq!(page, Page::from(vec![1, 2]));
    assert_ne!(page, Page::from(vec![1, 3]));
    assert!(!page.has_next_page());
    assert!(!page.is_empty() && Page::<i64>::from(Vec::new()).is_empty());
    assert_eq!(page.clone().into_auto_pager().size_hint().0, 2);
    assert_eq!(page.status(), 200);
    assert_eq!((&page).into_iter().sum::<i64>(), 3);
    assert_eq!(page.into_iter().collect::<Vec<_>>(), [1, 2]);
}

#[tokio::test]
async fn a_page_keeps_its_fields() {
    let json = json!({ "items": [1], "last": "1", "later": { "a": null } });
    let (client, _) = serving([json.clone(), json!([1])]);
    let page = list(&client, &BY_ID).await.expect("a page");
    assert_eq!(serde_json::to_value(&page).expect("JSON"), json);
    assert_eq!(page.field("items"), None);
    assert_eq!(page.field("later"), Some(json!({ "a": null })));
    assert_eq!(page.field("more"), None);
    assert_eq!(page.status(), 200);
    assert!(format!("{page:?}").contains("later"));
    assert_ne!(page, Page::from(vec![1]));
    assert!(matches!(
        list(&client, &BY_ID).await,
        Err(CallError::Decode(_))
    ));
}

#[tokio::test]
async fn a_page_keeps_the_key_that_serde_json_reserves() {
    let odd = json!({ "$serde_json::private::RawValue": "1" });
    let (client, _) = serving([json!({ "items": [], "later": odd })]);
    let page = list(&client, &BY_ID).await.expect("a page");
    assert_eq!(page.field("later"), Some(odd));
}

#[tokio::test]
async fn debug_escapes_the_fields_of_a_page_and_hides_its_secrets() {
    let (client, _) = serving([json!({ "items": [], "a\nb": 1, "access_token": "hunter2" })]);
    let page = list(&client, &BY_ID).await.expect("a page");
    let debug = format!("{page:?}");
    assert!(
        !debug.contains('\n') && !debug.contains("hunter2"),
        "{debug}"
    );
}

#[tokio::test]
async fn a_response_that_is_no_list_is_a_decode_error() {
    for json in [
        json!("text"),
        json!({ "items": "text" }),
        json!({ "items": {} }),
    ] {
        let (client, _) = serving([json]);
        let page = list(&client, &BY_ID).await;
        assert!(matches!(page, Err(CallError::Decode(_))), "{page:?}");
    }
}

#[tokio::test]
async fn a_page_lacks_its_items_only_where_the_api_allows_it() {
    const OPTIONAL: Scheme = Scheme {
        requires_items: false,
        ..BY_ID
    };
    for (scheme, json, is_page) in [
        (&BY_ID, json!({}), false),
        (&BY_ID, json!({ "items": null }), true),
        (&OPTIONAL, json!({}), true),
        (&OPTIONAL, json!({ "error": "refused" }), false),
    ] {
        let (client, _) = serving([json.clone()]);
        assert_eq!(list(&client, scheme).await.is_ok(), is_page, "{json}");
    }
}

#[tokio::test]
async fn dropping_try_next_between_pages_keeps_the_pending_cursor_request() -> Result<(), CallError>
{
    let [first, second, third] = three_pages();
    let (client, mock) = serving([first]);
    mock.push_handler(move |_, _| async move {
        tokio::task::yield_now().await;
        Ok(http::Response::new(second.to_string().into()))
    })
    .push_json(200, third.to_string());

    let mut pages = list(&client, &BY_ID).pages();
    assert_eq!(pages.try_next().await?.expect("a page").data, [1, 2]);
    assert!(pages.try_next().now_or_never().is_none());
    assert_eq!(queries(&mock), ["limit=2", "limit=2&after=2"]);

    assert_eq!(pages.try_next().await?.expect("a page").data, [3, 4]);
    assert_eq!(pages.try_next().await?.expect("a page").data, [5]);
    assert!(pages.try_next().await?.is_none());
    assert_eq!(
        queries(&mock),
        ["limit=2", "limit=2&after=2", "limit=2&after=4"]
    );
    Ok(())
}
