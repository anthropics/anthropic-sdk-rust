// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

use std::{
    fmt,
    future::{Future, IntoFuture},
    pin::Pin,
    sync::Arc,
};

use futures_util::future::join_all;
use serde::de::DeserializeOwned;

use crate::{
    CallError,
    resources::beta::messages::Messages,
    transport::BoxError,
    types::beta::messages::{
        BetaContentBlock, BetaMessage, BetaMessageParam, BetaStopReason, BetaTool,
        BetaToolResultBlockParam, BetaToolResultBlockParamContent, BetaToolUseBlock,
        MessageCreateParams,
    },
};

impl Messages {
    /// Creates a [`BetaToolRunner`], which sends `params`, runs the tools that the model calls, and
    /// sends their results back until the model answers.
    ///
    /// ```no_run
    /// use anthropic::types::{
    ///     beta::messages::{BetaMessageParam, BetaRunnableTool, BetaToolCall, MessageCreateParams},
    ///     messages::Model,
    /// };
    ///
    /// #[derive(serde::Deserialize, schemars::JsonSchema)]
    /// struct Place {
    ///     city: String,
    /// }
    ///
    /// # async fn run(client: anthropic::Client) -> anthropic::Result<()> {
    /// let weather = BetaRunnableTool::for_type("get_weather", |call: BetaToolCall<Place>| async move {
    ///     Ok(format!("It is raining in {}.", call.input.city))
    /// });
    /// let question = BetaMessageParam::user("Should I take an umbrella in Paris today?");
    /// let params = MessageCreateParams::new(Model::ClaudeOpus5_5, [question], 1024);
    ///
    /// let reply = client.beta().messages().tool_runner(params).add_tool(weather).await?;
    /// println!("{}", reply.text());
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// The runner adds the definition of each tool to the `tools` of `params`, so do not add it
    /// yourself.
    pub fn tool_runner(&self, params: MessageCreateParams) -> BetaToolRunner {
        BetaToolRunner {
            messages: self.clone(),
            params,
            tools: Vec::new(),
            max_iterations: None,
            iterations: 0,
            finished: false,
        }
    }
}

/// Sends a message, runs the tools that the model calls, and sends their results back, until the
/// model answers. Created by
/// [`beta().messages().tool_runner()`](crate::resources::beta::messages::Messages::tool_runner).
///
/// Await the runner for the last reply, or call [`try_next`](Self::try_next) for each reply in
/// turn. What the runner does after a reply depends on its stop reason:
///
/// - `tool_use`: it runs the calls, concurrently, and sends the reply and their results back. It
///   runs only the calls after the last
///   [`fallback` block](https://platform.claude.com/docs/en/build-with-claude/refusals-and-fallback).
/// - `pause_turn` and `compaction`: it sends the reply back, so that the model goes on.
/// - Any other stop reason, including one that this version does not know: it stops.
///
/// Before the runner sends a reply back, it removes text blocks that are empty, because the API
/// rejects empty text in a request.
#[must_use = "a runner does nothing until it is awaited"]
pub struct BetaToolRunner {
    messages: Messages,
    params: MessageCreateParams,
    tools: Vec<BetaRunnableTool>,
    max_iterations: Option<u32>,
    iterations: u32,
    finished: bool,
}

impl BetaToolRunner {
    /// Adds a tool, and its definition to the request.
    pub fn add_tool(mut self, tool: BetaRunnableTool) -> Self {
        self.params = self.params.add_tool(tool.definition.clone());
        self.tools.push(tool);
        self
    }

    /// Sets the number of replies after which the runner stops, even if the last reply calls tools.
    /// By default, the runner has no limit.
    pub fn max_iterations(mut self, max_iterations: u32) -> Self {
        self.max_iterations = Some(max_iterations);
        self
    }

    /// Returns the params of the next request: the conversation so far, with the replies and the
    /// tool results.
    #[must_use]
    pub fn params(&self) -> &MessageCreateParams {
        &self.params
    }

    /// Returns the params of the next request, to change them between replies, for example to add
    /// a message. A tool that you remove from `tools` here still answers its calls.
    pub fn params_mut(&mut self) -> &mut MessageCreateParams {
        &mut self.params
    }

    /// Sends the next request, handles its reply as the [`BetaToolRunner`] docs describe, and
    /// returns the reply. Returns `None` once the runner has stopped.
    ///
    /// # Errors
    ///
    /// Fails with a [`CallError`] in the same cases as
    /// [`create`](crate::resources::beta::messages::Messages::create). The runner does not change
    /// after an error, so calling `try_next` again sends the same request and does not run the
    /// tools twice.
    ///
    /// # Cancel safety
    ///
    /// The runner changes only when `try_next` returns. If you drop its future while the tools of a
    /// reply run, that reply is lost, and the next call sends the same request again. Tools that
    /// had started may then run a second time, for the new reply.
    pub async fn try_next(&mut self) -> Result<Option<BetaMessage>, CallError> {
        let limit_reached = self
            .max_iterations
            .is_some_and(|max| self.iterations >= max);
        if self.finished || limit_reached {
            return Ok(None);
        }
        let call = self.messages.create(&self.params);
        let reply = call
            .add_to_header(crate::dispatch::HELPER_HEADER, "BetaToolRunner")
            .await?;

        let results = if matches!(reply.stop_reason, Some(BetaStopReason::ToolUse)) {
            let calls = reply.last_attempt().iter().filter_map(|block| match block {
                BetaContentBlock::ToolUse(call) => Some(self.run(call.clone())),
                _ => None,
            });
            join_all(calls).await
        } else {
            Vec::new()
        };
        let resume = matches!(
            reply.stop_reason,
            Some(BetaStopReason::PauseTurn | BetaStopReason::Compaction)
        );
        self.iterations += 1;
        if results.is_empty() && !resume {
            self.finished = true;
            return Ok(Some(reply));
        }
        let mut sent = reply.clone();
        sent.content.retain(|block| match block {
            BetaContentBlock::Text(text) => !text.text.is_empty(),
            _ => true,
        });
        self.params.messages.push(sent.into());
        if !results.is_empty() {
            self.params.messages.push(BetaMessageParam::user(results));
        }
        Ok(Some(reply))
    }

    fn run(&self, call: BetaToolUseBlock) -> BoxedResult {
        let tool = self
            .tools
            .iter()
            .find(|tool| tool.definition.name == call.name);
        if let Some(tool) = tool {
            return (tool.run)(call);
        }
        let result = call.error_result(format!("Error: Tool '{}' not found", call.name));
        Box::pin(async move { result })
    }
}

impl IntoFuture for BetaToolRunner {
    type Output = Result<BetaMessage, CallError>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send>>;

    /// Runs until the runner stops, and returns the last reply. Fails with a [`CallError`] in the
    /// same cases as [`try_next`](Self::try_next), or if `max_iterations` is 0.
    fn into_future(mut self) -> Self::IntoFuture {
        Box::pin(async move {
            let mut last = None;
            while let Some(reply) = self.try_next().await? {
                last = Some(reply);
            }
            last.ok_or_else(|| CallError::other(ZeroIterations))
        })
    }
}

impl fmt::Debug for BetaToolRunner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BetaToolRunner")
            .field("tools", &self.tools)
            .field("max_iterations", &self.max_iterations)
            .field("iterations", &self.iterations)
            .finish_non_exhaustive()
    }
}

/// A tool that a [`BetaToolRunner`] runs for the model: its definition, and an async function that
/// answers each call.
///
/// The function returns `Ok` with the content of the `tool_result` block, or `Err` with a
/// [`BoxError`]. The runner sends `Error: ` and the text of the error to the model, in a
/// `tool_result` block with `is_error` set. A failure inside a tool is not a failure of the runner.
/// An input that does not match the type of the tool is answered the same way, without calling the
/// function.
///
/// Because the error type is fixed, `?` works in the function on any error that converts into a
/// [`BoxError`], as the errors of the standard library, `String` and `&str` do. To send text of
/// your own, return `Err("text".into())`.
#[derive(Clone)]
pub struct BetaRunnableTool {
    definition: BetaTool,
    run: Arc<RunFn>,
}

impl BetaRunnableTool {
    /// Creates a tool from its definition and a function that receives the input as JSON.
    ///
    /// ```
    /// use anthropic::types::beta::messages::{
    ///     BetaRunnableTool, BetaTool, BetaToolCall, BetaToolInputSchema,
    /// };
    ///
    /// let schema = BetaToolInputSchema::from_raw(serde_json::json!({ "type": "object" }));
    /// let clock = BetaRunnableTool::new(BetaTool::new("clock", schema), |_call: BetaToolCall| async {
    ///     Ok("12:00")
    /// });
    /// assert_eq!(clock.definition().name, "clock");
    /// ```
    pub fn new<F, Fut, C>(definition: BetaTool, run: F) -> Self
    where
        F: Fn(BetaToolCall) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<C, BoxError>> + Send + 'static,
        C: Into<BetaToolResultBlockParamContent>,
    {
        let run = runner_of(run);
        Self { definition, run }
    }

    /// Creates a tool whose input is the struct `T`, with the schema of [`BetaTool::for_type`]. The
    /// function receives the input deserialized.
    ///
    /// ```
    /// use anthropic::types::beta::messages::{BetaRunnableTool, BetaToolCall};
    ///
    /// #[derive(serde::Deserialize, schemars::JsonSchema)]
    /// struct Place {
    ///     city: String,
    /// }
    ///
    /// let weather = BetaRunnableTool::for_type("get_weather", |call: BetaToolCall<Place>| async move {
    ///     Ok(format!("It is raining in {}.", call.input.city))
    /// })
    /// .description("The current weather in a city");
    /// ```
    #[cfg(feature = "schemars")]
    pub fn for_type<T, F, Fut, C>(name: impl Into<String>, run: F) -> Self
    where
        T: DeserializeOwned + schemars::JsonSchema + Send + 'static,
        F: Fn(BetaToolCall<T>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<C, BoxError>> + Send + 'static,
        C: Into<BetaToolResultBlockParamContent>,
    {
        let definition = BetaTool::for_type::<T>(name);
        let run = runner_of(run);
        Self { definition, run }
    }

    /// Sets the description of the tool, which tells the model what the tool does.
    #[must_use]
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.definition = self.definition.description(description.into());
        self
    }

    /// Returns the definition that the runner sends to the API.
    #[must_use]
    pub fn definition(&self) -> &BetaTool {
        &self.definition
    }
}

impl fmt::Debug for BetaRunnableTool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BetaRunnableTool")
            .field("definition", &self.definition)
            .finish_non_exhaustive()
    }
}

/// A call to a [`BetaRunnableTool`], as the tool's function receives it.
///
/// `T` is the type of the input: a `serde_json::Value` for a tool made with
/// [`BetaRunnableTool::new`], or the struct of [`BetaRunnableTool::for_type`].
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct BetaToolCall<T = serde_json::Value> {
    /// The input of the call, deserialized.
    pub input: T,
    /// The `tool_use` block of the reply, with the id and the name of the call.
    pub block: BetaToolUseBlock,
}

type BoxedResult = Pin<Box<dyn Future<Output = BetaToolResultBlockParam> + Send>>;
type RunFn = dyn Fn(BetaToolUseBlock) -> BoxedResult + Send + Sync;

/// The error of a runner whose `max_iterations` is 0, which sends no request.
#[derive(Debug, thiserror::Error)]
#[error("the tool runner's max_iterations is 0, so it sent no request")]
struct ZeroIterations;

/// Wraps the function of a tool: deserializes the input, and turns what the function returns into
/// a `tool_result` block.
fn runner_of<T, F, Fut, C>(run: F) -> Arc<RunFn>
where
    T: DeserializeOwned + Send + 'static,
    F: Fn(BetaToolCall<T>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<C, BoxError>> + Send + 'static,
    C: Into<BetaToolResultBlockParamContent>,
{
    Arc::new(move |block: BetaToolUseBlock| -> BoxedResult {
        let input = match block.parse_input::<T>() {
            Ok(input) => input,
            Err(error) => {
                let result = block.error_result(format!("Error: {error}"));
                return Box::pin(async move { result });
            }
        };
        let answer = block.clone();
        let output = run(BetaToolCall { input, block });
        Box::pin(async move {
            match output.await {
                Ok(content) => answer.result(content),
                Err(error) => answer.error_result(format!("Error: {error}")),
            }
        })
    })
}
