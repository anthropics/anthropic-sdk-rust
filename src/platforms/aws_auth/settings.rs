// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

//! Chooses the region, the base URL and the credential.

use super::{
    AwsPlatform, AwsService, Service,
    adapter::{Authorization, AwsAdapter},
    lookup,
    signer::{Keyring, Signer},
};
use crate::{
    ConfigError,
    dispatch::{names_credentials, validate_base_url},
    host::{BuildContext, Host},
    platforms::settings::{EnvSnapshot, blank, blank_credential, host_label, setting},
};

#[derive(Clone, Debug, Default)]
pub(super) struct AwsSettings {
    region: Option<String>,
    /// The region of an `SdkConfig` or the environment. `region` outranks it.
    pub(super) fallback_region: Option<String>,
    /// Used if no other region was set.
    profile_region: Option<String>,
    pub(super) use_fips: Option<bool>,
    /// Whether `use_fips` came from `sdk_config`, rather than from an earlier lookup.
    pub(super) use_fips_was_set: bool,
    pub(super) identity: Identity,
    /// Whether `auth` was called on this builder, not on the builder of a copied client.
    auth_was_called: bool,
    env: Option<EnvSnapshot>,
    ignores_env: bool,
}

#[derive(Clone, Debug, Default)]
pub(super) enum Identity {
    Signs(Keyring),
    /// Found without a call of `auth`, so an API key or a credential header outranks them.
    Found(Keyring),
    /// `aws-config` finds credentials, in this profile if there is a name.
    Finds(Option<String>),
    /// `auth` was called with a blank value.
    Blank,
    #[default]
    Unset,
}

impl AwsSettings {
    pub(super) fn without_env() -> Self {
        Self {
            ignores_env: true,
            ..Self::default()
        }
    }

    pub(super) fn from_env() -> Self {
        Self {
            identity: if cfg!(target_family = "wasm") {
                Identity::Unset
            } else {
                Identity::Finds(None)
            },
            ..Self::default()
        }
    }

    pub(super) fn region(&self) -> Option<&str> {
        let regions = [&self.region, &self.fallback_region, &self.profile_region];
        regions.into_iter().find_map(Option::as_deref)
    }

    pub(super) fn set_region(&mut self, region: &str) {
        self.region = Some(region.to_owned());
    }

    /// Called first by each `auth`.
    pub(super) fn drop_credentials(&mut self) {
        self.auth_was_called = true;
        self.replace_identity(Identity::Unset);
    }

    fn replace_identity(&mut self, identity: Identity) {
        self.identity = identity;
        if let Some(env) = &mut self.env {
            env.api_key = None;
        }
    }

    fn reads_env(&self) -> bool {
        self.env.is_none() && !self.ignores_env
    }

    /// Resolves the base URL and the credential into a `Host`, which keeps the resolved settings
    /// for `to_builder`.
    pub(super) fn resolve<S: AwsService>(
        &self,
        context: &BuildContext<'_>,
        platform: S,
    ) -> Result<Host, ConfigError> {
        let service = S::SERVICE;
        match &self.identity {
            Identity::Blank => return Err(blank_credential()),
            Identity::Finds(Some(name)) if name.trim().is_empty() => {
                return Err(ConfigError::invalid_setting(
                    "the AWS profile passed to `auth` has a blank name",
                ));
            }
            _ => {}
        }
        if self.region.as_deref() == Some("") {
            return Err(blank("region"));
        }
        let settings = self.with_env(service, context)?;
        let region_name = if self.region.is_some() {
            "region"
        } else {
            "region in the AWS SDK config, AWS_REGION, AWS_DEFAULT_REGION or the AWS profile"
        };
        let base_url = settings.base_url(service, context, region_name)?;
        let authorization = settings.authorization(service, context)?;
        let resolved = AwsPlatform {
            settings,
            service: platform,
        };
        let host = Host::new(service.name, service.product, base_url, resolved);
        let host = match &authorization {
            Authorization::Key(key) => host.key(key.clone()),
            _ => host,
        };
        Ok(host.adapter(AwsAdapter::<S> {
            service: std::marker::PhantomData,
            authorization,
        }))
    }

    fn with_env(&self, service: &Service, context: &BuildContext<'_>) -> Result<Self, ConfigError> {
        let mut settings = self.clone();
        settings.auth_was_called = false;
        if !self.use_fips_was_set {
            settings.use_fips = None;
        }
        if self.reads_env() {
            let variables = ["AWS_REGION", "AWS_DEFAULT_REGION"];
            settings.fallback_region = setting(self.fallback_region.as_deref(), &variables);
            let key_variables = if self.auth_was_called {
                &[]
            } else {
                service.key_variables
            };
            settings.env = Some(EnvSnapshot::read(service.base_url_variable, key_variables));
        }
        let profile = match &self.identity {
            Identity::Finds(profile) => {
                // On a copy, this is the region of the profile that it used before.
                settings.profile_region = None;
                profile.as_deref()
            }
            _ => None,
        };
        if settings.region().is_none() && (profile.is_some() || !self.ignores_env) {
            settings.profile_region = lookup::region(profile)?;
        }
        let has_key = settings
            .env
            .as_ref()
            .is_some_and(|env| env.api_key.is_some());
        let is_outranked = !self.auth_was_called && (has_key || names_credentials(context.headers));
        match &self.identity {
            Identity::Finds(_) | Identity::Found(_) if is_outranked => {
                settings.identity = Identity::Unset;
            }
            Identity::Finds(profile) => {
                // The error asks for `base_url`, so it must not come back once that is set.
                if !self.ignores_env && settings.use_fips.is_none() && context.base_url.is_none() {
                    settings.use_fips = lookup::use_fips(profile.as_deref())?;
                }
                if let Some(region) = settings.region() {
                    let keyring = Keyring::find(profile.clone(), region);
                    settings.identity = if self.auth_was_called {
                        Identity::Signs(keyring)
                    } else {
                        Identity::Found(keyring)
                    };
                }
            }
            _ => {}
        }
        settings.env.get_or_insert_default();
        Ok(settings)
    }

    fn base_url(
        &self,
        service: &Service,
        context: &BuildContext<'_>,
        region_name: &str,
    ) -> Result<String, ConfigError> {
        if let Some(base_url) = context.base_url {
            return Ok(base_url.to_owned());
        }
        if let Some(base_url) = self.env.as_ref().and_then(|env| env.base_url.as_deref()) {
            validate_base_url(base_url, service.base_url_variable)?;
            return Ok(base_url.to_owned());
        }
        if self.use_fips == Some(true) {
            return Err(ConfigError::missing_setting(
                "the AWS SDK config, AWS_USE_FIPS_ENDPOINT or the AWS profile asks for a FIPS endpoint; call `base_url` on the builder to set one",
            ));
        }
        let Some(region) = self.region() else {
            return Err(ConfigError::missing_setting(format!(
                "no AWS region or base URL was found{}; call `region` or `base_url` on the builder, or use `from_env`, which reads AWS_REGION, AWS_DEFAULT_REGION, the AWS profile and {}",
                self.profile_without_region(),
                service.base_url_variable
            )));
        };
        let region = host_label(region_name, region)?;
        Ok((service.base_url)(region))
    }

    fn authorization(
        &self,
        service: &Service,
        context: &BuildContext<'_>,
    ) -> Result<Authorization, ConfigError> {
        if context.without_auth || context.has_token_source {
            return Ok(Authorization::None);
        }
        let variable = self.env.as_ref().and_then(|env| env.api_key.as_deref());
        if let Some(key) = context.credential.map(|(_, key)| key).or(variable) {
            return Ok(Authorization::Key(key.to_owned()));
        }
        if let Identity::Unset = self.identity {
            if names_credentials(context.headers) {
                return Ok(Authorization::None);
            }
            return Err(ConfigError::missing_setting(format!(
                "no credentials were given; call `auth` or `sdk_config` on the builder (`Auth::None` sends none), or set {} and use `from_env`",
                service.key_variables.join(" or ")
            )));
        }
        let (Identity::Signs(keyring) | Identity::Found(keyring), Some(region)) =
            (&self.identity, self.region())
        else {
            return Err(ConfigError::missing_setting(format!(
                "no AWS region was found to sign requests for{}; call `region` on the builder, set AWS_REGION and use `from_env`, or pass an API key or `Auth::None` to `auth`",
                self.profile_without_region()
            )));
        };
        Ok(Authorization::Signature(Signer {
            keyring: keyring.clone(),
            region: region.to_owned(),
            service: service.signing_name,
        }))
    }

    /// Names the profile in the error for a missing region, because the name can be mistyped.
    fn profile_without_region(&self) -> String {
        match &self.identity {
            Identity::Finds(Some(name)) => format!(" (the AWS profile `{name}` gives none)"),
            _ => String::new(),
        }
    }
}
