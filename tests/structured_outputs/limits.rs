// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

//! The ranges and lengths that `messages().parse()` checks.

use std::fmt::{Debug, Display};

use anthropic::transport::mock::MockHttpClient;
use schemars::JsonSchema;
use serde::de::DeserializeOwned;

use super::*;

#[derive(Debug, PartialEq, Deserialize, JsonSchema)]
struct Trip {
    #[schemars(range(min = 1, max = 30))]
    nights: Option<u32>,
    #[schemars(length(min = 2, max = 4))]
    name: Option<String>,
    #[schemars(range(max = 9_007_199_254_740_992_u64))]
    id: Option<u64>,
    #[schemars(extend("exclusiveMinimum" = 0, "exclusiveMaximum" = 1))]
    rating: Option<f64>,
    #[schemars(length(min = 1, max = 2))]
    stops: Option<Vec<Stop>>,
    start: Option<(String, Stop)>,
}

#[derive(Debug, PartialEq, Deserialize, JsonSchema)]
#[serde(tag = "kind")]
enum Stop {
    Park {
        #[schemars(range(max = 5))]
        hours: u32,
    },
    City {
        hours: u32,
        trip: Option<Box<Trip>>,
    },
}

#[derive(Debug, PartialEq, Deserialize, JsonSchema)]
#[serde(untagged)]
enum Count {
    Few(#[schemars(range(max = 5))] u32),
    Many(u32),
    Named {
        #[schemars(range(max = 5))]
        count: u32,
    },
}

#[derive(Debug, PartialEq, Deserialize, JsonSchema)]
#[serde(untagged)]
enum Wrapped {
    Named {
        #[serde(alias = "old")]
        new: u32,
    },
    Wrapped(Box<Wrapped>),
}

/// A list of objects, whose only limits are behind a reference.
#[derive(Debug, PartialEq, Deserialize, JsonSchema)]
struct Route(Vec<Leg>);

#[derive(Debug, PartialEq, Deserialize, JsonSchema)]
struct Leg {
    #[serde(flatten)]
    place: Place,
    next: Option<Box<Leg>>,
}

#[derive(Debug, PartialEq, Deserialize, JsonSchema)]
struct Place {
    #[schemars(length(max = 4))]
    name: String,
}

#[derive(Debug, PartialEq, Deserialize, JsonSchema)]
struct Ranged {
    #[schemars(range(min = 0))]
    cents: i64,
}

#[derive(Debug, PartialEq, Deserialize, JsonSchema)]
struct Unsigned {
    #[schemars(with = "u32")]
    cents: i64,
}

#[derive(Debug, PartialEq, Deserialize, JsonSchema)]
#[serde(untagged)]
enum Choice {
    First(WrappedCount),
    Second(WrappedLabel),
}

#[derive(Debug, PartialEq, Deserialize, JsonSchema)]
struct WrappedCount(LimitedCount);

#[derive(Debug, PartialEq, Deserialize, JsonSchema)]
struct LimitedCount {
    #[schemars(range(max = 5))]
    count: u32,
}

#[derive(Debug, PartialEq, Deserialize, JsonSchema)]
struct WrappedLabel(Label);

#[derive(Debug, PartialEq, Deserialize, JsonSchema)]
struct Label {
    label: String,
}

#[derive(Debug, PartialEq, Deserialize, JsonSchema)]
#[schemars(extend("allOf" = [{ "properties": { "count": { "maximum": 5 } } }]))]
struct Combined {
    count: u32,
}

/// Parses an output that matches its type, apart from the limits.
async fn parse<T>(output: impl Display) -> Result<T, String>
where
    T: DeserializeOwned + JsonSchema + Debug + PartialEq,
{
    let output = output.to_string();
    let message = message("end_turn", [text_block(&output)]);
    assert!(message.parse_output::<T>().is_ok());
    parse_stopped("end_turn", &output).await
}

/// Parses the output with the stable and the beta method, which have to agree.
async fn parse_stopped<T>(stop_reason: &str, output: &str) -> Result<T, String>
where
    T: DeserializeOwned + JsonSchema + Debug + PartialEq,
{
    let mock = MockHttpClient::new();
    let reply = reply("msg_1", stop_reason, [text_block(output)]);
    mock.push_json(200, reply.clone()).push_json(200, reply);
    let stable = mock.client().messages().parse::<T>(params()).await.unwrap();
    let beta = mock.client().beta().messages();
    let beta = beta.parse::<T>(beta_params()).await.unwrap();

    let output = stable.parsed_output.map_err(|error| error.to_string());
    assert_eq!(
        beta.parsed_output.map_err(|error| error.to_string()),
        output
    );
    output
}

#[tokio::test]
async fn an_output_that_breaks_a_limit_is_an_error() {
    let park = json!({ "kind": "Park", "hours": 6 });
    let trip = json!({ "kind": "City", "hours": 6, "trip": { "nights": 31 } });
    for (output, error) in [
        (
            json!({ "nights": 31 }),
            "`nights` must be at most 30, not 31",
        ),
        (json!({ "nights": 0 }), "`nights` must be at least 1, not 0"),
        (
            json!({ "name": "\u{1f375}" }),
            "`name` must have a length of at least 2, not 1",
        ),
        (
            json!({ "name": "Paris" }),
            "`name` must have a length of at most 4, not 5",
        ),
        // As an `f64`, this number is equal to its limit.
        (
            json!({ "id": 9_007_199_254_740_993_u64 }),
            "`id` must be at most 9007199254740992, not 9007199254740993",
        ),
        (
            json!({ "rating": 0.0 }),
            "`rating` must be more than 0, not 0.0",
        ),
        (
            json!({ "rating": 1.0 }),
            "`rating` must be less than 1, not 1.0",
        ),
        (
            json!({ "stops": [] }),
            "`stops` must have a length of at least 1, not 0",
        ),
        (
            json!({ "stops": [trip, trip, trip] }),
            "`stops` must have a length of at most 2, not 3",
        ),
        (
            json!({ "stops": [trip] }),
            "`stops[0].trip.nights` must be at most 30, not 31",
        ),
        (
            json!({ "start": ["noon", park] }),
            "`start[1].hours` must be at most 5, not 6",
        ),
    ] {
        assert_eq!(
            parse::<Trip>(&output).await,
            Err(format!("could not parse the structured output: {error}"))
        );
    }
}

#[tokio::test]
async fn a_refusal_or_an_unfinished_answer_is_not_checked() {
    for (stop_reason, expected) in [
        ("refusal", "the model refused to answer"),
        (
            "max_tokens",
            "the model stopped without a complete output (stop reason: max_tokens)",
        ),
    ] {
        let trip = parse_stopped::<Trip>(stop_reason, r#"{"nights": 31}"#).await;
        assert_eq!(trip, Err(expected.into()));
    }
}

#[tokio::test]
async fn with_a_new_stop_reason_an_output_that_breaks_a_limit_is_unfinished() {
    let trip = parse_stopped::<Trip>("added_later", r#"{"nights": 30}"#).await;
    assert_eq!(trip.unwrap().nights, Some(30));
    let trip = parse_stopped::<Trip>("added_later", r#"{"nights": 31}"#).await;
    assert!(trip.unwrap_err().ends_with("(stop reason: added_later)"));
}

#[tokio::test]
async fn an_output_within_the_limits_is_accepted() {
    let city = json!({ "kind": "City", "hours": 99, "trip": { "nights": 1 } });
    for output in [
        json!({}),
        json!({ "nights": null, "name": null, "stops": null }),
        json!({ "nights": 30, "rating": 0.5 }),
        json!({ "name": "\u{1f375}\u{1f375}\u{1f375}\u{1f375}" }),
        json!({ "id": 9_007_199_254_740_992_u64 }),
        json!({ "stops": [city], "start": ["noon", city] }),
        json!({ "nights": 1, "unknown": { "nights": 31 } }),
    ] {
        let trip = parse::<Trip>(&output).await;
        assert!(trip.is_ok(), "{output}: {trip:?}");
    }
}

#[tokio::test]
async fn a_limit_behind_a_reference_is_checked() {
    let route = json!([{ "name": "Rome", "next": { "name": "Paris" } }]);
    let error = parse::<Route>(&route).await.unwrap_err();
    assert!(error.ends_with("`[0].next.name` must have a length of at most 4, not 5"));
}

#[tokio::test]
async fn a_minimum_of_0_is_checked_unless_the_schema_is_unsigned() {
    let output = json!({ "cents": -5 });
    let error = parse::<Ranged>(&output).await.unwrap_err();
    assert!(error.ends_with("`cents` must be at least 0, not -5"));
    assert_eq!(parse(&output).await, Ok(Unsigned { cents: -5 }));
}

#[tokio::test]
async fn an_enum_is_checked_only_if_one_variant_may_fit() {
    assert_eq!(parse(99).await, Ok(Count::Few(99)));
    let named = parse::<Count>(json!({ "count": 99 })).await;
    assert!(named.unwrap_err().ends_with("at most 5, not 99"));
}

#[tokio::test]
async fn a_type_that_wraps_itself_does_not_overflow_the_stack() {
    let output = parse(json!({ "old": 1 })).await;
    assert_eq!(output, Ok(Wrapped::Named { new: 1 }));
}

#[tokio::test]
async fn an_untagged_enum_checks_limits_behind_chained_references() {
    let error = parse::<Choice>(json!({ "count": 99 })).await.unwrap_err();
    assert!(error.ends_with("`count` must be at most 5, not 99"));
    assert_eq!(
        parse(json!({ "count": 5 })).await,
        Ok(Choice::First(WrappedCount(LimitedCount { count: 5 })))
    );
    assert_eq!(
        parse(json!({ "label": "ok" })).await,
        Ok(Choice::Second(WrappedLabel(Label { label: "ok".into() })))
    );
}

#[tokio::test]
async fn a_limit_in_all_of_is_checked() {
    let error = parse::<Combined>(json!({ "count": 6 })).await.unwrap_err();
    assert!(error.ends_with("`count` must be at most 5, not 6"));
    assert_eq!(
        parse(json!({ "count": 5 })).await,
        Ok(Combined { count: 5 })
    );
}

#[tokio::test]
async fn a_field_that_the_type_does_not_have_is_skipped() {
    let trip = parse::<Trip>(r#"{"nights": 30, "unknown": 1e999}"#).await;
    assert_eq!(trip.unwrap().nights, Some(30));
}
