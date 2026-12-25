// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

use std::borrow::Cow;

use opentelemetry::{Array, KeyValue, StringValue};
use serde_json::Value;

use super::{Operation, Reply, Request, message::token_sums};
use crate::{CallError, error::Part};

pub(super) const SCOPE: &str = "com.anthropic.sdk.rust";

pub(super) const CLIENT: &[(&str, &str)] = &[("gen_ai.provider.name", "anthropic")];

const RESPONSE_HEADERS: &[(&str, &str)] = &[
    ("anthropic.request.id", "request-id"),
    ("anthropic.organization.id", "anthropic-organization-id"),
    ("anthropic.workspace.id", "anthropic-workspace-id"),
];

/// Query parameters whose values are recorded only with `ContentMode::Content`. The list applies
/// to every endpoint.
const CONTENT_QUERY: &[&str] = &["email", "path_prefix", "expected_content_sha256"];

/// The value of `error.type` when nothing more specific is known.
pub(super) const CLIENT_ERROR: &str = "client_error";

/// Which span attributes are set for one operation, and where their values come from.
pub(crate) struct Table {
    constants: fn() -> Vec<KeyValue>,
    request: &'static [Field],
    request_headers: &'static [Header],
    /// The name of the attribute that is set to `true` for a streaming call.
    stream: Option<&'static str>,
    pub(crate) response: &'static [Field],
    pub(super) response_sums: Option<ResponseSums>,
}

impl Table {
    const EMPTY: Self = Self {
        constants: Vec::new,
        request: &[],
        request_headers: &[],
        stream: None,
        response: &[],
        response_sums: None,
    };

    #[allow(clippy::match_same_arms, clippy::too_many_lines)] // a table
    pub(crate) fn of(operation: &Operation) -> &'static Self {
        match operation.name {
            "anthropic.messages.create" => {
                &const {
                    Self {
                        constants: || vec![KeyValue::new("gen_ai.operation.name", "chat")],
                        request: &[
                            Field::new("gen_ai.request.model", &["model"], Kind::String),
                            Field::new("gen_ai.request.max_tokens", &["max_tokens"], Kind::Integer),
                            Field::new(
                                "gen_ai.request.reasoning.level",
                                &["output_config", "effort"],
                                Kind::String,
                            ),
                            Field::new(
                                "gen_ai.output.type",
                                &["output_config", "format", "type"],
                                Kind::OutputFormat,
                            ),
                            Field::new(
                                "gen_ai.output.type",
                                &["output_format", "type"],
                                Kind::OutputFormat,
                            ),
                            Field::new(
                                "anthropic.request.service_tier",
                                &["service_tier"],
                                Kind::String,
                            ),
                            Field::new(
                                "anthropic.thinking.type",
                                &["thinking", "type"],
                                Kind::String,
                            ),
                            Field::new(
                                "anthropic.thinking.budget_tokens",
                                &["thinking", "budget_tokens"],
                                Kind::Integer,
                            ),
                        ],
                        request_headers: &[Header {
                            key: "anthropic.beta",
                            name: "anthropic-beta",
                            is_list: true,
                        }],
                        stream: Some("gen_ai.request.stream"),
                        response: &[
                            Field::new("gen_ai.response.id", &["id"], Kind::String),
                            Field::new("gen_ai.response.model", &["model"], Kind::String),
                            Field::new(
                                "anthropic.response.service_tier",
                                &["usage", "service_tier"],
                                Kind::String,
                            ),
                            Field::new(
                                "gen_ai.usage.reasoning.output_tokens",
                                &["usage", "output_tokens_details", "thinking_tokens"],
                                Kind::Integer,
                            ),
                            Field::new(
                                "anthropic.message.stop_reason",
                                &["stop_reason"],
                                Kind::String,
                            ),
                            Field::new(
                                "anthropic.message.stop_details.category",
                                &["stop_details", "category"],
                                Kind::String,
                            ),
                        ],
                        response_sums: Some(ResponseSums {
                            over: &["usage", "iterations"],
                            types: &["message", "fallback_message"],
                            otherwise: &["usage"],
                            attributes: &[
                                (
                                    "gen_ai.usage.input_tokens",
                                    &[
                                        &["input_tokens"],
                                        &["cache_read_input_tokens"],
                                        &["cache_creation_input_tokens"],
                                    ],
                                ),
                                ("gen_ai.usage.output_tokens", &[&["output_tokens"]]),
                                (
                                    "gen_ai.usage.cache_read.input_tokens",
                                    &[&["cache_read_input_tokens"]],
                                ),
                                (
                                    "gen_ai.usage.cache_write.input_tokens",
                                    &[&["cache_creation_input_tokens"]],
                                ),
                                (
                                    "anthropic.usage.cache_creation.ephemeral_5m_input_tokens",
                                    &[&["cache_creation", "ephemeral_5m_input_tokens"]],
                                ),
                                (
                                    "anthropic.usage.cache_creation.ephemeral_1h_input_tokens",
                                    &[&["cache_creation", "ephemeral_1h_input_tokens"]],
                                ),
                            ],
                        }),
                    }
                }
            }
            "anthropic.messages.count_tokens" => {
                &const {
                    Self {
                        constants: Vec::new,
                        request: &[Field::new("gen_ai.request.model", &["model"], Kind::String)],
                        request_headers: &[],
                        stream: None,
                        response: &[Field::new(
                            "anthropic.message.count_tokens.input_tokens",
                            &["input_tokens"],
                            Kind::Integer,
                        )],
                        response_sums: None,
                    }
                }
            }
            "anthropic.sessions.create" => {
                &const {
                    Self {
                        constants: Vec::new,
                        request: &[
                            Field::new(
                                "anthropic.session.environment.id",
                                &["environment_id"],
                                Kind::String,
                            ),
                            // The agent is either an id or an object that has one.
                            Field::new("gen_ai.agent.id", &["agent"], Kind::String),
                            Field::new("gen_ai.agent.id", &["agent", "id"], Kind::String),
                        ],
                        request_headers: &[],
                        stream: None,
                        response: &[
                            Field::new("gen_ai.agent.name", &["agent", "name"], Kind::String),
                            Field::new(
                                "gen_ai.request.model",
                                &["agent", "model", "id"],
                                Kind::String,
                            ),
                        ],
                        response_sums: None,
                    }
                }
            }
            _ => &Self::EMPTY,
        }
    }
}

pub(crate) struct Field {
    key: &'static str,
    pub(super) path: &'static [&'static str],
    kind: Kind,
}

/// Attributes that are sums over the entries of the list at `over` whose `type` is in `types`. If
/// there is no such entry, the object at `otherwise` is the only entry.
pub(super) struct ResponseSums {
    over: Path,
    types: &'static [&'static str],
    otherwise: Path,
    attributes: &'static [(&'static str, &'static [Path])],
}

type Path = &'static [&'static str];

struct Header {
    key: &'static str,
    name: &'static str,
    is_list: bool,
}

#[derive(Clone, Copy)]
enum Kind {
    String,
    Integer,
    /// The type of an output format, of which only `json_schema` is recorded, as `json`.
    OutputFormat,
}

pub(super) fn server(base_url: &str) -> Vec<KeyValue> {
    let Ok(url) = url::Url::parse(base_url) else {
        return Vec::new();
    };
    let address = url
        .host_str()
        .map(|host| KeyValue::new("server.address", host.trim_matches(['[', ']']).to_owned()));
    let port = url
        .port_or_known_default()
        .map(|port| KeyValue::new("server.port", i64::from(port)));
    address.into_iter().chain(port).collect()
}

pub(super) fn of_request(request: &Request<'_>) -> Vec<KeyValue> {
    let operation = request.operation;
    let table = Table::of(operation);
    let mut attributes = vec![
        KeyValue::new("http.request.method", request.method.to_string()),
        KeyValue::new("http.route", operation.route),
    ];
    let ids = path_ids(operation, request.path);
    let mut ids_in_path = ids.iter();
    let thread = ids_in_path.find(|id| id.key.as_str() == "anthropic.session.thread.id");
    if let Some(id) = request.conversation_id {
        attributes.push(KeyValue::new("gen_ai.conversation.id", id.to_owned()));
    } else if let Some(thread) = thread {
        let id = thread.value.clone();
        attributes.push(KeyValue::new("gen_ai.conversation.id", id));
    }
    attributes.extend(ids);
    if let Some(size) = request.batch_size {
        attributes.push(KeyValue::new("anthropic.message.batch.request_count", size));
    }
    attributes.extend((table.constants)());
    if !table.request.is_empty() {
        attributes.extend(fields(table.request, request.body()));
    }
    if !table.request_headers.is_empty() {
        let headers = (request.headers)();
        for header in table.request_headers {
            attributes.extend(header.read(&headers));
        }
    }
    if let Some(key) = table.stream
        && request.event_stream
    {
        attributes.push(KeyValue::new(key, true));
    }
    attributes
}

/// Only the query parameters that the operation declares are recorded. `url.query` and `url.full`
/// are omitted if `content` is false and such a parameter is listed in `CONTENT_QUERY` or in the
/// operation's `content_query`.
pub(super) fn of_url(url: &url::Url, operation: &Operation, content: bool) -> Vec<KeyValue> {
    let mut attributes = vec![
        KeyValue::new("url.scheme", url.scheme().to_owned()),
        KeyValue::new("url.path", url.path().to_owned()),
    ];
    let (pairs, names): (Vec<_>, Vec<_>) = url
        .query()
        .unwrap_or_default()
        .split('&')
        .filter_map(|pair| Some((pair, defined_name(pair, operation.query)?)))
        .unzip();
    let is_content = |name| CONTENT_QUERY.contains(name) || operation.content_query.contains(name);
    if !content && names.iter().any(is_content) {
        return attributes;
    }
    let mut full = format!("{}{}", url.origin().ascii_serialization(), url.path());
    let query = pairs.join("&");
    if !query.is_empty() {
        full.push('?');
        full.push_str(&query);
        attributes.push(KeyValue::new("url.query", query));
    }
    attributes.push(KeyValue::new("url.full", full));
    attributes
}

pub(super) fn of_head(status: http::StatusCode, headers: &http::HeaderMap) -> Vec<KeyValue> {
    let status = KeyValue::new("http.response.status_code", i64::from(status.as_u16()));
    let headers = RESPONSE_HEADERS.iter().filter_map(|&(key, header)| {
        let value =
            crate::dispatch::header_str(headers, header).filter(|value| !value.is_empty())?;
        Some(KeyValue::new(key, value.to_owned()))
    });
    std::iter::once(status).chain(headers).collect()
}

pub(crate) fn of_reply(operation: &Operation, body: &Value) -> Vec<KeyValue> {
    let table = Table::of(operation);
    let mut attributes: Vec<_> = fields(table.response, body).collect();
    if let Some(sums) = &table.response_sums {
        attributes.extend(sums.read(body));
    }
    if operation.reply == Reply::Message {
        // `response_sums` already has the input tokens.
        let sums = token_sums(&body["usage"]).into_iter();
        attributes.extend(sums.filter(|sum| sum.key.as_str() != "gen_ai.usage.input_tokens"));
    }
    attributes
}

pub(super) fn created_id(operation: &Operation, body: &Value) -> Option<KeyValue> {
    let (key, field) = operation.created_id?;
    Some(KeyValue::new(key, body.get(field)?.as_str()?.to_owned()))
}

pub(super) fn reads_request_field(operation: &Operation, name: &str) -> bool {
    Table::of(operation)
        .request
        .iter()
        .any(|field| field.is_in(name))
}

pub(super) fn reads_reply_field(operation: &Operation, name: &str) -> bool {
    operation.created_id.is_some_and(|(_, field)| field == name)
        || Table::of(operation)
            .response
            .iter()
            .any(|field| field.is_in(name))
        || Table::of(operation)
            .response_sums
            .as_ref()
            .is_some_and(|sums| sums.is_in(name))
}

pub(super) fn error_type(error: &CallError) -> Cow<'static, str> {
    match error.part() {
        Part::Timeout(_) => "client_timeout_error".into(),
        Part::Connection(_) => "connection_error".into(),
        Part::Event(error) => {
            error_type_in_body(error.raw_body()).map_or(CLIENT_ERROR.into(), Cow::Owned)
        }
        Part::Api(error) => error_type_in_body(error.raw_body())
            .or_else(|| Some(error.error_status()?.as_str().to_owned()))
            .map_or(CLIENT_ERROR.into(), Cow::Owned),
        _ => CLIENT_ERROR.into(),
    }
}

/// Returns the error type from a body in the API's own format. Unlike `ApiError::error_type`, it
/// ignores the formats of gateways in front of the API.
fn error_type_in_body(body: &str) -> Option<String> {
    let json: Value = crate::wire::from_str(body).ok()?;
    let error_type = json["error"]["type"].as_str()?;
    (!error_type.is_empty()).then(|| error_type.to_owned())
}

/// Returns the values of the path parameters, or an empty list if `path` does not match the route.
/// Segments are compared from the end, because `path` can be a whole URL for a list's later pages.
fn path_ids(operation: &Operation, path: &str) -> Vec<KeyValue> {
    let path = path.split('?').next().unwrap_or_default();
    let path = path.trim_start_matches('/');
    let route = operation.route.trim_start_matches('/');
    let segments = || route.rsplit('/').zip(path.rsplit('/'));
    let matches = segments().count() == route.rsplit('/').count()
        && segments().all(|(segment, value)| segment.contains('{') || segment == value);
    if !matches {
        return Vec::new();
    }
    let values = segments()
        .filter(|(segment, _)| segment.starts_with('{') && segment.ends_with('}'))
        .map(|(_, value)| percent_decode(value).into_owned());
    let keys = operation.path_ids.iter().rev();
    keys.zip(values)
        .map(|(&key, value)| KeyValue::new(key, value))
        .collect()
}

/// Returns the entry of `defined` that equals the name in `pair` (`name=value`), if any. If
/// there is none and the name ends in `[]`, which marks a list, it is looked up without the `[]`.
fn defined_name(pair: &str, defined: &'static [&'static str]) -> Option<&'static str> {
    let name = percent_decode(pair.split('=').next().unwrap_or_default());
    let find = |name: &str| defined.iter().copied().find(|defined| *defined == name);
    find(&name).or_else(|| find(name.strip_suffix("[]")?))
}

fn percent_decode(text: &str) -> Cow<'_, str> {
    percent_encoding::percent_decode_str(text).decode_utf8_lossy()
}

fn fields<'a>(fields: &'static [Field], body: &'a Value) -> impl Iterator<Item = KeyValue> + 'a {
    fields.iter().filter_map(|field| field.read(body))
}

fn value_at<'a>(value: &'a Value, path: &[&str]) -> Option<&'a Value> {
    path.iter().try_fold(value, |value, name| value.get(name))
}

impl Field {
    const fn new(key: &'static str, path: &'static [&'static str], kind: Kind) -> Self {
        Self { key, path, kind }
    }

    /// Whether the attribute's value is read from the top-level field `name`.
    fn is_in(&self, name: &str) -> bool {
        self.path.first() == Some(&name)
    }

    fn read(&self, body: &Value) -> Option<KeyValue> {
        let value = value_at(body, self.path)?;
        Some(KeyValue::new(self.key, self.kind.read(value)?))
    }
}

impl ResponseSums {
    fn is_in(&self, name: &str) -> bool {
        self.over.first() == Some(&name) || self.otherwise.first() == Some(&name)
    }

    fn read(&self, body: &Value) -> impl Iterator<Item = KeyValue> {
        let mut entries: Vec<_> = value_at(body, self.over)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|entry| self.types.iter().any(|&name| entry["type"] == name))
            .collect();
        if entries.is_empty() {
            entries.extend(value_at(body, self.otherwise));
        }
        self.attributes.iter().filter_map(move |&(key, paths)| {
            let sum = entries
                .iter()
                .flat_map(|entry| paths.iter().filter_map(|path| value_at(entry, path)))
                .filter_map(Value::as_i64)
                .reduce(i64::saturating_add)?;
            Some(KeyValue::new(key, sum))
        })
    }
}

impl Kind {
    fn read(self, value: &Value) -> Option<opentelemetry::Value> {
        match self {
            Self::String => value.as_str().map(|value| value.to_owned().into()),
            Self::Integer => value.as_i64().map(Into::into),
            Self::OutputFormat => (value == "json_schema").then(|| "json".into()),
        }
    }
}

impl Header {
    fn read(&self, headers: &http::HeaderMap) -> Option<KeyValue> {
        let value = crate::dispatch::header_str(headers, self.name)?;
        if !self.is_list {
            return (!value.is_empty()).then(|| KeyValue::new(self.key, value.to_owned()));
        }
        let entries: Vec<StringValue> = value
            .split(',')
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .map(|entry| entry.to_owned().into())
            .collect();
        (!entries.is_empty()).then(|| {
            KeyValue::new(
                self.key,
                opentelemetry::Value::Array(Array::String(entries)),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_ids_are_found_in_the_link_to_a_next_page() {
        let operation =
            Operation::new("list", "/cards/{card}/users/{user}/keys").path_ids(&["card", "user"]);
        let ids = |path| {
            let mut ids: Vec<_> = path_ids(&operation, path)
                .iter()
                .map(|id| format!("{}={}", id.key, id.value))
                .collect();
            ids.sort();
            ids.join(" ")
        };
        assert_eq!(ids("/cards/a%20b/users/c/keys?d=/e"), "card=a b user=c");
        let link = "https://api.example.test/v1/cards/a/users/c/keys?after=1";
        assert_eq!(ids(link), "card=a user=c");
        assert_eq!(ids("https://api.example.test/pages/1/of/2/keys"), "");
    }

    #[test]
    fn shorter_paths_do_not_match_a_longer_route() {
        let format = |operation: &Operation, path| {
            let mut ids: Vec<_> = path_ids(operation, path)
                .iter()
                .map(|id| format!("{}={}", id.key, id.value))
                .collect();
            ids.sort();
            ids.join(" ")
        };
        let nested =
            Operation::new("list", "/cards/{card}/users/{user}/keys").path_ids(&["card", "user"]);
        assert_eq!(format(&nested, "/keys"), "");
        assert_eq!(format(&nested, "/users/c/keys"), "");
        assert_eq!(format(&nested, ""), "");

        let file = Operation::new("get", "/v1/files/{file_id}").path_ids(&["anthropic.file.id"]);
        assert_eq!(format(&file, "other"), "");
        assert_eq!(
            format(&file, "/v1/files/file_1"),
            "anthropic.file.id=file_1"
        );

        let rooted =
            Operation::new("get", "/{tenant}/files/{file_id}").path_ids(&["tenant", "file"]);
        assert_eq!(format(&rooted, "/files/file_1"), "");
        assert_eq!(
            format(&rooted, "/acme/files/file_1"),
            "file=file_1 tenant=acme"
        );
    }
}
