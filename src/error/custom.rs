// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

//! Error formats of the API and of the cloud gateways in front of it.

use std::time::Duration;

use serde_json::Value;

use crate::types::shared::ErrorType;

/// Headers that can contain the request id if the standard request id header is missing.
pub(crate) const REQUEST_ID_HEADERS: &[&str] = &["apim-request-id", "x-amzn-requestid"];

/// The status implied by an error type, for errors without a status, such as stream events.
pub(super) fn status_of(error_type: &ErrorType) -> Option<u16> {
    match error_type {
        ErrorType::InvalidRequest => Some(400),
        ErrorType::Authentication => Some(401),
        ErrorType::Billing => Some(402),
        ErrorType::Permission => Some(403),
        ErrorType::NotFound => Some(404),
        ErrorType::Conflict
        | ErrorType::MemoryPreconditionFailed
        | ErrorType::MemoryPathConflict => Some(409),
        ErrorType::RateLimit => Some(429),
        ErrorType::Api => Some(500),
        ErrorType::Timeout => Some(504),
        ErrorType::Overloaded => Some(529),
        // `ErrorType` has no variant for these values. Most are names that gateways use.
        other => match other.as_str() {
            "validationException" | "INVALID_ARGUMENT" => Some(400),
            "UNAUTHENTICATED" => Some(401),
            "accessDeniedException" | "PERMISSION_DENIED" => Some(403),
            "NOT_FOUND" => Some(404),
            "modelTimeoutException" => Some(408),
            "request_too_large" => Some(413),
            "modelStreamErrorException" => Some(424),
            "throttlingException" | "RESOURCE_EXHAUSTED" => Some(429),
            "internalServerException" | "INTERNAL" => Some(500),
            "serviceUnavailableException" | "UNAVAILABLE" => Some(503),
            "DEADLINE_EXCEEDED" => Some(504),
            _ => None,
        },
    }
}

/// The error type in a gateway's format: the `x-amzn-errortype` header on AWS, or `error.status`
/// in the body on Google.
pub(super) fn gateway_error_type<'a>(
    headers: &'a http::HeaderMap,
    body: &'a Value,
) -> Option<&'a str> {
    match crate::dispatch::header_str(headers, "x-amzn-errortype") {
        Some(named) => named.split(':').next(),
        None => google_error(body)["status"].as_str(),
    }
}

/// The error message in a gateway's format.
pub(super) fn gateway_message(body: &Value) -> Option<&str> {
    body["message"]
        .as_str()
        .or(body["Message"].as_str())
        .or(google_error(body)["message"].as_str())
}

/// The retry delay given in the body, for errors without a retry header, such as stream events.
pub(super) fn delay_in_body(_body: &Value) -> Option<Duration> {
    None
}

/// Google wraps the error of a streaming method in a list.
fn google_error(body: &Value) -> &Value {
    &body.get(0).unwrap_or(body)["error"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "a tripwire: ./scripts/tripwires runs it"]
    fn tripwire_every_error_type_implies_a_status() {
        let missing: Vec<_> = ErrorType::values()
            .iter()
            .filter(|value| status_of(&ErrorType::from_raw(value)).is_none())
            .collect();
        assert!(
            missing.is_empty(),
            "ErrorType has values without a status: {missing:?}; add them to `status_of`"
        );
    }
}
