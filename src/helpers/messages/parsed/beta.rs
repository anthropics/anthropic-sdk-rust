// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

//! The methods of the parent module, for the beta types.

use serde::de::DeserializeOwned;

use super::{OutputError, ParsedMessage, output, parse, read};
#[cfg(feature = "schemars")]
use super::{config_with_format, limits::read_within_limits};
#[cfg(feature = "schemars")]
use crate::resources::beta::messages::Messages;
use crate::{Result, error::ParseJsonError, types::beta::messages as beta};

/// A beta message with its structured output deserialized into `T`, as returned by
/// [`Messages::parse`](crate::resources::beta::messages::Messages::parse).
pub type ParsedBetaMessage<T> = ParsedMessage<T, beta::BetaMessage, beta::BetaStopReason>;

/// The reason why a beta reply has no structured output. It is another type than a plain
/// [`OutputError`], so name it in a downcast or a `From` impl.
pub type BetaOutputError = OutputError<beta::BetaStopReason>;

#[cfg(feature = "schemars")]
impl Messages {
    /// Creates a message with structured output, and deserializes the output into `T`, like
    /// [`messages().parse()`](crate::resources::messages::Messages::parse).
    ///
    /// # Errors
    ///
    /// The call fails with a [`CallError`](crate::CallError), in the same cases as
    /// [`create`](Self::create).
    pub fn parse<T>(
        &self,
        params: impl crate::IntoParams<beta::MessageCreateParams>,
    ) -> crate::Call<ParsedBetaMessage<T>>
    where
        T: DeserializeOwned + schemars::JsonSchema,
    {
        let params = params.into_params();
        let params: &beta::MessageCreateParams = std::borrow::Borrow::borrow(&params);
        let mut call = self.create(params).untyped_error();
        if let Some(config) = config_with_format(
            |name| params.field(name),
            beta::BetaJsonOutputFormat::for_type::<T>,
        ) {
            call = call.json_body(&crate::wire::WithField(params, "output_config", config));
        }
        call.add_to_header(crate::dispatch::HELPER_HEADER, "beta.messages.parse")
            .with_reader(|reply| {
                let message = reply.json::<beta::BetaMessage>()?;
                let parsed_output = message.output_with(read_within_limits);
                Ok(ParsedMessage {
                    message,
                    parsed_output,
                })
            })
    }
}

impl beta::BetaMessage {
    /// Deserializes the structured output from the last text block.
    ///
    /// # Errors
    ///
    /// Fails in the same cases as
    /// [`Message::parse_output`](crate::types::messages::Message::parse_output).
    pub fn parse_output<T: DeserializeOwned>(&self) -> Result<T, BetaOutputError> {
        self.output_with(read)
    }

    fn output_with<T>(
        &self,
        read: fn(&str) -> serde_json::Result<T>,
    ) -> Result<T, BetaOutputError> {
        let texts = self.last_attempt().iter().map(|block| match block {
            beta::BetaContentBlock::Text(block) => Some(block.text.as_str()),
            _ => None,
        });
        output(texts, self.stop_reason.as_ref(), self.request_id(), read)
    }

    /// The blocks after the last `fallback` block, or all blocks if there is none.
    pub(crate) fn last_attempt(&self) -> &[beta::BetaContentBlock] {
        let mut attempts = self.content.rsplit(|block| block.kind() == "fallback");
        attempts.next().unwrap_or_default()
    }
}

impl beta::BetaTextBlock {
    /// Deserializes the text as JSON into `T`.
    ///
    /// # Errors
    ///
    /// Returns a [`ParseJsonError`] if the text does not match `T`.
    pub fn parse_output<T: DeserializeOwned>(&self) -> Result<T, ParseJsonError> {
        parse(&self.text, None, read)
    }
}

/// Parses a reply that you already have, such as a batch result.
impl<T: DeserializeOwned> From<beta::BetaMessage> for ParsedBetaMessage<T> {
    fn from(message: beta::BetaMessage) -> Self {
        let parsed_output = message.parse_output();
        Self {
            message,
            parsed_output,
        }
    }
}

/// Keeps every block of the message, but no other field.
impl<T> From<ParsedBetaMessage<T>> for beta::BetaMessageParam {
    fn from(parsed: ParsedBetaMessage<T>) -> Self {
        parsed.message.into()
    }
}
