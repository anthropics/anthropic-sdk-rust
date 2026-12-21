# Anthropic SDK for Rust

[![crates.io](https://img.shields.io/crates/v/anthropic.svg)](https://crates.io/crates/anthropic)
[![docs.rs](https://img.shields.io/docsrs/anthropic.svg)](https://docs.rs/anthropic)

> [!IMPORTANT]
> As of version 0.1.0, the `anthropic` crate is developed and maintained by Anthropic, with a different API from 0.0.x. Versions 0.0.9 and below were a community-built SDK by Abdelhamid Bakhta ([@AbdelStark](https://github.com/AbdelStark)), who kindly passed on the name. We're grateful to Abdelhamid for serving the Rust community before we published ours. The community-built SDK is now archived, but you can keep using it with `anthropic = "0.0.9"`.

> [!NOTE]
> **Public beta.** This SDK is pre-release software licensed under MITNC-1.0. Use of the Claude API is governed by your agreement with Anthropic.
>
> As we continue development, there may be breaking changes that require updates to your code.
>
> **We'd love your feedback!** Please share any suggestions, bug reports, feature requests, or general thoughts by [filing an issue](https://github.com/anthropics/anthropic-sdk-rust/issues/new).

The Anthropic SDK for Rust provides access to the [Claude API](https://platform.claude.com/docs/en/api/overview) from Rust applications.

## Documentation

Full documentation is available at **[platform.claude.com/docs/en/api/sdks/rust](https://platform.claude.com/docs/en/api/sdks/rust)**.

The [reference](https://docs.rs/anthropic/latest/anthropic/) describes every type, method and Cargo feature.

## Installation

```sh
cargo add anthropic
```

## Getting started

```rust,no_run
use anthropic::{
    Client,
    types::messages::{MessageCreateParams, MessageParam, Model},
};

#[tokio::main]
async fn main() -> anthropic::Result<()> {
    let client = Client::from_env()?; // reads ANTHROPIC_API_KEY

    let params = MessageCreateParams::new(
        Model::ClaudeOpus5_5,
        [MessageParam::user("Hello, Claude")],
        1024,
    );
    let message = client.messages().create(params).await?;
    println!("{}", message.text());
    Ok(())
}
```

## Requirements

Rust 1.94.1+, a C compiler for the default TLS library, and a [tokio](https://tokio.rs) runtime for the default HTTP client.

## Contributing

This SDK is maintained by Anthropic.
See [CONTRIBUTING.md](./CONTRIBUTING.md).

## License

This project is licensed under the MIT + NO CLAUDE License (MITNC-1.0). See the [LICENSE](LICENSE) file for details.
