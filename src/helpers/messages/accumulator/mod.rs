// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

use std::{collections::BTreeMap, fmt::Debug};

use serde_json::{Map, Value, json};

use crate::{
    CallError, Error,
    helpers::internal::json::retype,
    types::{
        Reply,
        messages::{
            ContentBlock as Block, ContentBlockDelta as Delta, Message, MessageStreamEvent, Model,
        },
    },
    wire::{self, Wire},
};

mod beta;

/// The key under which tool input that is not a complete JSON object is stored.
pub(super) const INVALID_JSON: &str = "INVALID_JSON";

/// Builds a message from the events of its stream.
///
/// ```
/// use anthropic::streaming::{AccumulateError, MessageAccumulator};
/// use anthropic::types::messages::{Message, MessageStreamEvent};
///
/// fn replay(events: &[MessageStreamEvent]) -> Result<Message, AccumulateError> {
///     let mut accumulator = MessageAccumulator::new();
///     for event in events {
///         accumulator.push(event);
///     }
///     accumulator.finish()
/// }
/// ```
///
/// For beta events, use [`BetaMessageAccumulator`](crate::streaming::BetaMessageAccumulator).
///
/// The `input` of a tool call is set at the end of its block. If the JSON that was received is not a
/// complete object, for example because the reply reached `max_tokens`, `input` becomes
/// `{"INVALID_JSON": "…"}` with the received text, and
/// [`parse_input`](crate::types::messages::ToolUseBlock::parse_input) fails.
#[derive(Clone, Debug)]
pub struct MessageAccumulator<E: MessageEvent = MessageStreamEvent> {
    pub(super) message: Option<E::Message>,
    // The JSON of the tool calls that are still arriving, by the index of their block.
    inputs: BTreeMap<i64, String>,
    is_complete: bool,
    is_out_of_order: bool,
}

impl<E: MessageEvent> MessageAccumulator<E> {
    /// Creates an empty accumulator.
    #[must_use]
    pub fn new() -> Self {
        Self {
            message: None,
            inputs: BTreeMap::new(),
            is_complete: false,
            is_out_of_order: false,
        }
    }

    /// Applies the next event. Events before `message_start` are skipped, and a later `message_start`
    /// begins a new message.
    pub fn push(&mut self, event: &E) {
        if event.apply(self).is_none() {
            self.is_out_of_order = true;
        }
    }

    /// Returns the message received so far, or `None` before `message_start`.
    #[must_use]
    pub fn message_so_far(&self) -> Option<&E::Message> {
        self.message.as_ref()
    }

    /// Returns the complete message.
    ///
    /// # Errors
    ///
    /// Fails if an event belongs to a content block that has not started, or if `message_start` or
    /// `message_stop` was not received.
    pub fn finish(self) -> Result<E::Message, AccumulateError> {
        if self.is_out_of_order {
            return Err(AccumulateError::OutOfOrder);
        }
        let message = self.message.filter(|_| self.is_complete);
        message.ok_or(AccumulateError::Incomplete)
    }

    pub(crate) fn is_complete(&self) -> bool {
        self.is_complete
    }
}

/// The error of [`MessageAccumulator::finish`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum AccumulateError {
    /// The events ended before the message was complete.
    #[error("the stream ended before the message was complete")]
    Incomplete,
    /// An event belongs to a content block that has not started.
    #[error("the stream has an event for a content block that has not started")]
    OutOfOrder,
}

/// Converts into [`Error::Other`].
impl From<AccumulateError> for Error {
    fn from(error: AccumulateError) -> Self {
        CallError::other(error).into()
    }
}

impl<E: MessageEvent> Default for MessageAccumulator<E> {
    fn default() -> Self {
        Self::new()
    }
}

/// An event of a streamed message: [`MessageStreamEvent`] or
/// [`BetaMessageStreamEvent`](crate::types::beta::messages::BetaMessageStreamEvent).
///
/// This trait is sealed: it cannot be implemented outside this crate.
#[expect(private_bounds, reason = "sealed")]
pub trait MessageEvent: Apply + Reply + Clone + Debug + Send + Sync + Unpin + 'static {
    /// The message that the events add up to.
    type Message: Reply + Clone + Debug + Send + Sync + Unpin + 'static;
}

pub(crate) trait Apply: Sized {
    /// The resource whose method streams these events, as a header names it.
    const RESOURCE: &str;

    /// Returns `None` if the event belongs to a content block that has not started.
    fn apply(&self, to: &mut MessageAccumulator<Self>) -> Option<()>
    where
        Self: MessageEvent;
}

impl MessageEvent for MessageStreamEvent {
    type Message = Message;
}

// beta.rs has the same code for the beta types.
impl Apply for MessageStreamEvent {
    const RESOURCE: &str = "messages";

    fn apply(&self, to: &mut MessageAccumulator) -> Option<()> {
        if let Self::MessageStart(event) = self {
            *to = MessageAccumulator::new();
            to.message = Some(event.message.clone());
        }
        let Some(message) = &mut to.message else {
            return Some(());
        };
        match self {
            Self::ContentBlockStart(event) => {
                let block = retype(&event.content_block);
                if let Some(model) = fallback_model(&block) {
                    message.model = model;
                }
                message.content.push(block);
            }
            Self::ContentBlockDelta(event) => {
                match (block_at(&mut message.content, event.index)?, &event.delta) {
                    (Block::Text(block), Delta::Text(delta)) => block.text.push_str(&delta.text),
                    (Block::Text(block), Delta::Citations(delta)) => {
                        let citations = block.citations.get_or_insert_default();
                        citations.push(retype(&delta.citation));
                    }
                    (Block::Thinking(block), Delta::Thinking(delta)) => {
                        block.thinking.push_str(&delta.thinking);
                    }
                    (Block::Thinking(block), Delta::Signature(delta)) => {
                        block.signature.clone_from(&delta.signature);
                    }
                    (_, Delta::InputJson(delta)) => {
                        let input = to.inputs.entry(event.index).or_default();
                        input.push_str(&delta.partial_json);
                    }
                    _ => {}
                }
            }
            Self::ContentBlockStop(event) => {
                let block = block_at(&mut message.content, event.index)?;
                if let Some(json) = to.inputs.remove(&event.index) {
                    set_input(block, parse_input(json, true));
                }
            }
            Self::MessageDelta(event) => apply_message_delta(message, event),
            Self::MessageStop(_) => {
                // A tool call that `max_tokens` cut off has no `content_block_stop`.
                for (index, json) in std::mem::take(&mut to.inputs) {
                    let block = block_at(&mut message.content, index)?;
                    set_input(block, parse_input(json, false));
                }
                to.is_complete = true;
            }
            _ => {}
        }
        Some(())
    }
}

/// The model that the content after a `fallback` block comes from, which these types keep as an
/// unknown block.
fn fallback_model(block: &Block) -> Option<Model> {
    let Block::Unknown(unknown) = block else {
        return None;
    };
    if block.kind() != "fallback" {
        return None;
    }
    Some(Model::from(unknown.as_json()["to"]["model"].as_str()?))
}

fn set_input<B: Wire>(block: &mut B, input: Value) {
    let mut fields = block.view().to_value();
    if let Some(field) = fields.get_mut("input") {
        *field = input;
        *block = wire::from_value(fields);
    }
}

fn block_at<B>(content: &mut [B], index: i64) -> Option<&mut B> {
    content.get_mut(usize::try_from(index).ok()?)
}

fn parse_input(json: String, has_stopped: bool) -> Value {
    match wire::from_str::<Map<_, _>>(&json) {
        Ok(fields) => fields.into(),
        // A call without arguments. If it was cut off, it may have had some.
        Err(_) if has_stopped && json.trim().is_empty() => json!({}),
        Err(_) => json!({ INVALID_JSON: json }),
    }
}

/// Copies the fields of a `message_delta` event to the message. It works on the JSON, so that it
/// includes fields that this version of the SDK does not know.
fn apply_message_delta<M: Wire>(message: &mut M, event: &impl Wire) {
    let mut fields = message.view().to_value();
    let mut event = event.view().to_value();
    event["type"].take();
    copy_fields(event["usage"].take(), &mut fields["usage"]);
    copy_fields(event["delta"].take(), &mut fields);
    copy_fields(event, &mut fields);
    *message = wire::from_value(fields);
}

/// A null leaves a field as it is, except for `stop_reason`, `stop_sequence` and `stop_details`.
fn copy_fields(from: Value, to: &mut Value) {
    if let (Value::Object(mut from), Value::Object(to)) = (from, to) {
        from.retain(|name, value| !value.is_null() || name.starts_with("stop_"));
        to.extend(from);
    }
}
