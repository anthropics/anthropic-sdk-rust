// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

//! The requests for one message: to the model that the caller named, and then to the fallbacks.

use std::{collections::HashSet, mem::take, sync::atomic::Ordering};

use http::request::Parts;
use serde_json::{Map, Value, json};

use super::{BetaFallbackState, BetaRefusalFallbackMiddleware, Fallback};
use crate::{
    CallError,
    dispatch::header_str,
    middleware::{Next, Request, Response},
    transport::Body,
    types::beta::{
        AnthropicBeta,
        messages::{
            BetaContentBlockParam, BetaFallbackCreditTokenParam, BetaFallbackCreditTokenParamMode,
            BetaMessage, BetaSpeed,
        },
    },
    wire::Wire,
};

pub(super) struct Chain {
    config: BetaRefusalFallbackMiddleware,
    state: Option<BetaFallbackState>,
    /// How many fallbacks have been tried. Zero stands for the model that the caller named.
    tried: usize,
    head: Parts,
    body: Map<String, Value>,
    next: Next,
}

impl Chain {
    pub(super) fn new(
        config: BetaRefusalFallbackMiddleware,
        head: Parts,
        body: Map<String, Value>,
        next: Next,
    ) -> Result<Self, CallError> {
        let state: Option<BetaFallbackState> = head.extensions.get().cloned();
        let index = state.as_ref().and_then(BetaFallbackState::index);
        let count = config.fallbacks.len();
        if let Some(index) = index.filter(|index| *index >= count) {
            return Err(CallError::other(format!(
                "the index {index} in the `BetaFallbackState` is out of range, because the \
                 middleware has {count} fallbacks: was the state used with another middleware?"
            )));
        }
        Ok(Self {
            config,
            state,
            tried: index.map_or(0, |index| index + 1),
            head,
            body,
            next,
        })
    }

    /// Sends the first request. `original` is the body that the caller's request has.
    pub(super) async fn start(&mut self, original: Body) -> Result<Response, CallError> {
        let is_trimmed = trim_history(&mut self.body);
        if is_trimmed || self.fallback().is_some() {
            self.send(None, &mut Vec::new()).await
        } else {
            self.run(original).await
        }
    }

    /// Returns the model that the latest request named.
    pub(super) fn model(&self) -> &str {
        match self.fallback() {
            Some(fallback) => &fallback.model,
            None => self
                .body
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or_default(),
        }
    }

    pub(super) fn has_next(&self) -> bool {
        self.tried < self.config.fallbacks.len()
    }

    /// Selects the next fallback. Returns `false` if there is none.
    pub(super) fn advance(&mut self) -> bool {
        if !self.has_next() {
            return false;
        }
        self.tried += 1;
        // The caller's token was for the request that has just been refused.
        self.body.shift_remove("fallback_credit_token");
        true
    }

    /// Makes the calls that share the state start with the selected fallback. Only for one that has
    /// replied: if it always failed, so would all these calls.
    pub(super) fn remember(&self) {
        if let Some(state) = &self.state {
            state.tried.store(self.tried, Ordering::Relaxed);
        } else if !self.config.has_warned.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                target: "anthropic",
                "a fallback replied to a refused request, but the call has no `BetaFallbackState`, \
                 so the next call will ask the model that refused again; pass one with \
                 `Call::extension`"
            );
        }
    }

    /// Sends the request to the selected fallback, if there is one. `partial` is the output of
    /// earlier models that this one is asked to continue.
    ///
    /// If the API may have rejected the request because of what this middleware added, or because of
    /// the speed that the caller chose for another model, the request is sent again without that.
    /// `partial` is empty if the last request did not have it.
    pub(super) async fn send(
        &self,
        token: Option<&str>,
        partial: &mut Vec<Value>,
    ) -> Result<Response, CallError> {
        let Some(fallback) = self.fallback() else {
            return self.request(&self.body).await;
        };
        let mut body = self.body.clone();
        patch(&mut body, &fallback.params);
        let thinks_between_tools = |thinking: &Value| thinking["type"] == "between_tools";
        if !fallback.params.contains_key("thinking")
            && body.get("thinking").is_some_and(thinks_between_tools)
        {
            body.insert("thinking".into(), json!({ "type": "disabled" }));
        }
        let is_fast = |speed: &Value| speed == BetaSpeed::Fast.as_str();
        let mut inherits_fast =
            !fallback.params.contains_key("speed") && body.get("speed").is_some_and(is_fast);
        let mut is_strict = false;
        if let Some(token) = token {
            let betas = header_str(&self.head.headers, "anthropic-beta").unwrap_or_default();
            is_strict = !betas.contains(AnthropicBeta::FallbackCredit2026_07_01.as_str());
            let token = if is_strict {
                token.into()
            } else {
                // The API then also serves a request whose token it cannot accept.
                let mode = BetaFallbackCreditTokenParamMode::BestEffort;
                let token = BetaFallbackCreditTokenParam::new(token).mode(mode);
                token.view().to_value()
            };
            body.insert("fallback_credit_token".into(), token);
        }
        if !partial.is_empty()
            && let Some(Value::Array(messages)) = body.get_mut("messages")
        {
            messages.push(json!({ "role": "assistant", "content": partial }));
        }

        loop {
            let response = self.request(&body).await?;
            match response.status().as_u16() {
                // The API answers 400 for a model without a fast mode.
                400 | 429 | 529 if inherits_fast => {
                    inherits_fast = false;
                    body.shift_remove("speed");
                }
                400 if is_strict || !partial.is_empty() => {
                    if take(&mut is_strict) {
                        body.shift_remove("fallback_credit_token");
                    }
                    if !take(partial).is_empty()
                        && let Some(Value::Array(messages)) = body.get_mut("messages")
                    {
                        messages.pop();
                    }
                }
                _ => return Ok(response),
            }
        }
    }

    fn fallback(&self) -> Option<&Fallback> {
        self.config.fallbacks.get(self.tried.checked_sub(1)?)
    }

    async fn request(&self, body: &Map<String, Value>) -> Result<Response, CallError> {
        let json = serde_json::to_string(body).expect("object keys are strings");
        self.run(json.into()).await
    }

    async fn run(&self, body: Body) -> Result<Response, CallError> {
        let request = Request::from_parts(self.head.clone(), body);
        self.next.run(request).await
    }
}

/// Replaces the fields that `params` has, and removes those that are null in it.
fn patch(body: &mut Map<String, Value>, params: &Map<String, Value>) {
    for (name, value) in params {
        let mut value = value.clone();
        if name == "output_config"
            && let Value::Object(params) = &value
        {
            let config = body.get(name).and_then(Value::as_object);
            let mut config = config.cloned().unwrap_or_default();
            patch(&mut config, params);
            value = if config.is_empty() {
                Value::Null
            } else {
                config.into()
            };
        }
        if value.is_null() {
            body.shift_remove(name);
        } else {
            body.insert(name.clone(), value);
        }
    }
}

/// Returns the content of a refused reply in the form in which the API lets another model continue
/// it: without open tool calls, and without thinking or whitespace at the end.
pub(super) fn partial_output(reply: &BetaMessage) -> Vec<Value> {
    let blocks = reply.content.iter().cloned();
    let blocks = blocks.map(|block| BetaContentBlockParam::from(block).view().to_value());
    let mut partial: Vec<Value> = blocks.collect();
    let answered = answered_calls(&partial);
    partial.retain(|block| !is_open_call(block, &answered) && !is_blank_text(block));
    while partial.pop_if(|block| is_thinking(block)).is_some() {}
    if let Some(Value::String(text)) = partial.last_mut().and_then(|last| last.get_mut("text")) {
        text.truncate(text.trim_end().len());
    }
    partial
}

fn is_thinking(block: &Value) -> bool {
    matches!(
        block["type"].as_str(),
        Some("thinking" | "redacted_thinking")
    )
}

fn is_blank_text(block: &Value) -> bool {
    block["type"] == "text"
        && block["text"]
            .as_str()
            .is_some_and(|text| text.trim().is_empty())
}

/// Returns whether `block` is a tool call without a result.
fn is_open_call(block: &Value, answered: &HashSet<String>) -> bool {
    matches!(
        block["type"].as_str(),
        Some("tool_use" | "server_tool_use" | "mcp_tool_use")
    ) && !block["id"].as_str().is_some_and(|id| answered.contains(id))
}

/// Returns the IDs of the tool calls that have a result in `blocks`.
fn answered_calls<'a>(blocks: impl IntoIterator<Item = &'a Value>) -> HashSet<String> {
    let ids = blocks.into_iter();
    ids.filter_map(|block| block["tool_use_id"].as_str().map(str::to_owned))
        .collect()
}

/// Removes what the API rejects in earlier replies that have `fallback` blocks: these blocks, the
/// thinking, the empty texts and the open tool calls of the models that refused, and the last
/// model's thinking if other output comes before it. Returns whether there were any such replies.
fn trim_history(body: &mut Map<String, Value>) -> bool {
    let Some(Value::Array(messages)) = body.get_mut("messages") else {
        return false;
    };
    let contents = messages
        .iter()
        .filter_map(|message| message["content"].as_array());
    let answered = answered_calls(contents.flatten());
    let mut is_trimmed = false;
    messages.retain_mut(|message| {
        let is_reply = message["role"] == "assistant";
        let content = message.get_mut("content").and_then(Value::as_array_mut);
        let Some(content) = content.filter(|_| is_reply) else {
            return true;
        };
        let Some(last) = content
            .iter()
            .rposition(|block| block["type"] == "fallback")
        else {
            return true;
        };
        is_trimmed = true;
        let mut rest = content.split_off(last + 1);
        content.retain(|block| match block["type"].as_str() {
            // `helpers/tripwires` has a test that fails when a type is added.
            Some("fallback" | "thinking" | "redacted_thinking" | "connector_text") => false,
            _ => !is_open_call(block, &answered) && !is_blank_text(block),
        });
        if !content.is_empty() {
            // The last model may not have seen this output, and the API accepts thinking only after
            // the same messages that the model had.
            rest.retain(|block| !is_thinking(block));
        }
        content.extend(rest);
        // The last model may have refused before its first word. Its other blocks stay as they are.
        content.pop_if(|block| is_blank_text(block));
        !content.is_empty()
    });
    is_trimmed
}
