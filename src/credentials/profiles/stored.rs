// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

use std::{
    fmt, io,
    path::Path,
    time::{Duration, SystemTime},
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    config::{UnknownEntries, non_blank},
    files::{self, Access, Lock},
};
use crate::{
    credentials::{AccessToken, TokenRequest, cache::REFRESH_BLOCKING, with_path},
    transport::AsyncSleep,
};

const TYPE: &str = "oauth_token";

/// The `type` value of older files, which is still accepted.
const LEGACY_TYPE: &str = "access_token";

/// The contents of a credentials file. `save` writes back the unknown fields that `load` read.
#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct StoredCredentials {
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<Value>,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    kind: Option<String>,
    #[serde(default)]
    access_token: String,
    /// When the access token expires, or `None` if no expiry is known. If the time in the file
    /// cannot be parsed, this is the Unix epoch, so the token counts as expired.
    #[serde(default, with = "unix_time", skip_serializing_if = "Option::is_none")]
    expires_at: Option<SystemTime>,
    /// The single-use refresh token of an OAuth login.
    #[serde(skip_serializing_if = "Option::is_none")]
    refresh_token: Option<String>,
    /// The workload identity that the token was issued for, and the token's expiry when saved.
    /// Another program may replace the token without updating this field, so the field is
    /// trusted only if the expiry recorded in it still equals `expires_at`.
    #[serde(skip_serializing_if = "Option::is_none")]
    issued_for: Option<Value>,
    #[serde(flatten)]
    unknown: UnknownEntries,
}

impl StoredCredentials {
    /// The error kind is `InvalidData` if it is not a credentials file, and `Unsupported` for
    /// another type or major version.
    pub(crate) fn load(path: &Path) -> io::Result<Self> {
        let refused = |kind, what: &str| io::Error::new(kind, format!("{} {what}", path.display()));
        // serde's error is discarded because it can quote a token.
        let invalid = |_| refused(io::ErrorKind::InvalidData, "is not a credentials file");
        let stored: Value =
            crate::wire::from_slice(&files::read(path, Access::Owner)?).map_err(invalid)?;
        let number = stored["version"].as_number().map(ToString::to_string);
        super::check_version(stored["version"].as_str().or(number.as_deref()))
            .map_err(|error| with_path(error, "read the credentials in", path))?;
        match stored["type"].as_str() {
            None | Some(TYPE | LEGACY_TYPE) => Self::deserialize(stored).map_err(invalid),
            Some(other) => Err(refused(
                io::ErrorKind::Unsupported,
                &format!("has the type {other:?}; this version of the SDK supports {TYPE:?}"),
            )),
        }
    }

    /// Saves the credentials if `unchanged` returns true. `unchanged` reads the file at `path`
    /// when the new contents are ready to replace it. `lock` is the lock of `path`.
    pub(crate) fn save_if(
        &self,
        path: &Path,
        lock: &Lock,
        unchanged: impl FnOnce() -> io::Result<bool>,
    ) -> io::Result<()> {
        let mut stored = self.clone();
        stored.version.get_or_insert_with(|| super::VERSION.into());
        stored.kind = Some(TYPE.to_owned());
        let text = serde_json::to_vec_pretty(&stored)?;
        files::write_if(path, &text, lock, unchanged)
    }

    /// Returns the refresh token, which is empty if there is none.
    pub(crate) fn refresh_token(&self) -> &str {
        self.refresh_token.as_deref().unwrap_or_default().trim()
    }

    /// Replaces the access token, and the refresh token if a new one was issued.
    pub(crate) fn with_new_token(
        mut self,
        token: &AccessToken,
        refresh_token: Option<String>,
    ) -> Self {
        token.value().clone_into(&mut self.access_token);
        self.expires_at = token.expires_at;
        self.refresh_token = non_blank(refresh_token).or(self.refresh_token);
        self
    }

    /// Creates the contents for a token that was issued for `workload`, with the unknown fields of
    /// the `earlier` contents.
    pub(crate) fn exchanged(token: &AccessToken, workload: &Value, earlier: Self) -> Self {
        let mut stored = Self::default().with_new_token(token, None);
        stored.issued_for = Some(json!({ "workload": workload, "expires_at": stored.expiry() }));
        stored.unknown = earlier.unknown;
        // These describe the earlier token.
        let stale = [
            "scope",
            "organization_uuid",
            "organization_name",
            "workspace_id",
            "workspace_name",
        ];
        (stored.unknown.0).retain(|name, _| !stale.contains(&name.as_str()));
        stored
    }

    /// Returns the workload identity that the token is known to belong to.
    pub(crate) fn workload(&self) -> Option<&Value> {
        let entry = self.issued_for.as_ref()?;
        (entry["expires_at"] == self.expiry()).then(|| &entry["workload"])
    }

    /// Returns whether a user's login saved the token.
    pub(crate) fn is_login(&self) -> bool {
        let email = self.unknown.0.get("account_email").and_then(Value::as_str);
        !self.refresh_token().is_empty() || email.is_some_and(|email| !email.trim().is_empty())
    }

    fn expiry(&self) -> Value {
        self.expires_at.map(unix_time::seconds).into()
    }

    pub(crate) fn token(&self) -> Option<AccessToken> {
        let token = Some(self.access_token.trim()).filter(|token| !token.is_empty())?;
        Some(AccessToken {
            expires_at: self.expires_at,
            ..AccessToken::new(token)
        })
    }

    /// Returns the token unless it is about to expire or equals `refused`, which the API rejected.
    pub(crate) fn unexpired_token(&self, refused: Option<&AccessToken>) -> Option<AccessToken> {
        self.token()
            .filter(|token| refused.is_none_or(|refused| refused.value() != token.value()))
            .filter(|token| token.remaining().is_none_or(|left| left > REFRESH_BLOCKING))
    }
}

/// The delays before each new read of the credentials file after the token endpoint rejects a
/// request. Another program may have fetched a token first and still be saving it.
const REREAD_AFTER: [Duration; 4] = [
    Duration::ZERO,
    Duration::from_millis(250),
    Duration::from_secs(1),
    Duration::from_secs(2),
];

/// Reads `file` a few times, until it has a usable token in credentials that `fit` accepts.
pub(crate) async fn saved_elsewhere(
    file: &Path,
    request: &TokenRequest,
    fit: impl Fn(&StoredCredentials) -> bool,
) -> Option<AccessToken> {
    for wait in REREAD_AFTER {
        request.client().async_sleep().sleep(wait).await;
        let now = StoredCredentials::load(file).ok().filter(&fit);
        if let Some(token) = now.and_then(|now| now.unexpired_token(request.refused())) {
            return Some(token);
        }
    }
    None
}

impl fmt::Debug for StoredCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredCredentials")
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// Unix time in seconds.
mod unix_time {
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use serde::{Deserialize as _, Deserializer, Serialize as _, Serializer};
    use serde_json::Value;

    pub(super) fn seconds(time: SystemTime) -> u64 {
        time.duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
    }

    #[expect(clippy::ref_option, reason = "the signature that serde calls")]
    pub(super) fn serialize<S: Serializer>(
        time: &Option<SystemTime>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        time.map(seconds).serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<SystemTime>, D::Error> {
        let time = |value: Value| {
            let seconds = value.as_f64().or_else(|| value.as_str()?.parse().ok())?;
            UNIX_EPOCH.checked_add(Duration::try_from_secs_f64(seconds).ok()?)
        };
        let value = Option::<Value>::deserialize(deserializer)?;
        Ok(value.map(|value| time(value).unwrap_or(UNIX_EPOCH)))
    }
}
