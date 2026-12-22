// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

//! What the `google_cloud` and `vertex` clients share: the builder methods and the credential.

pub(super) mod credential;
#[cfg(any(feature = "google-cloud", feature = "vertex"))]
mod library;

use std::fmt;

use self::credential::GoogleAuth;
use super::{
    Builder, Platform,
    settings::{EnvSnapshot, omit_auth},
};
use crate::credentials::{Credentials, SharedCredentials};

/// The type parameter that makes a [`Builder`] build clients for the Google platform `S`.
///
/// Each Google module has the alias `ClientBuilder`, so you rarely need to name this type.
#[derive(Clone, Debug)]
pub struct GooglePlatform<S> {
    project: Option<String>,
    /// `None` if no credential was chosen.
    pub(super) auth: Option<GoogleAuth>,
    pub(super) env: EnvSnapshot,
    pub(super) service: S,
}

impl<S: Default> Default for Builder<GooglePlatform<S>>
where
    GooglePlatform<S>: Platform,
{
    fn default() -> Self {
        Self::new()
    }
}

impl<S> Builder<GooglePlatform<S>>
where
    GooglePlatform<S>: Platform,
{
    /// Creates a builder that ignores the environment variables listed in the module docs and all
    /// other `ANTHROPIC_*` variables.
    ///
    /// It does not look for credentials either. To use Application Default Credentials, pass
    /// [`Auth::Default`] to `auth`.
    pub fn new() -> Self
    where
        S: Default,
    {
        Self::for_platform(GooglePlatform {
            project: None,
            auth: None,
            env: EnvSnapshot::default(),
            service: S::default(),
        })
    }

    /// Sets the ID of the Google Cloud project.
    ///
    /// With `from_env`, the default comes from the variables that the module docs list.
    ///
    /// With [`Auth::Default`], the client otherwise looks for one at the first request: in the
    /// credentials file, then on Vertex AI in the quota project. Without a credentials file, it
    /// asks the metadata server. The request fails if none of these names a project.
    ///
    /// With any other credential, `build` returns an error if there is no project. On
    /// `google_cloud`, a custom base URL needs no project.
    #[doc(alias = "project_id")]
    pub fn project(mut self, project: impl Into<String>) -> Self {
        self.platform.project = Some(project.into().trim().to_owned());
        self
    }

    /// Sets the credential. It replaces any that was set before. With `from_env`, the default is
    /// `Auth::Default`, which needs the Cargo feature `vertex` or `google-cloud`.
    ///
    /// If an access token is blank, `build` returns an error.
    #[doc(alias("credentials", "access_token", "without_auth"))]
    pub fn auth(mut self, auth: impl Into<Auth>) -> Self {
        let Some(auth) = GoogleAuth::of(auth.into()) else {
            return omit_auth(self);
        };
        self.host_credential_set();
        self.platform.auth = Some(auth);
        self
    }
}

/// The credential of a Google client, for the builder method `auth`.
#[derive(Clone)]
#[non_exhaustive]
pub enum Auth {
    /// Uses [Application Default Credentials]: the file that `GOOGLE_APPLICATION_CREDENTIALS`
    /// names, then the file saved by `gcloud auth application-default login` (in `CLOUDSDK_CONFIG`,
    /// if that is set), then the metadata server of the Google Cloud machine (at `GCE_METADATA_HOST`,
    /// if that is set). They are loaded at the first request, and `client.authorization().await`
    /// checks them sooner.
    ///
    /// On Vertex AI, the quota project is sent as `x-goog-user-project`. It comes from
    /// `GOOGLE_CLOUD_QUOTA_PROJECT` or the file.
    ///
    /// `google-cloud-auth` fetches and renews the tokens, in a task on the Tokio runtime of the
    /// request that loaded the credentials. Keep that runtime running. If it ends, the next request
    /// loads the credentials again, which fetches a new token. If it is idle, a request from another
    /// runtime can time out once the token has expired.
    ///
    /// `google-cloud-auth` has its own HTTP client, which brings rustls whatever TLS feature you
    /// chose and ignores the builder's `proxy`. If you set `HTTP_PROXY` on a Google Cloud machine,
    /// add `metadata.google.internal` to `NO_PROXY`.
    ///
    /// [Application Default Credentials]: https://cloud.google.com/docs/authentication/application-default-credentials
    #[cfg(any(feature = "google-cloud", feature = "vertex"))]
    Default,
    /// Sends a fixed access token, which is not refreshed. Also set the project.
    AccessToken(String),
    /// Sends access tokens from this source. Also set the project.
    ///
    /// Credentials of the `google-cloud-auth` crate convert into it. Build them on a Tokio runtime
    /// that keeps running.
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
    /// from any other type that implements this crate's [`Credentials`] trait.
    ///
    /// ```
    /// # #[cfg(feature = "vertex-no-google-auth")]
    /// use anthropic::{credentials::TokenFile, platforms::vertex::Auth};
    ///
    /// # #[cfg(feature = "vertex-no-google-auth")]
    /// let auth = Auth::token_provider(TokenFile::new("/run/secrets/google"));
    /// ```
    #[doc(alias = "bearer_token_provider")]
    pub fn token_provider(provider: impl Credentials) -> Self {
        Self::TokenProvider(SharedCredentials::new(provider))
    }
}

impl fmt::Debug for Auth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            #[cfg(any(feature = "google-cloud", feature = "vertex"))]
            Self::Default => "Default",
            Self::AccessToken(_) => "AccessToken(..)",
            Self::TokenProvider(_) => "TokenProvider(..)",
            Self::None => "None",
        })
    }
}
