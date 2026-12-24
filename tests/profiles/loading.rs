// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

//! Profiles as values, and on disk.

use std::io::ErrorKind;

use anthropic::{
    Client, ClientBuilder, Error,
    credentials::{
        SignInError,
        profiles::{Authentication, IdentityTokenSource, OidcFederation, ProfileConfig, UserOAuth},
    },
    error::ConfigError,
    transport::mock::{InstantSleep, MockHttpClient},
};
use serde_json::json;
use tracing::Level;

use crate::{common::logs::logged, profiles::fixtures::*};

#[test]
fn a_profile_deserializes_from_its_file() {
    let config: ProfileConfig = serde_json::from_value(json!({
        "version": 2,
        "authentication": {
            "type": "oidc_federation",
            "federation_rule_id": "fdrl_1",
            "service_account_id": "svac_1",
            "identity_token": { "source": "file", "path": "/token" },
            "scope": "workspace:developer",
            "credentials_path": "/cache.json",
        },
        "base_url": "https://api.test",
        "organization_id": "org",
        "workspace_id": "wrkspc_1",
    }))
    .expect("a profile");
    let workload = OidcFederation::new("fdrl_1")
        .service_account_id("svac_1")
        .identity_token(IdentityTokenSource::file("/token"))
        .scope("workspace:developer")
        .credentials_path("/cache.json");
    assert_eq!(config.authentication, workload.into());
    assert_eq!(config.base_url.as_deref(), Some("https://api.test"));
    assert_eq!(config.organization_id.as_deref(), Some("org"));
    assert_eq!(config.workspace_id.as_deref(), Some("wrkspc_1"));

    let read: Authentication = serde_json::from_value(json!({
        "type": "user_oauth",
        "client_id": "client",
        "scope": "user:inference",
        "console_url": "https://console.test",
        "credentials_path": "/login.json",
    }))
    .expect("a login");
    let login = UserOAuth::new("/login.json")
        .client_id("client")
        .scope("user:inference")
        .console_url("https://console.test");
    assert_eq!(read, login.into());
    let config = ProfileConfig::new(read).workspace_id("wrkspc_2");
    assert_eq!(config.workspace_id.as_deref(), Some("wrkspc_2"));
}

#[test]
fn entries_of_a_later_version_are_ignored_and_not_shown() {
    let files = Files::new();
    for authentication in [
        json!({ "type": "user_oauth", "device": { "id": "s3cret" } }),
        json!({ "type": "user_oauth", "console_url": "https://u:s3cret@a.test" }),
        json!({ "type": "passkey", "device": "s3cret" }),
        json!({
            "type": "oidc_federation",
            "identity_token": { "source": "command", "program": "s3cret" },
        }),
    ] {
        let written = json!({
            "version": "1.7",
            "color": "s3cret",
            "base_url": "https://u:s3cret@a.test",
            "authentication": authentication,
        });
        files.write("configs/p.json", &written.to_string());
        let config = files.dir().load("p").expect("a profile");
        assert_eq!(config.authentication.kind(), authentication["type"]);
        assert!(!format!("{config:?}").contains("s3cret"), "{config:?}");
    }
}

#[test]
fn profiles_are_loaded_by_name() {
    let files = Files::new();
    let dir = files.dir();
    assert_eq!(dir.path(), files.path());
    assert_eq!(dir.active_profile().expect("a name"), "default");

    for name in ["staging", "ci_1.eu-west", "default"] {
        let login = json!({ "type": "user_oauth", "credentials_path": name });
        let config = json!({ "authentication": login });
        dir.save(name, &config).expect("saved");
        let loaded = dir.load(name).expect("a profile");
        assert_eq!(loaded.authentication, UserOAuth::new(name).into());
        assert_eq!(loaded.workspace_id, None);
    }

    dir.set_active_profile("staging").expect("chosen");
    assert_eq!(dir.active_profile().expect("a name"), "staging");
    dir.set_active_profile("\n").expect("cleared");
    assert_eq!(dir.active_profile().expect("a name"), "default");
}

#[test]
fn a_missing_file_is_not_found() {
    let files = Files::new();
    let dir = files.dir();
    let error = dir.load("p").expect_err("no profile");
    assert_eq!(error.kind(), ErrorKind::NotFound);
    assert!(error.to_string().contains("p.json"), "{error}");
}

#[test]
fn an_invalid_profile_is_invalid_data() {
    let files = Files::new();
    files.write("configs/p.json", r#"{"authentication": {}}"#);
    let error = files.dir().load("p").expect_err("no type");
    assert_eq!(error.kind(), ErrorKind::InvalidData);
    assert!(error.to_string().contains("`type`"), "{error}");
}

#[test]
fn a_version_that_is_no_string_or_number_makes_a_profile_invalid() {
    let files = Files::new();
    for version in [json!(true), json!(["2.0"]), json!({ "major": 2 })] {
        let profile = json!({ "version": version, "authentication": { "type": "user_oauth" } });
        files.write("configs/p.json", &profile.to_string());
        let error = files.dir().load("p").expect_err("no version");
        assert_eq!(error.kind(), ErrorKind::InvalidData, "{version}");
        assert!(error.to_string().contains("version"), "{error}");
    }
}

#[test]
fn a_key_that_serde_json_reserves_makes_a_profile_invalid() {
    let files = Files::new();
    let odd = json!({ "$serde_json::private::RawValue": "1" });
    let profile = json!({ "authentication": { "type": "user_oauth", "later": odd } });
    files.write("configs/p.json", &profile.to_string());
    let error = files.dir().load("p").expect_err("a reserved key");
    assert_eq!(error.kind(), ErrorKind::InvalidData);
    assert!(error.to_string().contains("reserves the key"), "{error}");
}

#[test]
fn a_token_in_place_of_an_object_is_not_shown() {
    let files = Files::new();
    for profile in [
        json!("a.b.c"),
        json!({ "authentication": "a.b.c" }),
        json!({ "authentication": { "type": "oidc_federation", "identity_token": "a.b.c" } }),
    ] {
        files.write("configs/p.json", &profile.to_string());
        let error = files.dir().load("p").expect_err("no object");
        assert_eq!(error.kind(), ErrorKind::InvalidData);
        let shown = format!("{error} {error:?}");
        assert!(!shown.contains("a.b.c"), "{shown}");
        assert!(shown.contains("expected a JSON object"), "{shown}");
    }
}

#[test]
fn an_invalid_profile_name_is_invalid_input() {
    let files = Files::new();
    let dir = files.dir();
    for name in ["", ".", "..", "../p", "a/b", "a\\b", "a b", "é"] {
        let error = dir.load(name).expect_err("no name");
        assert_eq!(error.kind(), ErrorKind::InvalidInput, "{name:?}");
    }
}

#[test]
fn a_profile_of_a_later_major_version_is_not_loaded() {
    let files = Files::new();
    for (version, loads) in [
        (json!("1.0"), true),
        (json!("1.7"), true),
        (json!(1), true),
        (json!("2.0"), false),
        (json!("10.0"), false),
        (json!(2), false),
    ] {
        let profile = json!({ "version": version, "authentication": { "type": "user_oauth" } });
        files.write("configs/work.json", &profile.to_string());
        let loaded = files.dir().load("work").map(drop);
        let expected = loads.then_some(()).ok_or(ErrorKind::Unsupported);
        assert_eq!(loaded.map_err(|error| error.kind()), expected, "{version}");
    }
    // A later format may not have the shape of this one.
    for profile in [
        json!({ "version": "2.0" }),
        json!({ "version": 2, "authentication": "later" }),
    ] {
        files.write("configs/work.json", &profile.to_string());
        let error = files.dir().load("work").expect_err("a later version");
        assert_eq!(error.kind(), ErrorKind::Unsupported, "{profile}");
    }
}

#[test]
fn a_profile_in_code_is_checked_when_the_client_is_built() {
    let mock = MockHttpClient::new();
    let refused = |builder: ClientBuilder| {
        builder
            .http_client(mock.clone())
            .async_sleep(InstantSleep::new())
            .build()
            .expect_err("refused")
    };
    let login = || ProfileConfig::new(UserOAuth::new("/login.json"));
    let workload = ProfileConfig::new(
        OidcFederation::new("fdrl_1").identity_token(IdentityTokenSource::file("/t")),
    );
    let of_type = |kind: &str| -> ProfileConfig {
        let config = json!({ "authentication": { "type": kind } });
        serde_json::from_value(config).expect("a profile")
    };
    for (config, why) in [
        (of_type("user_oauth"), "it has no credentials_path"),
        (
            workload,
            "it has no organization_id; set it in the profile, or set ANTHROPIC_ORGANIZATION_ID",
        ),
        (of_type("passkey"), "has the type \"passkey\""),
        (login().base_url("nonsense"), "base_url: invalid URL"),
        (
            login().base_url("http://api.test"),
            "base_url: cannot send credentials to http://api.test",
        ),
    ] {
        let error = refused(Client::builder().profile_config(config));
        assert!(
            matches!(error, ConfigError::Credentials { .. }),
            "{error:?}"
        );
        let shown = error.to_string();
        assert!(
            shown.starts_with("the profile given to ClientBuilder::profile_config: "),
            "{shown}"
        );
        assert!(shown.contains(why), "{shown}");
        let error = <Error>::from(error);
        let cause = error.downcast_ref::<SignInError>();
        assert!(matches!(cause, Some(SignInError::Config { .. })));
    }
    let error =
        refused(Client::builder().profile_config(login().base_url("http://u:s3cret@a.test")));
    assert!(!format!("{error} {error:?}").contains("s3cret"), "{error}");

    let error = refused(Client::builder().profile_config(login()).profile("p"));
    let setters = "ClientBuilder::profile_config and ClientBuilder::profile);";
    assert!(error.to_string().contains(setters), "{error}");
}

#[test]
fn profiles_require_https_except_on_loopback() {
    let login = || ProfileConfig::new(UserOAuth::new("/login.json"));
    let workload = || workload_profile("/token");
    for (base_url, allowed) in [
        ("https://api.test", true),
        ("http://localhost:8080", true),
        ("http://LOCALHOST", true),
        ("http://127.0.0.1", true),
        ("http://[::1]", true),
        ("http://api.test", false),
        ("http://127.0.0.2", false),
        ("http://localhost.evil.test", false),
    ] {
        for builder in [
            Client::builder().profile_config(login().base_url(base_url)),
            Client::builder().profile_config(workload().base_url(base_url)),
            Client::builder().profile_config(login()).base_url(base_url),
            Client::builder()
                .base_url(base_url)
                .profile_config(login().base_url("https://profile.test")),
        ] {
            let built = builder
                .http_client(MockHttpClient::new())
                .async_sleep(InstantSleep::new())
                .build();
            assert_eq!(built.is_ok(), allowed, "{base_url}");
        }
    }
}

#[tokio::test]
async fn an_unknown_entry_of_a_profile_is_logged_once() {
    let login = json!({ "type": "user_oauth", "credentials_path": "/p", "clientid": "s3cret" });
    let config: ProfileConfig = serde_json::from_value(json!({ "authentication": login })).unwrap();
    for is_first in [true, false] {
        let builder = Client::builder().profile_config(config.clone());
        let built = async { build(builder, &MockHttpClient::new()) };
        let (_, logged) = logged(Level::WARN, built).await;
        assert_eq!(logged.contains("clientid"), is_first, "{logged}");
        assert!(!logged.contains("s3cret"), "{logged}");
    }
}

#[tokio::test]
async fn an_unknown_entry_is_logged_once_for_each_profile() {
    let files = [Files::new(), Files::new()];
    let login = json!({ "type": "user_oauth", "client_idd": "s3cret" });
    let profiles = [
        (&files[0], "dev"),
        (&files[0], "staging"),
        (&files[1], "dev"),
    ];
    for (files, name) in profiles {
        let dir = files.dir();
        dir.save(name, &json!({ "authentication": login })).unwrap();
        let path = files.path().join("configs").join(format!("{name}.json"));
        // An event that nothing logs does not count as the warning.
        for (level, expected) in [(Level::ERROR, 0), (Level::WARN, 1), (Level::WARN, 0)] {
            let builder = Client::builder().profile_config(dir.load(name).unwrap());
            let built = async { build(builder, &MockHttpClient::new()) };
            let (_, logged) = logged(level, built).await;
            assert_eq!(logged.matches("client_idd").count(), expected, "{logged}");
            let path = path.display().to_string();
            assert_eq!(logged.matches(&path).count(), expected, "{logged}");
            assert!(!logged.contains("s3cret"), "{logged}");
        }
    }
}
