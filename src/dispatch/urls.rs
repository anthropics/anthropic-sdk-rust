// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

use std::borrow::Cow;

use super::redaction::{escape_controls, redacted_url};
use crate::error::{ConfigError, RequestError};

/// The longest URL from a server that is parsed, in bytes. A request's own path or URL has the same
/// limit.
pub(crate) const MAX_SERVER_URL_LEN: usize = 16 * 1024;

/// Returns the host, with the port unless it is the scheme's default.
pub(crate) fn host_of(url: &url::Url) -> String {
    match (url.host_str(), url.port()) {
        (Some(name), Some(port)) => format!("{name}:{port}"),
        (Some(name), None) => name.to_owned(),
        (None, _) => String::new(),
    }
}

pub(crate) fn is_loopback(url: &url::Url) -> bool {
    matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
}

pub(super) fn has_scheme_prefix(target: &str) -> bool {
    match target.split_once("://") {
        Some((scheme, _)) => {
            let mut chars = scheme.chars();
            chars.next().is_some_and(|c| c.is_ascii_alphabetic())
                && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        }
        None => false,
    }
}

fn is_http_url(url: &url::Url) -> bool {
    matches!(url.scheme(), "http" | "https") && url.has_host()
}

/// Returns the origin of a base URL, or `None` unless it is an absolute `http` or `https` URL.
pub(crate) fn base_origin(base_url: &str) -> Option<url::Origin> {
    let base = url::Url::parse(base_url).ok().filter(is_http_url)?;
    Some(base.origin())
}

/// Returns `true` if `http::Uri` also accepts the URL. `http::Uri` is stricter than `url::Url`
/// about hosts and length.
fn transport_accepts(url: &url::Url) -> bool {
    url.as_str().parse::<http::Uri>().is_ok()
}

/// Removes the query, the fragment and trailing slashes from a base URL, so that paths can be
/// appended. Returns the query as written.
pub(crate) fn split_off_query(base_url: &mut String) -> String {
    base_url.truncate(base_url.find('#').unwrap_or(base_url.len()));
    let query = base_url.split_off(base_url.find('?').unwrap_or(base_url.len()));
    base_url.truncate(base_url.trim_end_matches('/').len());
    // The URL parser removes tabs and newlines, so the names are compared without them.
    let query = query.trim_start_matches('?');
    query.replace(['\t', '\n', '\r'], "")
}

/// Validates the base URL and returns it without query and fragment. `source` names the setting in
/// error messages.
pub(crate) fn validate_base_url(base_url: &str, source: &str) -> Result<url::Url, ConfigError> {
    validate_base_url_with_original(base_url, source, base_url)
}

/// Validates the effective base URL and uses the original URL in redacted errors.
pub(crate) fn validate_base_url_with_original(
    base_url: &str,
    source: &str,
    original: &str,
) -> Result<url::Url, ConfigError> {
    let invalid_base = |reason: &str| {
        ConfigError::invalid_url(
            &escape_controls(redacted_url(original)),
            &format!("{source} {reason}"),
        )
    };
    let mut base = url::Url::parse(base_url)
        .ok()
        .filter(is_http_url)
        .ok_or_else(|| invalid_base("must be an absolute http:// or https:// URL"))?;
    if !transport_accepts(&base) {
        return Err(invalid_base(
            "is too long, or has a character that is not allowed in a host name (such as an unexpanded {placeholder})",
        ));
    }
    if !base.username().is_empty() || base.password().is_some() {
        return Err(invalid_base(concat!(
            "must not embed credentials (user:password@); pass them to ",
            "ClientBuilder::api_key, ClientBuilder::auth_token or ClientBuilder::default_header",
        )));
    }
    base.set_query(None);
    base.set_fragment(None);
    Ok(base)
}

/// Resolves `target`, which must not be longer than [`MAX_SERVER_URL_LEN`], against `base_url`. A
/// path is appended as a string, so that `//host/x` is not read as another host. An absolute URL
/// must have the base URL's origin.
pub(crate) fn resolve_url(base_url: &str, target: &str) -> Result<url::Url, RequestError> {
    // The target can be a link from a response.
    if target.len() > MAX_SERVER_URL_LEN {
        return Err(RequestError::invalid_url(
            &redacted_target(target),
            "the path or URL must not be longer than 16 KiB",
        ));
    }
    let origin = base_origin(base_url).ok_or_else(|| {
        RequestError::invalid_url(
            &escape_controls(redacted_url(base_url)),
            "the base URL must be an absolute http:// or https:// URL",
        )
    })?;
    if has_dot_segment(target) {
        return Err(RequestError::invalid_url(
            &redacted_target(target),
            "the path must not have a dot segment (\".\" or \"..\") or a segment that starts with \";\", \".;\" or \"..;\"",
        ));
    }
    if !has_scheme_prefix(target) {
        let base_text = base_url.strip_suffix('/').unwrap_or(base_url);
        let path = target.strip_prefix('/').unwrap_or(target);
        let joined = format!("{base_text}/{path}");
        return url::Url::parse(&joined).map_err(|_| {
            RequestError::invalid_url(
                &redacted_target(&joined),
                "the base URL and the path do not form a valid URL",
            )
        });
    }
    let url = absolute_url(target)?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(RequestError::invalid_url(
            &redacted_url(url.as_str()),
            "credentials embedded in a URL (user:password@) are never sent; pass them as a header",
        ));
    }
    if url.origin() != origin {
        return Err(RequestError::invalid_url(
            &redacted_url(url.as_str()),
            &format!(
                "the URL must have the same origin as the base URL ({})",
                origin.ascii_serialization()
            ),
        ));
    }
    Ok(url)
}

/// Parses an absolute `http` or `https` URL.
pub(super) fn absolute_url(target: &str) -> Result<url::Url, RequestError> {
    url::Url::parse(target)
        .ok()
        .filter(is_http_url)
        .ok_or_else(|| {
            RequestError::invalid_url(
                &redacted_target(target),
                "not an absolute http:// or https:// URL",
            )
        })
}

/// Returns `target` if it is an absolute URL whose origin differs from the base URL's, it is not
/// too long, and it has no userinfo and no dot segment.
pub(super) fn other_origin(base_url: &str, target: &str) -> Option<url::Url> {
    if target.len() > MAX_SERVER_URL_LEN || !has_scheme_prefix(target) || has_dot_segment(target) {
        return None;
    }
    let url = absolute_url(target).ok()?;
    let has_userinfo = !url.username().is_empty() || url.password().is_some();
    (!has_userinfo && url.origin() != base_origin(base_url)?).then_some(url)
}

/// Returns `true` if a segment is `.` or `..` (ignoring the rest from a `;` on), or starts with
/// `;`. Percent-encoded dots count, since the URL parser resolves `%2E%2E` like `..`.
fn has_dot_segment(target: &str) -> bool {
    // The URL parser trims leading and trailing spaces and control characters.
    let target = target.trim_matches(|c| c <= ' ');
    let path = target.split(['?', '#']).next().unwrap_or_default();
    path.split(['/', '\\']).any(|segment| {
        // The URL parser removes tabs and newlines.
        let mut segment = Cow::from(segment);
        if segment.contains(['\t', '\n', '\r']) {
            segment = segment.replace(['\t', '\n', '\r'], "").into();
        }
        let segment = percent_encoding::percent_decode_str(&segment).decode_utf8_lossy();
        !segment.is_empty() && matches!(segment.split(';').next(), Some("" | "." | ".."))
    })
}

/// Removes the parts of a path or URL that can hold a secret, and escapes control characters.
pub(crate) fn redacted_target(target: &str) -> String {
    if target.len() > MAX_SERVER_URL_LEN {
        return redacted_url(target);
    }
    let trimmed = target.trim_start_matches(|c| c <= ' ');
    let shown = if has_scheme_prefix(trimmed) || trimmed.starts_with("//") {
        redacted_url(trimmed)
    } else {
        let end = target.find(['?', '#']).unwrap_or(target.len());
        target[..end].to_owned()
    };
    escape_controls(shown)
}
