// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

//! Everything between a [`Call`](crate::Call) and the transport: building the request, retries,
//! redirects and timeouts.
//!
//! A call goes through these steps. Start reading at `Client::exchange`.
//!
//! 1. A generated method fills a [`RequestParts`] (`request`, `params`).
//! 2. `Client::exchange` runs the attempts of the call under its total timeout, and decides after
//!    each one whether to retry (`exchange`, `retries`).
//! 3. Each attempt builds an `Outgoing`, the request with its final URL and headers (`outgoing`,
//!    `headers`, `urls`, `body`), and adds an access token if the client has a token source
//!    (`tokens`).
//! 4. The attempt passes through the middleware, if there is any, to the transport, and follows
//!    redirects (`attempt`, `redirects`).
//!
//! The steps pass facts about the request along as extensions of the response: `Sent`,
//! `HasReadTimeout`, `MaxEventSize` and `LenientResponse`.

mod attempt;
mod body;
mod credentials;
mod custom;
mod exchange;
mod headers;
mod missing_credential;
mod outgoing;
mod param_style;
pub(crate) mod params;
mod redaction;
mod redirects;
mod request;
mod retries;
#[cfg(test)]
mod tests;
mod tokens;
mod urls;

pub(crate) use attempt::Sender;
pub(crate) use body::RequestBody;
pub(crate) use credentials::{CREDENTIAL_HEADERS, carries_credentials};
pub(crate) use headers::{
    DefaultHeaders, HELPER_HEADER, add_to_header, header_name, header_str, header_strings,
    is_additive_header, json_text, lossy_str, lossy_string, request_id, request_id_or, set_header,
    validate_header,
};
pub(crate) use outgoing::{Outgoing, Target, query_without};
#[cfg(test)]
pub(crate) use param_style::ListStyle;
pub(crate) use param_style::{FORM_STYLE, ParamStyle};
pub(crate) use params::path_segment;
pub(crate) use redaction::{
    escape_controls, escape_controls_within, headers_redacted, mark_unknown_sensitive, must_escape,
    names_redacted, overrides_redacted, redacted_url,
};
#[allow(unused_imports, reason = "only helpers use it")]
pub(crate) use request::Qualifiers;
pub(crate) use request::{RequestParts, StreamKind};
#[allow(unused_imports, reason = "only helpers use it")]
pub(crate) use retries::backoff;
pub(crate) use retries::{server_delay, should_retry};
pub(crate) use tokens::names_credentials;
#[cfg(feature = "vertex-no-google-auth")]
pub(crate) use urls::validate_base_url_with_original;
pub(crate) use urls::{
    base_origin, host_of, is_loopback, redacted_target, resolve_url, split_off_query,
    validate_base_url,
};
