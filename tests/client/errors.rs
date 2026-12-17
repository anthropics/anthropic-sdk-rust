// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

//! Errors of the API, of gateways and of connections.

use anthropic::{ApiError, HeaderMap, StatusCode, StreamError, transport::http};
use serde_json::json;

use crate::{client::client, common::messages::params};

fn error(status: u16, headers: &[(&'static str, &str)], body: impl ToString) -> ApiError {
    let headers = headers
        .iter()
        .map(|(name, value)| {
            let name = http::HeaderName::from_static(name);
            (name, value.parse().unwrap())
        })
        .collect::<HeaderMap>();
    ApiError::new(
        http::Method::GET,
        &http::Uri::from_static("/x"),
        StatusCode::from_u16(status).unwrap(),
        headers,
        body.to_string(),
    )
}

fn type_of(error: &ApiError) -> Option<&str> {
    error.error_type().map(|error_type| error_type.as_str())
}

#[tokio::test]
async fn the_type_of_an_error_without_status_and_code_decides_its_kind() {
    for (field, error_type, status, retryable) in [
        ("type", "invalid_request_error", 400, false),
        ("type", "authentication_error", 401, false),
        ("type", "billing_error", 402, false),
        ("type", "permission_error", 403, false),
        ("type", "not_found_error", 404, false),
        ("type", "conflict_error", 409, false),
        ("type", "memory_precondition_failed_error", 409, false),
        ("type", "memory_path_conflict_error", 409, false),
        ("type", "request_too_large", 413, false),
        ("type", "rate_limit_error", 429, true),
        ("type", "api_error", 500, true),
        ("type", "timeout_error", 504, true),
        ("type", "overloaded_error", 529, true),
        // AWS
        ("type", "validationException", 400, false),
        ("type", "accessDeniedException", 403, false),
        ("type", "throttlingException", 429, true),
        ("type", "internalServerException", 500, true),
        ("type", "modelStreamErrorException", 424, true),
        ("type", "serviceUnavailableException", 503, true),
        ("type", "modelTimeoutException", 408, true),
        // Google
        ("status", "INVALID_ARGUMENT", 400, false),
        ("status", "UNAUTHENTICATED", 401, false),
        ("status", "PERMISSION_DENIED", 403, false),
        ("status", "NOT_FOUND", 404, false),
        ("status", "RESOURCE_EXHAUSTED", 429, true),
        ("status", "INTERNAL", 500, true),
        ("status", "UNAVAILABLE", 503, true),
        ("status", "DEADLINE_EXCEEDED", 504, true),
    ] {
        let (client, mock) = client();
        mock.push_events([("error", json!({ "error": { field: error_type } }))]);
        let mut stream = client.messages().create_stream(params()).await.unwrap();
        let Err(StreamError::Event(event)) = stream.try_next().await else {
            panic!("not an error event: {error_type}");
        };
        let with_status = error(status, &[], "");
        assert_eq!(
            (event.kind(), event.is_retryable()),
            (with_status.kind(), retryable),
            "{error_type}"
        );
        assert_eq!(
            (event.is_client_error(), event.is_server_error()),
            (with_status.is_client_error(), with_status.is_server_error()),
            "{error_type}"
        );
    }
}

#[test]
fn an_error_of_aws_is_read() {
    let headers = [
        ("x-amzn-errortype", "ThrottlingException:http://x"),
        ("x-amzn-requestid", "aws-1"),
    ];
    for field in ["message", "Message"] {
        let aws = error(429, &headers, json!({ field: "slow down" }));
        assert_eq!(aws.message(), Some("slow down"));
        assert_eq!(aws.request_id(), Some("aws-1"));
        assert_eq!(type_of(&aws), Some("ThrottlingException"));
    }
}

#[test]
fn an_error_of_google_is_read_also_inside_a_list() {
    let body = json!({ "error": { "code": 403, "message": "no", "status": "PERMISSION_DENIED" } });
    for body in [body.clone(), json!([body])] {
        let google = error(403, &[], body);
        assert_eq!(google.message(), Some("no"));
        assert_eq!(type_of(&google), Some("PERMISSION_DENIED"));
    }
}

#[test]
fn the_request_id_of_azure_is_read() {
    let azure = error(401, &[("apim-request-id", "azure-1")], "{}");
    assert_eq!(azure.request_id(), Some("azure-1"));
}

#[test]
fn the_fields_of_the_api_win_over_those_of_a_gateway() {
    let headers = [
        ("x-amzn-errortype", "ValidationException"),
        ("x-amzn-requestid", "aws-1"),
        ("request-id", "req_1"),
    ];
    let body = json!({
        "error": { "type": "invalid_request_error", "message": "no" },
        "message": "of the gateway",
    });
    let both = error(400, &headers, body);
    assert_eq!(both.message(), Some("no"));
    assert_eq!(both.request_id(), Some("req_1"));
    assert_eq!(type_of(&both), Some("invalid_request_error"));
}

#[test]
fn a_request_id_in_the_body_wins_over_the_header_of_a_gateway() {
    for header in ["apim-request-id", "x-amzn-requestid"] {
        let body = json!({ "request_id": "req_1" });
        let both = error(400, &[(header, "gateway-1")], body);
        assert_eq!(both.request_id(), Some("req_1"), "{header}");
    }
}

#[tokio::test]
async fn a_successful_response_without_a_request_id_has_that_of_the_gateway() {
    let (client, mock) = client();
    for header in ["apim-request-id", "x-amzn-requestid"] {
        let gateway = http::Response::builder().header(header, "gateway-1");
        mock.push_response(gateway.body("{}").unwrap());
        let both = http::Response::builder().header(header, "gateway-1");
        mock.push_response(both.header("request-id", "req_1").body("{}").unwrap());
        for id in ["gateway-1", "req_1"] {
            let response = client.messages().create(params()).raw().await.unwrap();
            assert_eq!(response.request_id(), Some(id), "{header}");
        }
    }
}
