fix(client): name ANTHROPIC_VERTEX_BASE_URL in the error for an invalid value

Building a Vertex AI client with an invalid `ANTHROPIC_VERTEX_BASE_URL` failed with an error that blamed the client's base URL and showed the value without its `/v1`. The error now names the variable and keeps `/v1` in the redacted URL.
