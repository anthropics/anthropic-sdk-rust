// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

//! A user's OAuth login: an access token and a refresh token, stored in a credentials file.

use std::{
    io,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, UNIX_EPOCH},
};

use self::refresh::Refreshed;
use super::{
    AccessToken, Credentials, SignInError, TokenRequest, profiles::StoredCredentials,
    sign_in_error::Detail,
};
use crate::transport::BoxError;

mod refresh;

pub(super) use refresh::InFile;

pub(super) const WORKSPACE_HEADER: &str = "anthropic-workspace-id";

#[derive(Clone)]
pub(super) struct Login {
    /// The base URL for refreshing the login. A client copied with `to_builder` and given another
    /// base URL still refreshes the login at this URL.
    pub(super) base_url: String,
    pub(super) file: PathBuf,
    /// `None` if another program is responsible for refreshing the login.
    pub(super) client_id: Option<String>,
    pub(super) workspace_id: Option<String>,
    /// A refreshed login that could not be saved. It may be the only copy of the new tokens.
    pub(super) unsaved: Arc<Mutex<Option<Refreshed>>>,
    /// The last refresh token that the token endpoint called invalid, and its error.
    pub(super) invalid: Arc<Mutex<Option<(String, SignInError)>>>,
}

impl Credentials for Login {
    async fn token(&self, request: TokenRequest) -> Result<AccessToken, BoxError> {
        self.save_unsaved(request.client()).await?;
        let stored = StoredCredentials::load(&self.file).map_err(|error| self.unreadable(error))?;
        let token = match (&self.client_id, stored.token()) {
            (_, None) => {
                let message = format!("cannot use {}: it has no access_token", self.file.display());
                return Err(self.error(Detail::new(message)).login_hint().into());
            }
            (None, Some(token)) => self.externally_refreshed(token)?,
            (Some(client_id), Some(_)) => {
                if let Some(token) = stored.unexpired_token(request.refused()) {
                    token
                } else {
                    let refreshed = self.refresh(&request, stored, client_id).await;
                    refreshed.map_err(|error| {
                        let file = self.file.display();
                        error.context(&format!("could not refresh the login in {file}"))
                    })?
                }
            }
        };
        Ok(match &self.workspace_id {
            Some(id) => token.header(WORKSPACE_HEADER, id),
            None => token,
        })
    }
}

impl Login {
    fn unreadable(&self, error: io::Error) -> SignInError {
        let is_missing = error.kind() == io::ErrorKind::NotFound;
        let error = self.error(Detail::of(error));
        if is_missing {
            error.login_hint()
        } else {
            error
        }
    }

    /// Fails if `token` has expired, since only another program can refresh it.
    fn externally_refreshed(&self, token: AccessToken) -> Result<AccessToken, SignInError> {
        let problem = if token.expires_at == Some(UNIX_EPOCH) {
            "its expires_at is not a Unix time in seconds"
        } else if token.remaining() == Some(Duration::ZERO) {
            "the access token has expired"
        } else {
            return Ok(token);
        };
        let message = format!("cannot use {}: {problem}", self.file.display());
        Err(self.error(Detail::new(message)).hint("the profile has no client_id, so the program that writes the credentials file must refresh the token"))
    }

    fn error(&self, detail: Detail) -> SignInError {
        let path = self.file.clone();
        SignInError::CredentialsFile { path, detail }
    }
}
