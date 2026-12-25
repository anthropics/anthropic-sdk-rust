fix(client): require streaming above 8,192 `max_tokens` for Claude Opus 4 and Opus 4.1 on Vertex AI

A non-streaming request to `claude-opus-4@20250514` or `claude-opus-4-1@20250805` with `max_tokens` from 8,193 to 21,333 now fails with `RequestError::StreamingRequired` before it is sent, as it already did for the Bedrock ID of Claude Opus 4.1. To send it, stream the reply with `messages().create_stream(params)`, or set `timeout` on the call or the client.
