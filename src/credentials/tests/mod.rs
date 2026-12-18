// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

mod cache;
mod environment;
mod files;
mod login;
mod search;

use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde_json::{Value, json};

use super::{
    SignInError,
    env::Env,
    profiles::{ConfigDir, ProfileConfig, resolve::resolve_named},
};
use crate::{
    CallError, Client, ClientBuilder,
    error::RequestError,
    transport::{
        mock::{InstantSleep, MockHttpClient, RecordedRequest},
        sleep_fn,
    },
};

const RULE: &str = "fdrl_1";

const ORGANIZATION: &str = "org";

/// A directory of profiles.
struct Store {
    dir: PathBuf,
    _temporary: tempfile::TempDir,
}

impl Store {
    fn new() -> Self {
        let temporary = tempfile::tempdir().expect("a directory");
        let dir = temporary.path().to_owned();
        for part in ["configs", "credentials"] {
            fs::create_dir_all(dir.join(part)).expect("a directory");
        }
        Self {
            dir,
            _temporary: temporary,
        }
    }

    fn path(&self, path: &str) -> PathBuf {
        let parts = path.split('/');
        parts.fold(self.dir.clone(), |dir, part| dir.join(part))
    }

    fn write(&self, path: &str, content: impl ToString) -> PathBuf {
        let path = self.path(path);
        fs::write(&path, content.to_string()).expect("a file");
        set_mode(&path, 0o600);
        path
    }

    /// A login in the profile `default`.
    fn login(&self, expires_in: i64) -> &Self {
        self.write(
            "configs/default.json",
            json!({ "authentication": { "type": "user_oauth", "client_id": "client" } }),
        );
        self.tokens("stored", "refresh-1", expires_in);
        self
    }

    fn tokens(&self, token: &str, refresh_token: &str, expires_in: i64) {
        self.write(
            "credentials/default.json",
            json!({
                "type": "oauth_token",
                "access_token": token,
                "refresh_token": refresh_token,
                "expires_at": in_seconds(expires_in),
                "account_email": "someone@example.test",
                "scope": "org:admin",
            }),
        );
    }

    fn workload(&self, more: Value) -> &Self {
        let token = self.write("identity", "identity\n");
        let mut config = json!({
            "organization_id": ORGANIZATION,
            "authentication": {
                "type": "oidc_federation",
                "federation_rule_id": RULE,
                "identity_token": { "source": "file", "path": token },
            },
        });
        for (name, value) in more.as_object().expect("an object") {
            config[name] = value.clone();
        }
        self.write("configs/default.json", config);
        self
    }

    fn credentials(&self) -> Value {
        let text = fs::read(self.path("credentials/default.json")).expect("credentials");
        serde_json::from_slice(&text).expect("JSON")
    }

    /// A client of the profile `default`.
    fn client(&self, mock: &MockHttpClient) -> Client {
        build(named(&self.env(&[])), mock)
    }

    fn env(&self, more: &[(&str, &str)]) -> Env {
        let dir = self.dir.display().to_string();
        let variables: Vec<_> = [("ANTHROPIC_CONFIG_DIR", &*dir)]
            .into_iter()
            .chain(more.iter().copied())
            .collect();
        Env::of(&variables)
    }
}

impl Env {
    fn of(variables: &[(&str, &str)]) -> Self {
        let variables = variables
            .iter()
            .map(|&(name, value)| (name.to_owned(), value.to_owned()));
        Self::Fixed(Arc::new(variables.collect()))
    }
}

fn set_mode(path: &Path, mode: u32) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("permissions");
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
}

fn in_seconds(seconds: i64) -> i64 {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("a clock");
    i64::try_from(now.as_secs()).expect("a date") + seconds
}

/// `ClientBuilder::profile` in this environment.
fn profile(builder: ClientBuilder, env: &Env, name: &'static str) -> ClientBuilder {
    let env = env.clone();
    builder.look_up("profile", move |base_url| {
        resolve_named(&env, name, base_url)
            .map(Some)
            .map_err(SignInError::into_config_error)
    })
}

fn named(env: &Env) -> ClientBuilder {
    profile(Client::builder(), env, "default")
}

fn build(builder: ClientBuilder, mock: &MockHttpClient) -> Client {
    builder
        .http_client(mock.clone())
        .async_sleep(InstantSleep::new())
        .build()
        .expect("a client")
}

async fn ask(client: &Client) -> Result<Value, CallError> {
    client.get("/v1/models").await
}

fn issue(mock: &MockHttpClient, token: &str) {
    let issued = json!({
        "token_type": "Bearer",
        "access_token": token,
        "refresh_token": format!("refresh-of-{token}"),
        "expires_in": 3600,
    });
    mock.push_json(200, issued.to_string());
}

/// Locks the credentials file as another program does, and returns a client of the profile
/// `default`. When the client waits for the lock, a task makes `change` and unlocks the file.
fn client_beside_lock_holder(
    store: &Arc<Store>,
    mock: &MockHttpClient,
    change: impl FnOnce(&Store) + Send + 'static,
) -> Client {
    let lock = fs::File::create(store.path("credentials/default.json.lock")).expect("a file");
    lock.lock().expect("a lock");
    let waiting = Arc::new(tokio::sync::Notify::new());
    let (holder, waited_for) = (Arc::clone(store), Arc::clone(&waiting));
    tokio::spawn(async move {
        waited_for.notified().await;
        change(&holder);
        drop(lock);
    });
    let sleep = sleep_fn(move |wait: Duration| async move {
        // Only a wait for the lock is this short. A timeout does not end.
        if wait > Duration::from_secs(1) {
            return std::future::pending().await;
        }
        waiting.notify_one();
        tokio::task::yield_now().await;
    });
    named(&store.env(&[]))
        .http_client(mock.clone())
        .async_sleep(sleep)
        .build()
        .expect("a client")
}

fn answer(mock: &MockHttpClient) {
    mock.push_json(200, "{}");
}

/// Returns the path, and the token it was sent with.
fn sent(request: &RecordedRequest) -> (String, Option<String>) {
    let token = request.header("authorization");
    (
        request.uri.path().to_owned(),
        token.map(|token| token.replace("Bearer ", "")),
    )
}

fn last_token(mock: &MockHttpClient) -> Option<String> {
    sent(&mock.last_request()).1
}

fn sign_in_error(error: &CallError) -> &SignInError {
    assert!(
        matches!(error, CallError::Request(RequestError::Credentials(_))),
        "{error:?}"
    );
    error
        .downcast_ref()
        .unwrap_or_else(|| panic!("a SignInError: {error:?}"))
}
