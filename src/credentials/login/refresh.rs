// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

//! The refresh of a login. A refresh token works only once, so the new one must not be lost.

use std::{
    io,
    path::PathBuf,
    sync::{
        Arc, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

#[cfg(all(feature = "rt-tokio", not(target_family = "wasm")))]
use futures_util::{FutureExt as _, future::select};
use http::StatusCode;

use super::Login;
use crate::{
    Client,
    credentials::{
        AccessToken, OAuthErrorCode, SignInError, TokenRequest,
        profiles::{self, StoredCredentials, saved_elsewhere},
        sign_in_error::Detail,
        token_endpoint::{self, Grant},
    },
};

/// A refresh token, and the file that it was read from.
#[derive(Clone)]
pub(in crate::credentials) struct InFile {
    file: PathBuf,
    refresh_token: String,
    withheld: Arc<AtomicBool>,
}

impl InFile {
    /// Returns whether the file still has the refresh token. If not, the token is not sent.
    pub(in crate::credentials) fn is_current(&self) -> bool {
        let is_current = StoredCredentials::load(&self.file)
            .is_ok_and(|now| now.refresh_token() == self.refresh_token);
        self.withheld.store(!is_current, Ordering::Relaxed);
        is_current
    }
}

pub(in crate::credentials) struct Refreshed {
    credentials: StoredCredentials,
    /// The refresh token that was used to obtain `credentials`.
    spent: String,
}

impl Login {
    pub(super) async fn refresh(
        &self,
        request: &TokenRequest,
        stored: StoredCredentials,
        client_id: &str,
    ) -> Result<AccessToken, SignInError> {
        if let Some((token, error)) = &*self.invalid()
            && token == stored.refresh_token()
        {
            return Err(error.clone());
        }
        let refreshable = if stored.refresh_token().is_empty() {
            let error = self.error(Detail::new("it has no refresh_token"));
            Err(error.login_hint())
        } else {
            // A refresh token is single-use, so check first that the next one can be saved.
            profiles::check_writable(&self.real_file()).map_err(|error| {
                self.error(Detail::of(error)).hint(
                    "make sure that the file's directory is writable and the disk is not full, or remove client_id from the profile if another program refreshes the login",
                )
            })
        };
        if let Err(error) = refreshable {
            // The token is used while it lasts. If the API rejected it, the caller gets that error.
            let token = stored.token();
            return token
                .filter(|token| token.remaining() != Some(Duration::ZERO))
                .ok_or(error);
        }
        let client = request.client().clone();
        let sent = stored.refresh_token().to_owned();
        let withheld = Arc::new(AtomicBool::new(false));
        let renewal =
            self.clone()
                .renew(client, stored, client_id.to_owned(), Arc::clone(&withheld));
        match to_the_end(renewal, request.client()).await {
            Ok(token) => Ok(token),
            Err(error) if is_rejection(&error) => {
                // Another program that uses this login may have refreshed it first.
                let found = saved_elsewhere(&self.file, request, |_| true).await;
                found.ok_or_else(|| {
                    let error = error.login_hint();
                    if let SignInError::ErrorResponse {
                        code: Some(OAuthErrorCode::InvalidGrant),
                        ..
                    } = &error
                    {
                        *self.invalid() = Some((sent, error.clone()));
                    }
                    error
                })
            }
            Err(error @ SignInError::CredentialsFile { .. }) => Err(error),
            Err(error) => {
                // Earlier attempts were retried only because they did not use the refresh token.
                let error = if withheld.load(Ordering::Relaxed) {
                    self.changed()
                } else {
                    error
                };
                let now = match StoredCredentials::load(&self.file) {
                    // It is being written, and may get the same refresh token again.
                    Err(cause) if cause.kind() == io::ErrorKind::InvalidData => return Err(error),
                    loaded => loaded.map_err(|cause| self.unreadable(cause))?,
                };
                now.unexpired_token(request.refused()).ok_or_else(|| {
                    if now.refresh_token() == sent {
                        error
                    } else {
                        self.changed()
                    }
                })
            }
        }
    }

    /// Sends the refresh token and saves the new tokens. `withheld` is set to whether the last
    /// attempt held the refresh token back because the file had changed.
    async fn renew(
        self,
        client: Client,
        stored: StoredCredentials,
        client_id: String,
        withheld: Arc<AtomicBool>,
    ) -> Result<AccessToken, SignInError> {
        let grant = Grant::Login {
            refresh_token: stored.refresh_token(),
            client_id: &client_id,
            in_file: InFile {
                file: self.file.clone(),
                refresh_token: stored.refresh_token().to_owned(),
                withheld,
            },
        };
        let issued = token_endpoint::exchange(&client, &self.base_url, &grant).await?;
        // The new tokens wait in `unsaved`, so that they are not lost if this future is dropped
        // while it waits for the file's lock.
        *self.unsaved() = Some(Refreshed {
            spent: stored.refresh_token().to_owned(),
            credentials: stored.with_new_token(&issued.token, issued.refresh_token),
        });
        self.save_unsaved(&client).await?;
        Ok(issued.token)
    }

    /// Saves the refreshed login in `unsaved`, unless the file was removed or no longer has the
    /// refresh token that was used (the user logged out or in again, or another program refreshed
    /// the login).
    pub(super) async fn save_unsaved(&self, client: &Client) -> Result<(), SignInError> {
        let is_unsaved = self.unsaved().is_some();
        if !is_unsaved {
            return Ok(());
        }
        let file = self.real_file();
        let lock = profiles::lock(&file, &client.async_sleep()).await;
        let Some(refreshed) = self.unsaved().take() else {
            return Ok(());
        };
        let unchanged = || match StoredCredentials::load(&file) {
            Ok(now) => Ok(now.refresh_token() == refreshed.spent),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        };
        let saved = refreshed.credentials.save_if(&file, &lock, unchanged);
        saved.map_err(|error| {
            *self.unsaved() = Some(refreshed);
            // No request may be left to return the error.
            tracing::warn!(target: "anthropic::credentials", %error, "could not save the refreshed login");
            self.error(Detail::of(error))
                .context("could not save the refreshed login")
                .hint("the client retries the save when it next needs a token; the refreshed login is lost if the program exits before then")
        })
    }

    fn changed(&self) -> SignInError {
        let changed = Detail::new("another program changed the file meanwhile");
        self.error(changed.retryable())
            .hint("send the request again")
    }

    /// Resolves symlinks. Replacing a symlink would leave the used refresh token in its target.
    fn real_file(&self) -> PathBuf {
        self.file.canonicalize().unwrap_or(self.file.clone())
    }

    fn invalid(&self) -> MutexGuard<'_, Option<(String, SignInError)>> {
        self.invalid.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn unsaved(&self) -> MutexGuard<'_, Option<Refreshed>> {
        self.unsaved.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Awaits `renewal`. In a tokio runtime, a task also runs it, so it finishes even if the returned
/// future is dropped.
async fn to_the_end(
    renewal: impl Future<Output = Result<AccessToken, SignInError>> + Send + 'static,
    #[allow(unused_variables, reason = "only the task needs it")] client: &Client,
) -> Result<AccessToken, SignInError> {
    #[cfg(all(feature = "rt-tokio", not(target_family = "wasm")))]
    if let Ok(runtime) = tokio::runtime::Handle::try_current() {
        let renewal = tracing::Instrument::in_current_span(renewal);
        if client.inner.config.http_is_default {
            return runtime.spawn(renewal).await.unwrap_or_else(|ended| {
                let detail = Detail::new(if ended.is_panic() {
                    "the refresh panicked"
                } else {
                    "the tokio runtime ended during the refresh; send the request again"
                });
                Err(SignInError::NoResponse { detail })
            });
        }
        // Another HTTP client may depend on the caller's task, so that task polls first. It also
        // keeps polling, because the runtime may be blocked until the request ends.
        let renewal = renewal.shared();
        // Awaiting the task wakes the caller if the task panics, which `Shared` does not do.
        let task = async { runtime.spawn(renewal.clone()).await };
        select(renewal.clone(), std::pin::pin!(task)).await;
        return renewal.await;
    }
    renewal.await
}

fn is_rejection(error: &SignInError) -> bool {
    matches!(
        error.error_status(),
        Some(StatusCode::BAD_REQUEST | StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)
    )
}
