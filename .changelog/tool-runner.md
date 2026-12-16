feat(messages): add a tool runner

`client.messages().tool_runner(params)` sends a message, runs the tools that the model calls with `RunnableTool`, and sends their results back until the model answers, or until `max_iterations` replies (10 by default). A reply that stops for `pause_turn` is sent back so that the model goes on.
