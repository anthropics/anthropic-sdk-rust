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
    resources::messages::Messages,
    types::messages::{
        ContentBlock, Message, MessageCreateParams, MessageParam, StopReason, Tool,
        ToolResultBlockParam, ToolResultBlockParamContent, ToolUseBlock,
    },
};

/// The number of replies after which a [`ToolRunner`] stops, unless
/// [`max_iterations`](ToolRunner::max_iterations) sets another.
const DEFAULT_MAX_ITERATIONS: u32 = 10;

/// A call to a [`RunnableTool`], as the tool's function receives it.
///
/// `T` is the type of the input: a `serde_json::Value` for a tool made with
/// [`RunnableTool::new`], or the struct of [`RunnableTool::for_type`].
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ToolCall<T = serde_json::Value> {
    /// The input of the call, deserialized.
    pub input: T,
    /// The `tool_use` block of the reply, with the id and the name of the call.
    pub block: ToolUseBlock,
}

type BoxedResult = Pin<Box<dyn Future<Output = ToolResultBlockParam> + Send>>;
type RunFn = dyn Fn(ToolUseBlock) -> BoxedResult + Send + Sync;

/// A tool that a [`ToolRunner`] runs for the model: its definition, and an async function that
/// answers each call.
///
/// The function returns `Ok` with the content of the `tool_result` block, or `Err` with an error
/// whose message the runner sends to the model in a `tool_result` block with `is_error` set. A
/// failure inside a tool is not a failure of the runner. An input that does not match the type
/// of the tool is answered the same way, without calling the function.
#[derive(Clone)]
pub struct RunnableTool {
    definition: Tool,
    run: Arc<RunFn>,
}

impl fmt::Debug for RunnableTool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RunnableTool")
            .field("definition", &self.definition)
            .finish_non_exhaustive()
    }
}

impl RunnableTool {
    /// Creates a tool from its definition and a function that receives the input as JSON.
    ///
    /// ```
    /// use anthropic::types::messages::{RunnableTool, Tool, ToolCall, ToolInputSchema};
    ///
    /// let schema = ToolInputSchema::from_raw(serde_json::json!({ "type": "object" }));
    /// let clock = RunnableTool::new(
    ///     Tool::builder().name("clock").input_schema(schema).build(),
    ///     |_call: ToolCall| async { Ok::<_, std::convert::Infallible>("12:00") },
    /// );
    /// assert_eq!(clock.definition().name, "clock");
    /// ```
    pub fn new<F, Fut, C, E>(definition: Tool, run: F) -> Self
    where
        F: Fn(ToolCall) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<C, E>> + Send + 'static,
        C: Into<ToolResultBlockParamContent>,
        E: fmt::Display,
    {
        Self {
            definition,
            run: wrap(run),
        }
    }

    /// Creates a tool whose input is the struct `T`, with the schema of
    /// [`Tool::for_type`]. The function receives the input deserialized.
    ///
    /// ```
    /// use anthropic::types::messages::{RunnableTool, ToolCall};
    ///
    /// #[derive(serde::Deserialize, schemars::JsonSchema)]
    /// struct Place {
    ///     city: String,
    /// }
    ///
    /// let weather = RunnableTool::for_type("get_weather", |call: ToolCall<Place>| async move {
    ///     Ok::<_, std::convert::Infallible>(format!("It is raining in {}.", call.input.city))
    /// })
    /// .description("The current weather in a city");
    /// ```
    #[cfg(feature = "schemars")]
    pub fn for_type<T, F, Fut, C, E>(name: impl Into<String>, run: F) -> Self
    where
        T: DeserializeOwned + schemars::JsonSchema + Send + 'static,
        F: Fn(ToolCall<T>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<C, E>> + Send + 'static,
        C: Into<ToolResultBlockParamContent>,
        E: fmt::Display,
    {
        Self {
            definition: Tool::for_type::<T>(name),
            run: wrap(run),
        }
    }

    /// Sets the description of the tool, which tells the model what it does.
    #[must_use]
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.definition = self.definition.description(description.into());
        self
    }

    /// Returns the definition that the runner sends to the API.
    #[must_use]
    pub fn definition(&self) -> &Tool {
        &self.definition
    }
}

fn wrap<T, F, Fut, C, E>(run: F) -> Arc<RunFn>
where
    T: DeserializeOwned + Send + 'static,
    F: Fn(ToolCall<T>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<C, E>> + Send + 'static,
    C: Into<ToolResultBlockParamContent>,
    E: fmt::Display,
{
    Arc::new(move |block: ToolUseBlock| -> BoxedResult {
        let input = match block.parse_input::<T>() {
            Ok(input) => input,
            Err(error) => {
                let result = block.error_result(error.to_string());
                return Box::pin(async move { result });
            }
        };
        let id = block.clone();
        let output = run(ToolCall { input, block });
        Box::pin(async move {
            match output.await {
                Ok(content) => id.result(content),
                Err(error) => id.error_result(error.to_string()),
            }
        })
    })
}

/// Sends a message, runs the tools that the model calls, and sends their results back, until the
/// model answers without calling a tool. A reply that stops for `pause_turn`, which a long turn
/// with server tools can do, is sent back as it came, so that the model goes on. Created by
/// [`Messages::tool_runner`](crate::resources::messages::Messages::tool_runner).
///
/// Await the runner for the last reply, or call [`try_next`](Self::try_next) for each reply in
/// turn. The runner stops after [`max_iterations`](Self::max_iterations) replies, 10 by default,
/// and then returns the last reply, which can still call tools.
///
/// Before the runner sends a reply back, it removes text blocks that are empty, because the API
/// rejects empty text in a request. It runs only the tool calls after the last
/// [`fallback` block](https://platform.claude.com/docs/en/build-with-claude/refusals-and-fallback),
/// and runs the calls of one reply concurrently.
#[must_use = "a runner does nothing until it is awaited"]
pub struct ToolRunner {
    messages: Messages,
    params: MessageCreateParams,
    tools: Vec<RunnableTool>,
    max_iterations: u32,
    iterations: u32,
    finished: bool,
}

impl fmt::Debug for ToolRunner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolRunner")
            .field("tools", &self.tools)
            .field("max_iterations", &self.max_iterations)
            .field("iterations", &self.iterations)
            .finish_non_exhaustive()
    }
}

impl Messages {
    /// Creates a [`ToolRunner`], which sends `params`, runs the tools that the model calls, and
    /// sends their results back until the model answers.
    ///
    /// ```no_run
    /// use anthropic::types::messages::{MessageCreateParams, MessageParam, Model, RunnableTool, ToolCall};
    ///
    /// #[derive(serde::Deserialize, schemars::JsonSchema)]
    /// struct Place {
    ///     city: String,
    /// }
    ///
    /// # async fn run(client: anthropic::Client) -> anthropic::Result<()> {
    /// let weather = RunnableTool::for_type("get_weather", |call: ToolCall<Place>| async move {
    ///     Ok::<_, std::convert::Infallible>(format!("It is raining in {}.", call.input.city))
    /// });
    /// let question = MessageParam::user("Should I take an umbrella in Paris today?");
    /// let params = MessageCreateParams::new(Model::ClaudeOpus5_5, [question], 1024);
    ///
    /// let reply = client.messages().tool_runner(params).add_tool(weather).await?;
    /// println!("{}", reply.text());
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// The runner adds the definitions of its tools to the `tools` of `params`, so do not add them
    /// yourself.
    pub fn tool_runner(&self, params: MessageCreateParams) -> ToolRunner {
        ToolRunner {
            messages: self.clone(),
            params,
            tools: Vec::new(),
            max_iterations: DEFAULT_MAX_ITERATIONS,
            iterations: 0,
            finished: false,
        }
    }
}

impl ToolRunner {
    /// Adds a tool, and its definition to the request.
    pub fn add_tool(mut self, tool: RunnableTool) -> Self {
        self.params = self.params.add_tool(tool.definition.clone());
        self.tools.push(tool);
        self
    }

    /// Adds the tools, and their definitions to the request.
    pub fn tools(self, tools: impl IntoIterator<Item = RunnableTool>) -> Self {
        tools.into_iter().fold(self, Self::add_tool)
    }

    /// Sets the number of replies after which the runner stops, 10 by default.
    pub fn max_iterations(mut self, max_iterations: u32) -> Self {
        self.max_iterations = max_iterations;
        self
    }

    /// Returns the params of the next request: the conversation so far, with the replies and the
    /// tool results.
    #[must_use]
    pub fn params(&self) -> &MessageCreateParams {
        &self.params
    }

    /// Sends the next request, runs the tools that its reply calls, and returns the reply. If the
    /// reply stops for `pause_turn`, the next request sends it back so that the model goes on.
    /// Returns `None` once the model has answered without calling a tool, or after
    /// [`max_iterations`](Self::max_iterations) replies.
    ///
    /// # Errors
    ///
    /// Fails with a [`CallError`] in the same cases as
    /// [`Messages::create`](crate::resources::messages::Messages::create). The runner does not
    /// change after an error, so calling `try_next` again sends the same request, and does not run
    /// the tools twice.
    pub async fn try_next(&mut self) -> Result<Option<Message>, CallError> {
        if self.finished || self.iterations >= self.max_iterations {
            return Ok(None);
        }
        let reply = self.messages.create(&self.params).await?;
        self.iterations += 1;

        match &reply.stop_reason {
            // The API paused a long turn, such as one with server tools. Sending the reply back
            // as it came lets the model go on.
            Some(StopReason::PauseTurn) => {
                self.params.messages.push(without_empty_text(&reply).into());
            }
            Some(StopReason::ToolUse) => {
                let calls: Vec<ToolUseBlock> = (reply.last_attempt().iter())
                    .filter_map(|block| match block {
                        ContentBlock::ToolUse(call) => Some(call.clone()),
                        _ => None,
                    })
                    .collect();
                if calls.is_empty() {
                    self.finished = true;
                    return Ok(Some(reply));
                }
                let results = join_all(calls.into_iter().map(|call| self.run(call))).await;
                self.params.messages.push(without_empty_text(&reply).into());
                self.params.messages.push(MessageParam::user(results));
            }
            _ => self.finished = true,
        }
        Ok(Some(reply))
    }

    fn run(&self, call: ToolUseBlock) -> BoxedResult {
        let tool = self
            .tools
            .iter()
            .find(|tool| tool.definition.name == call.name);
        if let Some(tool) = tool {
            return (tool.run)(call);
        }
        let result = call.error_result(format!("There is no tool named {:?}.", call.name));
        Box::pin(async move { result })
    }

    /// Runs until the model has answered without calling a tool, or until
    /// [`max_iterations`](Self::max_iterations) replies, and returns the last reply. Awaiting the
    /// runner does the same.
    ///
    /// # Errors
    ///
    /// Fails with a [`CallError`] in the same cases as
    /// [`Messages::create`](crate::resources::messages::Messages::create), or if
    /// `max_iterations` is 0.
    pub async fn run_until_done(mut self) -> Result<Message, CallError> {
        let mut last = None;
        while let Some(reply) = self.try_next().await? {
            last = Some(reply);
        }
        last.ok_or_else(|| CallError::other(ZeroIterations))
    }
}

/// The error of a runner whose `max_iterations` is 0, which sends no request.
#[derive(Debug, thiserror::Error)]
#[error("the tool runner's max_iterations is 0, so it sent no request")]
struct ZeroIterations;

impl IntoFuture for ToolRunner {
    type Output = Result<Message, CallError>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.run_until_done())
    }
}

/// A copy of the reply without its empty text blocks, which the API rejects in a request.
fn without_empty_text(reply: &Message) -> Message {
    let mut sent = reply.clone();
    sent.content.retain(|block| match block {
        ContentBlock::Text(text) => !text.text.is_empty(),
        _ => true,
    });
    sent
}
