// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

//! What this API needs beyond the generated request handling: a check that rejects a
//! non-streaming message request whose `max_tokens` is too high.

use crate::{
    error::RequestError,
    telemetry::{Reply, Request},
};

/// Pairs of a header name and a value. When an access token (not an API key) from the client's
/// token source is sent, the value is added to the header's comma-separated list, unless the call
/// removed that header. The header has to be one whose entries add up.
pub(super) const TOKEN_LIST_HEADERS: &[(&str, &str)] = &[("anthropic-beta", "oauth-2025-04-20")];

/// The largest `max_tokens` that is sent without streaming, the same cut-off as in our other SDKs.
const MAX_NONSTREAMING_TOKENS: i64 = 21_333;

/// Lower cut-offs for these models.
const MODEL_NONSTREAMING_TOKENS: &[(&str, i64)] = &[
    ("claude-opus-4@20250514", 8192),
    ("anthropic.claude-opus-4-1-20250805-v1:0", 8192),
    ("claude-opus-4-1@20250805", 8192),
];

/// Fails if `max_tokens` of a request to create a message is too high. The check is skipped if `timeout`
/// is set (see `chosen_timeout`), or if the request asks for a stream.
pub(super) fn check(
    request: &Request<'_>,
    timeout: Option<std::time::Duration>,
) -> Result<(), RequestError> {
    if request.operation.reply != Reply::Message || request.event_stream || timeout.is_some() {
        return Ok(());
    }
    let body = request.first_fields(&["model", "max_tokens"]);
    let model = body["model"].as_str().unwrap_or_default();
    let max_tokens = body["max_tokens"].as_i64().unwrap_or_default();
    // `stream` is usually absent, so looking for it reads the whole body.
    if is_long(model, max_tokens) && request.first_fields(&["stream"])["stream"] != true {
        return Err(RequestError::streaming_required(
            "streaming is required for operations that may take longer than 10 minutes; stream the reply, for example with `messages().create_stream(params).accumulate()`, or set `timeout` on the call or the client to allow a longer wait",
        ));
    }
    Ok(())
}

fn is_long(model: &str, max_tokens: i64) -> bool {
    max_tokens > MAX_NONSTREAMING_TOKENS
        || MODEL_NONSTREAMING_TOKENS
            .iter()
            .any(|(known, cap)| *known == model && max_tokens > *cap)
}
