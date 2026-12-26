This crate is Anthropic's client library for the [Claude API](https://platform.claude.com/docs/en/api/overview).

> **Public beta.** This SDK is pre-release software licensed under Apache 2.0. Use of the Claude API is governed by your agreement with Anthropic.
>
> As we continue development, there may be breaking changes that require updates to your code.
>
> **We'd love your feedback!** Please share any suggestions, bug reports, feature requests, or general thoughts by [filing an issue](https://github.com/anthropics/anthropic-sdk-rust/issues/new).

```sh
cargo add anthropic
```

```no_run
use anthropic::{
    Client,
    types::messages::{MessageCreateParams, MessageParam, Model},
};

# #[cfg(feature = "reqwest")]
#[tokio::main]
async fn main() -> anthropic::Result<()> {
    let client = Client::from_env()?; // reads ANTHROPIC_API_KEY

    let params = MessageCreateParams::new(
        Model::ClaudeOpus5_6,
        [MessageParam::user("Hello, Claude")],
        1024,
    );
    let message = client.messages().create(params).await?;

    println!("{}", message.text());
    Ok(())
}
# #[cfg(not(feature = "reqwest"))]
# fn main() {}
```

A call fails with a [`CallError`]:

```no_run
use anthropic::CallError;

# async fn run(client: anthropic::Client, params: anthropic::types::messages::MessageCreateParams) {
match client.messages().create(params).await {
    Ok(message) => println!("{}", message.text()),
    Err(CallError::Api(e)) => eprintln!("the API returned status {}", e.status()),
    Err(e) => eprintln!("{e}"),
}
# }
```

# Cargo features

| Feature | Enables |
| --- | --- |
| `rustls` (default) | TLS for the default HTTP client, through rustls with aws-lc-rs as its crypto provider. Enables `reqwest`. |
| `log` (default) | tracing's `log`, which forwards the crate's [events](#logging) to the `log` crate if no `tracing` subscriber is installed. |
| `admin` | The Admin API, through `client.organization()`, `client.beta().organization()` and `client.beta().compliance()`. |
| `managed-agents` (default) | The [Managed Agents](https://platform.claude.com/docs/en/managed-agents/overview) methods of `client.beta()`: `agents`, `sessions`, `environments`, `deployments`, `deployment_runs`, `vaults`, `memory_stores`, `dreams` and `tunnels`. |
| `rustls-no-provider` | Like `rustls`, but with a crypto provider that your program installs. |
| `native-tls` | Like `rustls`, but with the system's TLS library. |
| `http2` | HTTP/2, where the server supports it. |
| `reqwest` | The default HTTP client, without TLS. Enabled by each TLS feature. Without it, provide your own HTTP client through [`transport`]. |
| `reqwest-0_13` | Configuring the default HTTP client with reqwest 0.13's own types, or passing your own `reqwest::Client`. |
| `rt-tokio` | Timeouts and retry delays through tokio's timer, and the methods that upload from or download to a file. Enabled by `reqwest`. |
| `jiff-0_2`, `time-0_3` | Conversions between [`Timestamp`] or [`Date`] and these crates' types. |
| `vertex` | [`platforms::vertex`], the client for Vertex AI. |
| `google-cloud` | [`platforms::google_cloud`], the client for Claude Models on Google Cloud. |
| `vertex-no-google-auth`, `google-cloud-no-google-auth` | Like `vertex` and `google-cloud`, but without the google-cloud-auth crate. Your program supplies the access tokens. |
| `schemars` | JSON schemas derived from Rust types, for structured outputs ([`parse`](resources::messages::Messages::parse), [`JsonOutputFormat::for_type`](types::messages::JsonOutputFormat::for_type)) and tools ([`Tool::for_type`](types::messages::Tool::for_type), [`Tool::strict_for_type`](types::messages::Tool::strict_for_type)). `BetaTool` and the other beta types have the same methods. |
| `aws` | The client for Claude Platform on AWS, in [`platforms::aws`]. |
| `bedrock` | The clients for Amazon Bedrock, in [`platforms`]. |
| `opentelemetry-0_33` | An OpenTelemetry span for each API call. |
| `foundry` | The client for Claude in Microsoft Foundry, in [`platforms::foundry`]. |
| `test-util` | The `transport::mock` module, `Message::mock` and `beta().webhooks().sign`, for testing code that calls the API. |

Cargo unifies features, so `log` also affects your other dependencies. So do serde_json's `preserve_order` and `float_roundtrip`, which this crate always enables.

Disabling `managed-agents` reduces the time and the memory that the build needs:

```sh
cargo add anthropic --no-default-features --features rustls,log
```

# Logging

The crate logs through [`tracing`](https://docs.rs/tracing) and prints nothing until your program adds a subscriber or a `log` logger.

| Target | Logs |
| --- | --- |
| `anthropic::http` | Retries (`info`). A 401 response to a request with a streamed body, which cannot be sent again, so the call fails (`warn`, once per process). Each request, response and failed call, with its headers (`debug`). Request header values are redacted, except for a few safe ones. |
| `anthropic::http::body` | Request bodies, and response bodies that are not streamed (`trace`). Known secret fields of JSON are redacted, but prompts and personal data are not. To log everything else, use the filter `info,anthropic=trace,anthropic::http::body=off`. |
| `anthropic` | Deprecated models and thinking settings (`warn`), lists that end early (`warn`), refusal fallbacks that fail or that have no state (`warn`), invalid response fields that did not fail the call (`info`), and a missing tracer provider (`debug`). |
| `anthropic::credentials` | Failures to refresh a token, credentials that hide others, and unknown settings in profiles. |

Redaction covers only these targets. The logs of other crates can show credentials, most of all at `trace`,
so leave them out where the logs are shared, for example with the filter `off,anthropic=debug`.

# Versioning and stability

The crate follows [SemVer as Cargo defines it](https://doc.rust-lang.org/cargo/reference/semver.html).
Items in `beta` modules may change in a minor release.

The minimum Rust version rises only in a minor release, to a compiler that is at least six months old, and the
changelog announces it three months ahead. A security fix may shorten both periods, and pre-releases are exempt.
