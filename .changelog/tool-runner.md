feat(beta): add a tool runner

`client.beta().messages().tool_runner(params)` sends a message, runs the tools that the model calls with `BetaRunnableTool`, and sends their results back until the model answers. A tool returns `Result<_, BoxError>`, so `?` works in it, and an error reaches the model as an `is_error` result. A reply that stops for `pause_turn` or `compaction` is sent back so that the model goes on. `max_iterations` sets a limit, and `params_mut` changes the conversation between replies.
