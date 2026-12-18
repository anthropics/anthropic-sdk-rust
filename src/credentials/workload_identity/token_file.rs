// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

//! The file in which a workload identity caches its access token.

use std::{
    io,
    path::PathBuf,
    sync::{Arc, OnceLock},
};

use super::{WorkloadIdentity, exchange::is_unauthorized};
use crate::credentials::{
    AccessToken, SignInError, TokenRequest,
    profiles::{self, StoredCredentials, saved_elsewhere},
    token_endpoint,
};

#[derive(Debug)]
pub(super) struct CacheFile {
    path: PathBuf,
    /// The base URL of the server that issued the cached token.
    base_url: OnceLock<String>,
}

impl WorkloadIdentity {
    /// Caches tokens in `path`, but only those issued by the server at `base_url`. `None` means the
    /// base URL of the first token request.
    pub(in crate::credentials) fn cache_file(
        mut self,
        path: PathBuf,
        base_url: Option<String>,
    ) -> Self {
        let base_url = base_url.map(OnceLock::from).unwrap_or_default();
        self.cache_file = Some(Arc::new(CacheFile { path, base_url }));
        self
    }

    pub(super) async fn cached_or_exchanged(
        &self,
        request: &TokenRequest,
    ) -> Result<AccessToken, SignInError> {
        let Some(cache) = &self.cache_file else {
            return self.exchange(request.client()).await;
        };
        let base_url = match &self.base_url {
            Some(base_url) => {
                token_endpoint::canonical(base_url).map_err(|error| self.with_hints(error))?
            }
            None => request.client().base_url().to_owned(),
        };
        let Some(stored) = cache.load(&base_url) else {
            return self.exchange(request.client()).await;
        };
        let workload = serde_json::json!([
            self.federation_rule_id,
            self.organization_id,
            self.service_account_id,
            self.workspace_id,
            base_url,
        ]);
        let fits = |stored: &StoredCredentials| stored.workload() == Some(&workload);
        if fits(&stored)
            && let Some(token) = stored.unexpired_token(request.refused())
        {
            return Ok(token);
        }
        let token = match self.exchange(request.client()).await {
            // An identity token may work only once, and another program may have used it first.
            Err(error) if is_unauthorized(&error) => {
                let found = saved_elsewhere(&cache.path, request, fits).await;
                return found.ok_or(error);
            }
            token => token?,
        };
        let lock = profiles::lock(&cache.path, &request.client().async_sleep()).await;
        // A token that expired while its exchange was paused, or while the lock was awaited, must
        // not replace a newer one, and no token may replace a login that was saved meanwhile.
        if token.remaining().is_some_and(|left| !left.is_zero())
            && let Some(now) = cache.load(&base_url)
            && let Err(error) = StoredCredentials::exchanged(&token, &workload, now).save_if(
                &cache.path,
                &lock,
                || Ok(cache.load(&base_url).is_some()),
            )
        {
            tracing::warn!(
                target: "anthropic::credentials",
                %error,
                "could not write the credentials file that caches the access token"
            );
        }
        Ok(token)
    }
}

impl CacheFile {
    /// Returns the contents of the file, or empty ones if there is no file. Returns `None` if the
    /// file must be left alone or is not for tokens of `base_url`.
    fn load(&self, base_url: &str) -> Option<StoredCredentials> {
        if self.base_url.get_or_init(|| base_url.to_owned()) != base_url {
            return None;
        }
        match StoredCredentials::load(&self.path) {
            Ok(stored) if stored.is_login() => {
                tracing::warn!(
                    target: "anthropic::credentials",
                    path = %self.path.display(),
                    "the credentials file contains an OAuth login, so the access token is not cached there"
                );
                None
            }
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                tracing::warn!(
                    target: "anthropic::credentials",
                    %error,
                    "could not use the credentials file that caches the access token"
                );
                None
            }
            stored => Some(stored.unwrap_or_default()),
        }
    }
}
