// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

//! Claude in Microsoft Foundry.
//!
//! ```no_run
//! use anthropic::{
//!     platforms::foundry::{Auth, Client},
//!     types::messages::{MessageCreateParams, MessageParam},
//! };
//!
//! # #[cfg(feature = "reqwest")]
//! # async fn run() -> anthropic::Result<()> {
//! let client = Client::builder()
//!     .resource("my-resource")
//!     .auth(Auth::ApiKey("my-key".to_owned()))
//!     .build()?;
//!
//! // The model is the name of your deployment. By default, that name is the model ID.
//! let params = MessageCreateParams::builder()
//!     .model("claude-sonnet-5-5")
//!     .messages([MessageParam::user("Hello")])
//!     .max_tokens(1024)
//!     .build();
//! let message = client.messages().create(params).await?;
//! # Ok(())
//! # }
//! ```
//!
//! Requests are authenticated with the API key of your Foundry resource, or with Microsoft Entra ID
//! tokens from a [provider](Auth::token_provider).
//!
//! The client supports [messages](Client::messages), [files](Client::files) and
//! [skills](Client::skills). [`Client::beta`] provides the beta versions of these, plus webhook
//! verification. `client.as_ref()` has the other methods of the Claude API. On that client,
//! calls to the methods for models and message batches fail with
//! [`Unsupported`](crate::error::RequestError::Unsupported) before anything is sent. Other
//! requests are sent, but Foundry may reject them.
//!
//! Foundry has no methods for [user profiles]. Create profiles on the Claude API, and ask Anthropic
//! to link your Foundry resource to that organization.
//!
//! ```compile_fail,E0599
//! # fn run(client: anthropic::platforms::foundry::Client) {
//! client.user_profiles();
//! # }
//! ```
//!
//! Files and skills need a deployment with the [hosting option] "Hosted on Anthropic". An upload
//! of unknown length is buffered in memory, because Foundry requires a `content-length` header.
//!
//! `Client::from_env` and `ClientBuilder::from_env` read these environment variables for the
//! settings that you do not set on the builder:
//!
//! | Variable | Sets |
//! |---|---|
//! | `ANTHROPIC_FOUNDRY_RESOURCE` | The resource |
//! | `ANTHROPIC_FOUNDRY_API_KEY` | The API key |
//! | `ANTHROPIC_FOUNDRY_BASE_URL` | The base URL |
//!
//! A custom base URL replaces the default, `https://{resource}.services.ai.azure.com/anthropic`,
//! so include the `/anthropic` path. A URL set with [`base_url`](super::Builder::base_url)
//! overrides both variables. Otherwise, a resource and a base URL cannot be combined: `build`
//! returns an error.
//!
//! [hosting option]: https://platform.claude.com/docs/en/build-with-claude/claude-in-microsoft-foundry
//! [user profiles]: https://platform.claude.com/docs/en/manage-claude/user-profiles#before-you-begin

mod host;

use std::fmt;

use self::host::Credential;
use super::{
    Builder,
    settings::{EnvSnapshot, omit_auth},
    tokens::Tokens,
};
pub use crate::hosts::foundry::*;
use crate::{
    ConfigError,
    credentials::{Credentials, SharedCredentials},
};

/// The OAuth scope to use when you request a Microsoft Entra ID token for Foundry.
pub const ENTRA_ID_SCOPE: &str = "https://ai.azure.com/.default";

/// The type parameter that makes a [`Builder`] build clients for Microsoft Foundry.
///
/// [`ClientBuilder`] is an alias for `Builder<Foundry>`, so you rarely need to name this type.
#[derive(Clone, Debug)]
pub struct Foundry {
    /// The resource set on this builder.
    resource: Option<String>,
    /// The resource from the environment, or of the client that this builder was copied from.
    found_resource: Option<String>,
    credential: Option<Credential>,
    /// `None` until `build` reads the variables.
    env: Option<EnvSnapshot>,
}

/// A builder for [`Client`].
///
/// It has this platform's own builder methods, and the methods of [`Builder`] that all platforms
/// share, such as `base_url`, `timeout` and `build`.
pub type ClientBuilder = Builder<Foundry>;

impl Default for ClientBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl ClientBuilder {
    /// Creates a builder that ignores the environment variables listed in the [module docs](self)
    /// and all other `ANTHROPIC_*` variables.
    pub fn new() -> Self {
        Self::for_platform(Foundry {
            resource: None,
            found_resource: None,
            credential: None,
            env: Some(EnvSnapshot::default()),
        })
    }

    /// Creates a builder that reads environment variables for any setting that you do not set on
    /// it. The [module docs](self) list the platform's variables. It also reads
    /// `ANTHROPIC_CUSTOM_HEADERS`, `ANTHROPIC_WEBHOOK_SIGNING_KEY` and the
    /// `ANTHROPIC_OPEN_TELEMETRY` variables.
    pub fn from_env() -> Self {
        let mut builder = Self::new();
        builder.platform.env = None;
        builder.shared_from_env()
    }

    /// Sets the name of the Foundry resource, as in `{resource}.services.ai.azure.com`.
    ///
    /// With `from_env`, the default is the value of `ANTHROPIC_FOUNDRY_RESOURCE`. If you also call
    /// [`base_url`](Builder::base_url), `build` returns an error.
    pub fn resource(mut self, resource: impl Into<String>) -> Self {
        self.drop_copied_base_url();
        if let Some(env) = &mut self.platform.env {
            env.base_url = None;
        }
        self.platform.resource = Some(resource.into().trim().to_owned());
        self
    }

    /// Sets the credential. It replaces any that was set before or found in the environment.
    ///
    /// With `from_env`, the default is the API key in `ANTHROPIC_FOUNDRY_API_KEY`. If a key passed
    /// here is blank, `build` returns an error.
    #[doc(alias("api_key", "without_auth"))]
    pub fn auth(mut self, auth: impl Into<Auth>) -> Self {
        let credential = match auth.into() {
            Auth::None => return omit_auth(self),
            Auth::ApiKey(key) => Credential::Key(key.trim().to_owned()),
            Auth::TokenProvider(provider) => Credential::Tokens(Tokens::provided(provider)),
        };
        self.host_credential_set();
        self.platform.credential = Some(credential);
        self
    }
}

/// The credential of a Foundry client, for [`auth`](ClientBuilder#method.auth).
#[derive(Clone)]
#[non_exhaustive]
pub enum Auth {
    /// Sends the API key of the Foundry resource.
    ApiKey(String),
    /// Sends Microsoft Entra ID tokens from this source.
    ///
    /// See [token providers](crate::platforms#token-providers) for when it is called. A provider
    /// that has not returned a token after two minutes is given up on, however long the request's
    /// timeout is.
    TokenProvider(SharedCredentials),
    /// Sends no credential, for a gateway that adds its own. Default headers are still sent.
    None,
}

impl Auth {
    /// Creates [`Auth::TokenProvider`] from an async function or closure that returns a token, or
    /// from any other type that implements [`Credentials`].
    ///
    /// ```
    /// use anthropic::platforms::foundry::{Auth, ENTRA_ID_SCOPE};
    ///
    /// # async fn entra_id_token(_scope: &str) -> std::io::Result<String> { unimplemented!() }
    /// // For example through a credential of the crate azure_identity.
    /// let auth = Auth::token_provider(|| entra_id_token(ENTRA_ID_SCOPE));
    /// ```
    #[doc(alias("azure_ad_token_provider", "bearer_token_supplier"))]
    pub fn token_provider(provider: impl Credentials) -> Self {
        Self::TokenProvider(SharedCredentials::new(provider))
    }
}

impl fmt::Debug for Auth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::ApiKey(_) => "ApiKey(..)",
            Self::TokenProvider(_) => "TokenProvider(..)",
            Self::None => "None",
        })
    }
}

impl Client {
    /// Creates a client configured from environment variables.
    ///
    /// It is the same as `ClientBuilder::from_env().build()`.
    ///
    /// # Errors
    ///
    /// Fails if a required setting is missing, or for any reason that [`Builder::build`] fails.
    #[cfg(feature = "reqwest")]
    pub fn from_env() -> Result<Self, ConfigError> {
        ClientBuilder::from_env().build()
    }

    /// Creates a builder that ignores the environment variables in the [module docs](self). It is
    /// the same as [`ClientBuilder::new`](ClientBuilder#method.new).
    pub fn builder() -> ClientBuilder {
        ClientBuilder::new()
    }

    /// Creates a builder with this client's settings, including those read from environment
    /// variables.
    ///
    /// See [`anthropic::Client::to_builder`](crate::Client::to_builder) for what a client built
    /// from it shares with this one.
    pub fn to_builder(&self) -> ClientBuilder {
        self.0.builder_for(self.settings().clone())
    }

    /// Returns the resource name, or `None` if the client uses a custom base URL.
    #[must_use]
    pub fn resource(&self) -> Option<&str> {
        self.settings().found_resource.as_deref()
    }

    /// Returns the key that verifies webhook signatures, if one was set with
    /// [`webhook_key`](Builder::webhook_key) or `ANTHROPIC_WEBHOOK_SIGNING_KEY`.
    #[must_use]
    pub fn webhook_key(&self) -> Option<&str> {
        self.0.webhook_key()
    }

    fn settings(&self) -> &Foundry {
        self.0
            .platform_extension()
            .expect("a platform client holds its settings")
    }
}
