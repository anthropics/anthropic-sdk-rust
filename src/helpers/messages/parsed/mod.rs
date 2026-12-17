// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

use std::{error::Error as StdError, fmt};

use serde::de::DeserializeOwned;

#[cfg(feature = "schemars")]
use crate::resources::messages::Messages;
use crate::{
    CallError, Error, Result,
    error::{ParseJsonError, Part, write_request_id},
    helpers::internal::json::from_json,
    types::{beta::messages::BetaStopReason, messages as stable},
};

pub(crate) mod beta;
#[cfg(feature = "schemars")]
mod limits;
#[cfg(feature = "schemars")]
mod platforms;

/// A message with its structured output deserialized into `T`, as returned by
/// [`Messages::parse`](crate::resources::messages::Messages::parse).
///
/// `M` is the type of the message, and `R` the type of its stop reason. For beta replies, the type
/// is [`ParsedBetaMessage`](crate::types::beta::messages::ParsedBetaMessage).
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ParsedMessage<T, M = stable::Message, R: AsRef<str> = stable::StopReason> {
    /// The whole reply, including its `stop_reason` and `usage`.
    pub message: M,
    /// The deserialized output, or the reason why the reply has none. See
    /// [`Message::parse_output`](stable::Message::parse_output), which beta messages have too.
    pub parsed_output: Result<T, OutputError<R>>,
}

/// The reason why a reply has no [structured output](https://platform.claude.com/docs/en/build-with-claude/structured-outputs).
///
/// `R` is the type of the stop reason. For beta replies, the error is a
/// [`BetaOutputError`](crate::types::beta::messages::BetaOutputError).
#[derive(Clone, Debug, thiserror::Error)]
#[non_exhaustive]
pub enum OutputError<R: AsRef<str> = stable::StopReason> {
    /// The model refused.
    #[error(transparent)]
    Refusal(#[from] RefusalError),
    /// The model did not finish its answer, for example because it called a tool or reached
    /// `max_tokens`.
    #[error("the model stopped without a complete output (stop reason: {}){}", .reason.as_ref().escape_debug(), Suffix(.request_id))]
    #[non_exhaustive]
    Stopped {
        /// The reply's stop reason.
        reason: R,
        /// The request id of the reply, if it has one.
        request_id: Option<String>,
    },
    /// The reply has no stop reason, and the output may not have arrived whole.
    #[error("the reply ended before its output was complete{}", Suffix(.request_id))]
    #[non_exhaustive]
    Incomplete {
        /// The request id of the reply, if it has one.
        request_id: Option<String>,
    },
    /// The reply has no text block with more than whitespace.
    #[error("the reply has no text to parse as structured output{}", Suffix(.request_id))]
    #[non_exhaustive]
    NoText {
        /// The request id of the reply, if it has one.
        request_id: Option<String>,
    },
    /// The text does not match the type. The error contains the text, but not the reply. Its
    /// message can quote the text, so log it with the same care.
    #[error(transparent)]
    Mismatch(ParseJsonError),
}

/// An error for a reply that has no structured output because the model refused
/// ([`Error::Refusal`]). The reply's `stop_details` can say why.
#[derive(Clone, Debug, thiserror::Error)]
#[error("the model refused to answer{}", Suffix(.request_id))]
pub struct RefusalError {
    request_id: Option<String>,
}

impl RefusalError {
    /// Returns the request id of the reply, if it has one.
    #[must_use]
    pub fn request_id(&self) -> Option<&str> {
        self.request_id.as_deref()
    }
}

/// Converts a refusal into [`Error::Refusal`] and a mismatch into [`Error::ParseJson`]. The other
/// variants become [`Error::Other`].
impl<R> From<OutputError<R>> for Error
where
    R: AsRef<str> + fmt::Debug + Send + Sync + 'static,
{
    fn from(error: OutputError<R>) -> Self {
        match error {
            OutputError::Refusal(error) => error.into(),
            OutputError::Mismatch(error) => error.into(),
            error => CallError::other(error).into(),
        }
    }
}

/// Returns the request id in an error about a missing structured output.
pub(crate) fn request_id<'a>(error: &'a (dyn StdError + 'static)) -> Option<&'a str> {
    fn of<R: AsRef<str>>(error: &OutputError<R>) -> Option<&str> {
        match error {
            OutputError::Refusal(error) => error.request_id(),
            OutputError::Stopped { request_id, .. } | OutputError::NoText { request_id } => {
                request_id.as_deref()
            }
            OutputError::Incomplete { request_id } => request_id.as_deref(),
            OutputError::Mismatch(error) => Part::ParseJson(error).request_id(),
        }
    }
    (error.downcast_ref().and_then(RefusalError::request_id))
        .or_else(|| error.downcast_ref().and_then(of::<stable::StopReason>))
        .or_else(|| error.downcast_ref().and_then(of::<BetaStopReason>))
}

/// The request id at the end of an error message.
struct Suffix<'a>(&'a Option<String>);

impl fmt::Display for Suffix<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_request_id(f, self.0.as_deref())
    }
}

#[cfg(feature = "schemars")]
impl Messages {
    /// Creates a message with [structured output](https://platform.claude.com/docs/en/build-with-claude/structured-outputs), and
    /// deserializes the output into `T`.
    ///
    /// ```no_run
    /// # use anthropic::types::messages::MessageCreateParams;
    /// # async fn run(client: anthropic::Client, params: MessageCreateParams) -> anthropic::Result<()> {
    /// #[derive(serde::Deserialize, schemars::JsonSchema)]
    /// struct City {
    ///     name: String,
    ///     population: u64,
    /// }
    ///
    /// let reply = client.messages().parse::<City>(params).await?;
    /// let city = reply.parsed_output?;
    /// println!("{}: {}", city.name, city.population);
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// The schema of `T` is sent as `output_config.format`, unless the params already set a format.
    /// [Some types need care](crate::json_schema#from-rust-types-to-schemas).
    ///
    /// If the output breaks a range or a length in the schema of `T`, `parsed_output` is an error. To
    /// read such an output anyway, call [`parse_output`](stable::Message::parse_output) on the
    /// [`message`](ParsedMessage::message). Nothing is checked in a map, or in an enum if several
    /// variants may fit.
    ///
    /// This method does not stream. For a stream or a batch, set the format yourself and call
    /// [`Message::parse_output`](stable::Message::parse_output).
    ///
    /// # Errors
    ///
    /// The call fails with a [`CallError`], in the same cases as [`create`](Self::create). A reply
    /// without an output is not an error of the call:
    /// [`parsed_output`](ParsedMessage::parsed_output) holds the reason. `?` converts it into
    /// [`Error::Refusal`] if the model refused.
    pub fn parse<T>(
        &self,
        params: impl crate::IntoParams<stable::MessageCreateParams>,
    ) -> crate::Call<ParsedMessage<T>>
    where
        T: DeserializeOwned + schemars::JsonSchema,
    {
        let params = params.into_params();
        let params: &stable::MessageCreateParams = std::borrow::Borrow::borrow(&params);
        let mut call = self.create(params).untyped_error();
        if let Some(config) = config_with_format(
            |name| params.field(name),
            stable::JsonOutputFormat::for_type::<T>,
        ) {
            call = call.json_body(&crate::wire::WithField(params, "output_config", config));
        }
        call.add_to_header(crate::dispatch::HELPER_HEADER, "messages.parse")
            .with_reader(|reply| {
                let message = reply.json::<stable::Message>()?;
                let parsed_output = message.output_with(limits::read_within_limits);
                Ok(ParsedMessage {
                    message,
                    parsed_output,
                })
            })
    }
}

impl stable::Message {
    /// Deserializes the [structured output](https://platform.claude.com/docs/en/build-with-claude/structured-outputs) from the
    /// last text block.
    ///
    /// Text blocks that contain only whitespace are ignored. Text before a
    /// [`fallback` block](https://platform.claude.com/docs/en/build-with-claude/refusals-and-fallback) is also
    /// ignored, because it comes from a model that refused.
    ///
    /// # Errors
    ///
    /// - [`Refusal`](OutputError::Refusal) if the model refused, even if the text matches `T`.
    /// - [`Stopped`](OutputError::Stopped) if the model did not finish its answer, for example at
    ///   `max_tokens`, even if the text matches `T`. To read that text anyway, call
    ///   [`parse_output`](stable::TextBlock::parse_output) on the block.
    /// - [`Incomplete`](OutputError::Incomplete) if the message has no `stop_reason`, for example
    ///   because its stream broke, and its last block is no text, unfinished JSON or a bare number.
    /// - [`NoText`](OutputError::NoText) if the finished reply has no text.
    /// - [`Mismatch`](OutputError::Mismatch) if the text does not match `T`.
    ///
    /// If this version of the crate does not know the stop reason, the text is returned only if it
    /// is the last block, matches `T` and is not a bare number. Anything else is `Stopped`.
    ///
    /// This method does not check the ranges and lengths in the schema of `T`.
    /// [`Messages::parse`](crate::resources::messages::Messages::parse) does.
    pub fn parse_output<T: DeserializeOwned>(&self) -> Result<T, OutputError> {
        self.output_with(read)
    }

    fn output_with<T>(&self, read: fn(&str) -> serde_json::Result<T>) -> Result<T, OutputError> {
        let texts = self.last_attempt().iter().map(|block| match block {
            stable::ContentBlock::Text(block) => Some(block.text.as_str()),
            _ => None,
        });
        output(texts, self.stop_reason.as_ref(), self.request_id(), read)
    }

    /// The blocks after the last `fallback` block, or all blocks if there is none.
    fn last_attempt(&self) -> &[stable::ContentBlock] {
        let mut attempts = self.content.rsplit(|block| block.kind() == "fallback");
        attempts.next().unwrap_or_default()
    }
}

impl stable::TextBlock {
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
impl<T: DeserializeOwned> From<stable::Message> for ParsedMessage<T> {
    fn from(message: stable::Message) -> Self {
        let parsed_output = message.parse_output();
        Self {
            message,
            parsed_output,
        }
    }
}

/// Keeps every block of the message, but no other field.
impl<T> From<ParsedMessage<T>> for stable::MessageParam {
    fn from(parsed: ParsedMessage<T>) -> Self {
        parsed.message.into()
    }
}

/// The output config of the params, which `field` reads, with `format` in it,
/// or `None` to leave the params unchanged.
#[cfg(feature = "schemars")]
fn config_with_format<F: serde::Serialize>(
    field: impl Fn(&str) -> Option<serde_json::Value>,
    format: fn() -> F,
) -> Option<serde_json::Value> {
    let field = |name| field(name).unwrap_or_default();
    let mut config = field("output_config");
    // JSON that is no object has no place for the format, and is sent unchanged.
    let has_place = config.is_object() || config.is_null();
    if !has_place || !config["format"].is_null() || !field("output_format").is_null() {
        return None;
    }
    config["format"] = serde_json::to_value(format()).unwrap_or_default();
    Some(config)
}

/// Finds and parses the output. `texts` has the text of each block, or `None` if it is no text block.
fn output<'a, T, R: AsRef<str> + Clone>(
    texts: impl DoubleEndedIterator<Item = Option<&'a str>>,
    stop_reason: Option<&R>,
    request_id: Option<&str>,
    read: fn(&str) -> serde_json::Result<T>,
) -> Result<T, OutputError<R>> {
    use BetaStopReason::{
        Compaction, EndTurn, MaxTokens, ModelContextWindowExceeded, PauseTurn, Refusal,
        StopSequence, ToolUse,
    };

    let mut texts = texts.rev();
    let Some(reason) = stop_reason else {
        // An earlier block may be a draft, and a number may lack digits.
        let text = (texts.next().flatten())
            .filter(|text| !may_be_cut(text))
            .ok_or_else(|| OutputError::Incomplete {
                request_id: request_id.map(str::to_owned),
            })?;
        return parse(text, request_id, read).map_err(OutputError::Mismatch);
    };
    let mut texts = texts.filter(|text| !text.is_some_and(|text| text.trim().is_empty()));
    let id = request_id.map(str::to_owned);
    let stopped = || OutputError::Stopped {
        reason: reason.clone(),
        request_id: id.clone(),
    };
    // A beta header can bring the beta reasons to the stable method.
    match BetaStopReason::from_raw(reason) {
        EndTurn | StopSequence => {
            let text = texts
                .flatten()
                .next()
                .ok_or(OutputError::NoText { request_id: id })?;
            parse(text, request_id, read).map_err(OutputError::Mismatch)
        }
        Refusal => Err(RefusalError { request_id: id }.into()),
        MaxTokens | ToolUse | PauseTurn | ModelContextWindowExceeded | Compaction => Err(stopped()),
        _ => (texts.next().flatten())
            .filter(|text| !text.ends_with(|c: char| c.is_ascii_digit()))
            .and_then(|text| parse(text, None, read).ok())
            .ok_or_else(stopped),
    }
}

/// Whether the text is unfinished JSON, or a number that may lack digits.
fn may_be_cut(text: &str) -> bool {
    match crate::wire::parse::<serde_json::Value>(text) {
        Ok(_) => text.ends_with(|c: char| c.is_ascii_digit()),
        Err(error) => error.is_eof(),
    }
}

fn parse<T>(
    text: &str,
    request_id: Option<&str>,
    read: fn(&str) -> serde_json::Result<T>,
) -> Result<T, ParseJsonError> {
    read(text)
        .map_err(|source| ParseJsonError::new("the structured output", source, text, request_id))
}

fn read<T: DeserializeOwned>(text: &str) -> serde_json::Result<T> {
    crate::wire::with_lone_surrogates_replaced(text, |text| {
        crate::wire::refuse_reserved_in(text)?;
        let mut json = serde_json::Deserializer::from_str(text);
        let output = from_json(&mut json)?;
        json.end()?;
        Ok(output)
    })
}
