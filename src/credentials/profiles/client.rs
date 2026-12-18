// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

use super::{
    ProfileConfig,
    config::non_blank,
    resolve::{resolve, resolve_named},
};
use crate::{
    ClientBuilder,
    credentials::{SignInError, env::Env},
    dispatch::validate_base_url,
};

impl ClientBuilder {
    /// Authenticates with a saved profile.
    ///
    /// A profile contains the settings of a [workload identity](crate::credentials::WorkloadIdentity)
    /// or of an OAuth login: the tokens that `ant auth login` saves (`ant` is Anthropic's
    /// command-line tool).
    ///
    /// ```no_run
    /// # use anthropic::Client;
    /// # fn build() -> Result<(), anthropic::ConfigError> {
    /// # #[cfg(feature = "reqwest")]
    /// let client = Client::builder().profile("staging").build()?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// The profile is the file `configs/<name>.json` in the directory that
    /// [`ConfigDir::from_env`](super::ConfigDir::from_env) returns. Its tokens are in a separate
    /// credentials file, by default `credentials/<name>.json` in the same directory.
    /// Missing fields are [filled from the environment](ProfileConfig::fill_from_env), and a leading
    /// `~` in a path is replaced with the home directory.
    ///
    /// The client's base URL is the first of these that is set:
    ///
    /// 1. The builder's [`base_url`](Self::base_url), which [`from_env`](Self::from_env) takes
    ///    from `ANTHROPIC_BASE_URL`.
    /// 2. The profile's `base_url`.
    /// 3. `ANTHROPIC_BASE_URL`, which this method reads even after
    ///    [`Client::builder`](crate::Client::builder).
    ///
    /// If the profile has a `base_url`, token requests are sent to that URL even when the client
    /// uses another base URL. Otherwise they are sent to the client's base URL, so a gateway at
    /// that URL sees the secrets in them. The client's base URL and the profile's `base_url` must
    /// each use https or point to localhost.
    ///
    /// For an OAuth login with a `client_id`, the client refreshes the tokens when the access token
    /// expires and saves the new ones, so the directory of the credentials file must be writable.
    /// Without a `client_id`, another program must refresh them, and the client reads the file again
    /// whenever it needs a new access token.
    ///
    /// A refresh token usually works only once. If the program or the runtime ends during a
    /// refresh, the new tokens can be lost, and you must then run `ant auth login` again. In a tokio
    /// runtime, a task runs the refresh too, so it finishes even if its request is dropped or times
    /// out. Elsewhere, it waits for the next request, and dropping the client can lose the new
    /// tokens. If the credentials file is a symlink, its target is updated. The refresh bypasses the
    /// client's [middleware](crate::middleware), default query parameters and default headers,
    /// except `user-agent`.
    ///
    /// Before the client replaces a credentials file with refreshed tokens, it checks that the file
    /// still has the refresh token that it used. It leaves the file as it is if the file is missing
    /// or has another refresh token, as after a logout or a new login. For the check and the
    /// replacement, the client holds an exclusive lock on `<credentials file>.lock`, a file that
    /// it creates in the same directory. It waits up to five seconds for a program that holds this
    /// lock. If it cannot open or lock that file in this time, it writes the credentials file
    /// without the lock. A login or a logout between the check and the replacement is lost if the
    /// client wrote without the lock, or if the other program does not take it.
    ///
    /// `build` reads the profile with blocking I/O. It returns [`ConfigError::Credentials`] if the
    /// profile is missing, unreadable or invalid, or if `ANTHROPIC_CONFIG_DIR` is a relative path.
    /// It returns [`ConfigError::ConflictingCredentials`] if another credential, such as an API
    /// key, is also set on the builder.
    ///
    /// On Unix, a profile whose mode lets the group or others write is rejected, and a credentials
    /// file whose mode gives them any access is not read, so give it the mode 600. There is no
    /// such check on Windows. Owners and directories are not checked, so keep the config directory
    /// where only you can write.
    ///
    /// The credentials file is not read until the first request. For an OAuth login, that request
    /// fails with [`RequestError::Credentials`] if the file cannot be used.
    ///
    /// [`ConfigError::Credentials`]: crate::ConfigError::Credentials
    /// [`ConfigError::ConflictingCredentials`]: crate::ConfigError::ConflictingCredentials
    /// [`RequestError::Credentials`]: crate::error::RequestError::Credentials
    pub fn profile(self, name: impl Into<String>) -> Self {
        let name = name.into();
        self.look_up("profile", move |base_url| {
            let found = resolve_named(&Env::Process, &name, base_url)
                .map_err(SignInError::into_config_error)?;
            // An invalid `base_url` of the profile has failed already.
            if let Some(base_url) = &found.base_url {
                validate_base_url(base_url, "ANTHROPIC_BASE_URL")?;
            }
            Ok(Some(found))
        })
    }

    /// Authenticates with a [profile](Self::profile) built in code.
    ///
    /// ```no_run
    /// use anthropic::{
    ///     Client,
    ///     credentials::profiles::{ProfileConfig, UserOAuth},
    /// };
    ///
    /// # fn build() -> Result<(), anthropic::ConfigError> {
    /// let login = UserOAuth::new("/srv/app/login.json")
    ///     .client_id("00000000-0000-0000-0000-000000000000");
    /// # #[cfg(feature = "reqwest")]
    /// let client = Client::builder()
    ///     .profile_config(ProfileConfig::new(login))
    ///     .build()?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// The profile's `base_url` takes precedence over `ANTHROPIC_BASE_URL` and over a base URL that
    /// [`Client::to_builder`](crate::Client::to_builder) copied, but not over one set with
    /// [`base_url`](Self::base_url) on this builder.
    ///
    /// A workload identity without a `credentials_path` caches tokens only in memory.
    ///
    /// If a workload identity has no `identity_token`, the client reads
    /// `ANTHROPIC_IDENTITY_TOKEN_FILE` or `ANTHROPIC_IDENTITY_TOKEN`. Other missing fields are
    /// filled from the environment only if you call [`ProfileConfig::fill_from_env`].
    #[doc(alias = "config")]
    pub fn profile_config(mut self, config: ProfileConfig) -> Self {
        if non_blank(config.base_url.clone()).is_some() {
            self.drop_copied_base_url();
        }
        self.look_up("profile_config", move |base_url| {
            resolve(&Env::Process, config.clone(), base_url, None)
                .map(Some)
                .map_err(|error| {
                    error
                        .context("the profile given to ClientBuilder::profile_config")
                        .into_config_error()
                })
        })
    }
}
