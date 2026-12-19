// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

//! The builder methods and the credentials that the AWS platforms share.

use aws_types::SdkConfig;

use super::{Builder, Platform, settings::omit_auth};
use crate::client::non_blank;

mod adapter;
mod auth;
#[cfg(not(target_family = "wasm"))]
mod lookup;
pub(super) mod redaction;
mod service;
mod settings;
mod signer;

pub use auth::Auth;
pub(super) use service::{AwsService, Service};
use settings::{AwsSettings, Identity};
use signer::Keyring;

/// The type parameter that makes a [`Builder`] build clients for the AWS platform `S`.
///
/// Each AWS module has the alias `ClientBuilder`, so you rarely need to name this type.
#[derive(Clone, Debug)]
pub struct AwsPlatform<S> {
    settings: AwsSettings,
    pub(super) service: S,
}

#[expect(private_bounds, reason = "sealed")]
impl<S: AwsService> Builder<AwsPlatform<S>>
where
    AwsPlatform<S>: Platform,
{
    /// Creates a builder that ignores the environment variables listed in the docs of the
    /// platform's module, and all other `ANTHROPIC_*` variables.
    ///
    /// It does not look for credentials either. To let it, pass [`Auth::Default`] to `auth`.
    pub fn new() -> Self {
        Self::with_settings(AwsSettings::without_env())
    }

    /// Creates a builder that reads environment variables for any setting that you do not set on
    /// it. The docs of the platform's module list its variables. It also reads
    /// `ANTHROPIC_CUSTOM_HEADERS`, `ANTHROPIC_WEBHOOK_SIGNING_KEY` and the
    /// `ANTHROPIC_OPEN_TELEMETRY` variables.
    ///
    /// Without another credential, the client uses [`Auth::Default`].
    pub fn from_env() -> Self {
        S::read_env(Self::with_settings(AwsSettings::from_env()).shared_from_env())
    }

    fn with_settings(settings: AwsSettings) -> Self {
        let service = S::default();
        Self::for_platform(AwsPlatform { settings, service })
    }

    /// Sets the AWS region, such as `us-east-1`. If the argument is blank, `build` returns an
    /// error.
    ///
    /// With `from_env`, the default comes from `AWS_REGION`, `AWS_DEFAULT_REGION` or the AWS
    /// profile.
    ///
    /// For a VPC endpoint, or a region with a domain of its own, also set `base_url`.
    pub fn region(mut self, region: impl Into<String>) -> Self {
        self.platform.settings.set_region(region.into().trim());
        self
    }

    /// Sets the credential. It replaces any that was set before or found in the environment.
    ///
    /// If an API key is blank, `build` returns an error.
    #[doc(alias("api_key", "access_key", "without_auth"))]
    pub fn auth(self, auth: impl Into<Auth>) -> Self {
        let mut builder = omit_auth(self);
        let identity = match auth.into() {
            Auth::None => return builder,
            Auth::ApiKeyProvider(key) => return builder.set_api_key_provider(key),
            Auth::ApiKey(key) if key.trim().is_empty() => Identity::Blank,
            Auth::ApiKey(key) => return builder.set_api_key(key),
            #[cfg(not(target_family = "wasm"))]
            Auth::Default => Identity::Finds(None),
            #[cfg(not(target_family = "wasm"))]
            Auth::Profile(name) => Identity::Finds(Some(name)),
            Auth::Provider(provider) => Identity::Signs(Keyring::new(provider)),
        };
        builder.host_credential_set();
        builder.platform.settings.identity = identity;
        builder
    }

    /// Uses the region and the credentials provider of an AWS SDK config. The `aws-config` crate
    /// loads one from a profile, the environment or the machine, with `aws_config::load_defaults`.
    ///
    /// A region passed to `region` outranks the config's. The config's credentials replace any that
    /// were set before or found in the environment.
    ///
    /// If the config asks for a FIPS endpoint, also set `base_url`. Otherwise `build` returns an
    /// error. The config's other settings are ignored.
    pub fn sdk_config(mut self, config: &SdkConfig) -> Self {
        if let Some(region) = config.region().and_then(non_blank) {
            self.platform.settings.fallback_region = Some(region);
        }
        self.platform.settings.use_fips = config.use_fips();
        self.platform.settings.use_fips_was_set = true;
        if let Some(provider) = config.credentials_provider() {
            self = self.auth(Auth::Provider(provider));
        }
        self
    }
}

impl<S: AwsService> Default for Builder<AwsPlatform<S>>
where
    AwsPlatform<S>: Platform,
{
    fn default() -> Self {
        Self::new()
    }
}

/// `aws-config` does not build for wasm.
#[cfg(target_family = "wasm")]
mod lookup {
    use std::future::{Ready, ready};

    use aws_credential_types::{Credentials, provider::error::CredentialsError};

    use crate::ConfigError;

    pub(super) fn credentials(
        _: Option<&str>,
        _: &str,
    ) -> Ready<Result<Credentials, CredentialsError>> {
        ready(Err(CredentialsError::not_loaded_no_source()))
    }

    #[expect(clippy::unnecessary_wraps, reason = "the real lookup can fail")]
    pub(super) fn region(_: Option<&str>) -> Result<Option<String>, ConfigError> {
        Ok(None)
    }

    #[expect(clippy::unnecessary_wraps, reason = "the real lookup can fail")]
    pub(super) fn use_fips(_: Option<&str>) -> Result<Option<bool>, ConfigError> {
        Ok(None)
    }
}
