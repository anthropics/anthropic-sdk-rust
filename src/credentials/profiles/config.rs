// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

use std::{fmt, io, path::PathBuf};

use serde::{Deserialize, Deserializer, Serialize, de};
use serde_json::{Map, Value};

use super::ConfigDir;
use crate::{
    credentials::{FileError, env::Env},
    dispatch::redacted_url,
};

/// The contents of a [profile](super): how to authenticate, and which base URL, organization and
/// workspace to use.
///
/// It deserializes from the format of a profile file, `configs/<name>.json` in a [`ConfigDir`].
/// Deserializing it does not check the file's `version` entry. [`ConfigDir::load`] does, and fails
/// for a file of a later major version.
///
/// ```
/// use anthropic::credentials::profiles::{IdentityTokenSource, OidcFederation, ProfileConfig};
///
/// let workload = ProfileConfig::new(
///     OidcFederation::new("fdrl_01AbCdEfGhIjKlMnOpQrSt")
///         .service_account_id("svac_01AbCdEfGhIjKlMnOpQrSt")
///         .identity_token(IdentityTokenSource::file("/var/run/secrets/anthropic.com/token")),
/// )
/// .organization_id("00000000-0000-0000-0000-000000000000");
/// ```
#[derive(Clone, Deserialize)]
#[non_exhaustive]
pub struct ProfileConfig {
    /// How to authenticate.
    pub authentication: Authentication,
    /// The base URL of the API, if not the default. Requests for tokens always go to this URL if it
    /// is set. For API requests, [`base_url`](crate::ClientBuilder::base_url) on the builder
    /// overrides it. For a saved profile, see [`profile`](crate::ClientBuilder::profile).
    pub base_url: Option<String>,
    /// The organization id. It is required for a
    /// [workload identity](crate::credentials::WorkloadIdentity).
    pub organization_id: Option<String>,
    /// The workspace id.
    pub workspace_id: Option<String>,
    /// The file that the profile was read from. Set by `ConfigDir::load`.
    #[serde(skip)]
    pub(super) path: Option<PathBuf>,
    /// The credentials file to use if `credentials_path` is unset. Set by `ConfigDir::load`.
    #[serde(skip)]
    pub(super) default_login_path: Option<PathBuf>,
}

impl ProfileConfig {
    /// Creates a profile for a workload identity ([`OidcFederation`]) or an OAuth login
    /// ([`UserOAuth`]).
    #[must_use]
    pub fn new(authentication: impl Into<Authentication>) -> Self {
        Self {
            authentication: authentication.into(),
            base_url: None,
            organization_id: None,
            workspace_id: None,
            path: None,
            default_login_path: None,
        }
    }

    /// Loads the profile named by `ANTHROPIC_PROFILE`, or else the
    /// [active profile](ConfigDir::active_profile).
    ///
    /// The profile is read from the directory that [`ConfigDir::from_env`] returns, and missing
    /// fields are [filled from the environment](Self::fill_from_env). This does blocking I/O.
    ///
    /// # Errors
    ///
    /// Returns the error of [`ConfigDir::from_env`], [`ConfigDir::active_profile`] or
    /// [`ConfigDir::load`] if one of them fails.
    #[doc(alias = "load_config")]
    pub fn from_env() -> io::Result<Self> {
        let env = Env::Process;
        let dir = ConfigDir::from_vars(&env)?;
        let (name, hint) = match env.text("ANTHROPIC_PROFILE") {
            Some(name) => (name, "ANTHROPIC_PROFILE selects this profile"),
            None => (dir.active_profile()?, "this is the active profile"),
        };
        let config = dir.load(&name).map_err(|error| {
            let message = format!("{error}; {hint}");
            io::Error::new(error.kind(), FileError { message, error })
        })?;
        Ok(config.fill_from_env())
    }

    /// Fills missing fields from environment variables. A blank field counts as missing.
    ///
    /// It reads `ANTHROPIC_BASE_URL`, `ANTHROPIC_ORGANIZATION_ID`, `ANTHROPIC_WORKSPACE_ID` and
    /// `ANTHROPIC_SCOPE`. For a workload identity, it also reads `ANTHROPIC_FEDERATION_RULE_ID`,
    /// `ANTHROPIC_SERVICE_ACCOUNT_ID` and `ANTHROPIC_IDENTITY_TOKEN_FILE`. It does not copy
    /// `ANTHROPIC_IDENTITY_TOKEN` into the profile, but the client reads that variable if the
    /// profile has no [`identity_token`](OidcFederation::identity_token).
    #[must_use]
    pub fn fill_from_env(mut self) -> Self {
        let env = Env::Process;
        self.base_url = non_blank(self.base_url).or_else(|| env.text("ANTHROPIC_BASE_URL"));
        self.fill_from(&env)
    }

    /// Sets the base URL of the API.
    #[must_use]
    pub fn base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = Some(base_url.into());
        self
    }

    /// Sets the organization id.
    #[must_use]
    pub fn organization_id(mut self, organization_id: impl Into<String>) -> Self {
        self.organization_id = Some(organization_id.into());
        self
    }

    /// Sets the workspace id.
    #[must_use]
    pub fn workspace_id(mut self, workspace_id: impl Into<String>) -> Self {
        self.workspace_id = Some(workspace_id.into());
        self
    }

    /// Like `fill_from_env`, but skips `ANTHROPIC_BASE_URL`. For a saved profile, that variable
    /// is applied to the client and not copied into the profile.
    pub(in crate::credentials) fn fill_from(mut self, env: &Env) -> Self {
        let fill = |value: &mut Option<String>, name| {
            *value = non_blank(value.take()).or_else(|| env.text(name));
        };
        fill(&mut self.organization_id, "ANTHROPIC_ORGANIZATION_ID");
        fill(&mut self.workspace_id, "ANTHROPIC_WORKSPACE_ID");
        match &mut self.authentication {
            Authentication::OidcFederation(workload) => {
                fill(
                    &mut workload.federation_rule_id,
                    "ANTHROPIC_FEDERATION_RULE_ID",
                );
                fill(
                    &mut workload.service_account_id,
                    "ANTHROPIC_SERVICE_ACCOUNT_ID",
                );
                fill(&mut workload.scope, "ANTHROPIC_SCOPE");
                workload.identity_token = workload.identity_token.take().or_else(|| {
                    let path = env.path("ANTHROPIC_IDENTITY_TOKEN_FILE")?;
                    Some(IdentityTokenSource::file(path))
                });
            }
            Authentication::UserOAuth(login) => fill(&mut login.scope, "ANTHROPIC_SCOPE"),
            Authentication::Unknown(_) => {}
        }
        self
    }
}

impl fmt::Debug for ProfileConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProfileConfig")
            .field("authentication", &self.authentication)
            .field("base_url", &self.base_url.as_deref().map(redacted_url))
            .field("organization_id", &self.organization_id)
            .field("workspace_id", &self.workspace_id)
            .field("default_login_path", &self.default_login_path)
            .finish_non_exhaustive()
    }
}

/// How a profile authenticates.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Authentication {
    /// As a [workload identity](crate::credentials::WorkloadIdentity), with an OIDC identity
    /// token.
    OidcFederation(OidcFederation),
    /// As a user, with the OAuth login that the `ant` CLI (Anthropic's command-line tool) saves.
    UserOAuth(UserOAuth),
    /// An authentication type that this version of the SDK does not support. A client cannot
    /// authenticate with it.
    Unknown(UnknownAuthentication),
}

impl Authentication {
    /// Returns the value of the JSON field `type`, such as `oidc_federation`.
    #[must_use]
    pub fn kind(&self) -> &str {
        match self {
            Self::OidcFederation(_) => "oidc_federation",
            Self::UserOAuth(_) => "user_oauth",
            Self::Unknown(UnknownAuthentication { kind, .. }) => kind,
        }
    }

    pub(super) fn unknown_keys(&self) -> impl Iterator<Item = &String> {
        match self {
            Self::OidcFederation(OidcFederation { unknown, .. })
            | Self::UserOAuth(UserOAuth { unknown, .. })
            | Self::Unknown(UnknownAuthentication { unknown, .. }) => unknown.0.keys(),
        }
    }
}

impl<'de> Deserialize<'de> for Authentication {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let Object(mut entries) = Object::deserialize(deserializer)?;
        let kind = entries
            .get("type")
            .ok_or_else(|| de::Error::missing_field("type"))?;
        let kind = String::deserialize(kind).map_err(de::Error::custom)?;
        entries.retain(|key, _| key != "type");
        match kind.as_str() {
            "oidc_federation" => {
                OidcFederation::deserialize(Value::Object(entries)).map(Self::from)
            }
            "user_oauth" => UserOAuth::deserialize(Value::Object(entries)).map(Self::from),
            _ => Ok(Self::Unknown(UnknownAuthentication {
                kind,
                unknown: UnknownEntries(entries),
            })),
        }
        .map_err(de::Error::custom)
    }
}

/// An [`Authentication`] type that this version does not know. [`Authentication::kind`] returns its
/// name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnknownAuthentication {
    kind: String,
    unknown: UnknownEntries,
}

impl From<OidcFederation> for Authentication {
    fn from(workload: OidcFederation) -> Self {
        Self::OidcFederation(workload)
    }
}

impl From<UserOAuth> for Authentication {
    fn from(login: UserOAuth) -> Self {
        Self::UserOAuth(login)
    }
}

/// The settings of a [workload identity](crate::credentials::WorkloadIdentity) in a
/// profile.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct OidcFederation {
    /// The id (`fdrl_…`) of the federation rule, which determines which identity tokens your
    /// organization accepts.
    pub federation_rule_id: Option<String>,
    /// The id (`svac_…`) of the service account to act as.
    pub service_account_id: Option<String>,
    /// Where the identity token comes from. If unset, the client reads
    /// `ANTHROPIC_IDENTITY_TOKEN_FILE` or `ANTHROPIC_IDENTITY_TOKEN`.
    pub identity_token: Option<IdentityTokenSource>,
    /// The OAuth scope that you expect the federation rule to grant. The client ignores it, and
    /// the rule determines the actual scope.
    pub scope: Option<String>,
    /// The file in which access tokens are cached, so that other programs and later runs can
    /// [reuse them](crate::credentials::WorkloadIdentity::credentials_path). If unset, it is
    /// `credentials/<name>.json`, or with [`profile_config`](crate::ClientBuilder::profile_config)
    /// there is no file.
    pub credentials_path: Option<PathBuf>,
    #[serde(flatten)]
    unknown: UnknownEntries,
}

impl OidcFederation {
    /// Creates the settings for the federation rule with this id (`fdrl_…`).
    #[must_use]
    pub fn new(federation_rule_id: impl Into<String>) -> Self {
        Self {
            federation_rule_id: Some(federation_rule_id.into()),
            service_account_id: None,
            identity_token: None,
            scope: None,
            credentials_path: None,
            unknown: UnknownEntries::default(),
        }
    }

    /// Sets the id (`svac_…`) of the service account to act as.
    #[must_use]
    pub fn service_account_id(mut self, service_account_id: impl Into<String>) -> Self {
        self.service_account_id = Some(service_account_id.into());
        self
    }

    /// Sets where the identity token comes from.
    #[must_use]
    pub fn identity_token(mut self, identity_token: IdentityTokenSource) -> Self {
        self.identity_token = Some(identity_token);
        self
    }

    /// Sets the OAuth scope that you expect the federation rule to grant. The client ignores it.
    #[must_use]
    pub fn scope(mut self, scope: impl Into<String>) -> Self {
        self.scope = Some(scope.into());
        self
    }

    /// Sets the file in which access tokens are cached. If unset, it is `credentials/<name>.json`,
    /// or with [`profile_config`](crate::ClientBuilder::profile_config) there is no file.
    #[must_use]
    pub fn credentials_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.credentials_path = Some(path.into());
        self
    }
}

/// Where a profile's identity token comes from. This version of the SDK supports only files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdentityTokenSource {
    pub(super) source: String,
    pub(super) path: Option<PathBuf>,
}

impl IdentityTokenSource {
    pub(super) const FILE: &str = "file";

    /// Creates a source for the file at `path`, which is read again for each new access token.
    #[must_use]
    pub fn file(path: impl Into<PathBuf>) -> Self {
        Self {
            source: Self::FILE.to_owned(),
            path: Some(path.into()),
        }
    }
}

impl<'de> Deserialize<'de> for IdentityTokenSource {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Fields {
            source: String,
            path: Option<PathBuf>,
        }

        let Object(entries) = Object::deserialize(deserializer)?;
        let Fields { source, path } =
            Fields::deserialize(Value::Object(entries)).map_err(de::Error::custom)?;
        Ok(Self { source, path })
    }
}

/// The settings of a user's OAuth login in a profile.
///
/// An OAuth login is an access token and a refresh token, which the `ant` CLI (Anthropic's
/// command-line tool) saves in the profile's credentials file when you run `ant auth login`.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct UserOAuth {
    /// The OAuth client id for refreshing the tokens. If unset, another program must keep the
    /// credentials file up to date.
    pub client_id: Option<String>,
    /// The OAuth scope that was granted. The client ignores it.
    pub scope: Option<String>,
    /// The Claude Console URL that the `ant` CLI uses to log in. The client ignores it.
    pub console_url: Option<String>,
    /// The path of the credentials file. If it is unset in a profile that is loaded from a
    /// [`ConfigDir`], the file is `credentials/<name>.json`.
    pub credentials_path: Option<PathBuf>,
    #[serde(flatten)]
    unknown: UnknownEntries,
}

impl UserOAuth {
    /// Creates the settings of a login that is saved in the credentials file at this path.
    #[must_use]
    pub fn new(credentials_path: impl Into<PathBuf>) -> Self {
        Self {
            client_id: None,
            scope: None,
            console_url: None,
            credentials_path: Some(credentials_path.into()),
            unknown: UnknownEntries::default(),
        }
    }

    /// Sets the OAuth client id for refreshing the tokens.
    #[must_use]
    pub fn client_id(mut self, client_id: impl Into<String>) -> Self {
        self.client_id = Some(client_id.into());
        self
    }

    /// Sets the OAuth scope that was granted. The client ignores it.
    #[must_use]
    pub fn scope(mut self, scope: impl Into<String>) -> Self {
        self.scope = Some(scope.into());
        self
    }

    /// Sets the Claude Console URL that the `ant` CLI uses to log in. The client ignores it.
    #[must_use]
    pub fn console_url(mut self, console_url: impl Into<String>) -> Self {
        self.console_url = Some(console_url.into());
        self
    }
}

impl fmt::Debug for UserOAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UserOAuth")
            .field("client_id", &self.client_id)
            .field("scope", &self.scope)
            .field(
                "console_url",
                &self.console_url.as_deref().map(redacted_url),
            )
            .field("credentials_path", &self.credentials_path)
            .field("unknown", &self.unknown)
            .finish()
    }
}

/// A JSON object. The error for other JSON does not quote it, because it can be a token.
pub(super) struct Object(pub(super) Map<String, Value>);

impl<'de> Deserialize<'de> for Object {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match Value::deserialize(deserializer)? {
            Value::Object(entries) => Ok(Self(entries)),
            _ => Err(de::Error::custom("expected a JSON object")),
        }
    }
}

/// The unknown fields of a file. `Debug` shows only their names.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub(super) struct UnknownEntries(pub(super) Map<String, Value>);

impl fmt::Debug for UnknownEntries {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.0.keys()).finish()
    }
}

pub(super) fn non_blank(value: Option<String>) -> Option<String> {
    value.and_then(crate::client::non_blank)
}
