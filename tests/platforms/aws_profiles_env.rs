// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

//! The credentials and the region that `aws-config` finds in the environment.

use anthropic::{
    ConfigError, Error,
    error::RequestError,
    platforms::aws::{Auth, ClientBuilder},
};
use aws_types::SdkConfig;
use futures_util::FutureExt;
use tracing::Level;

use crate::{
    common::{aws::*, child::Child, logs::Lines, platforms::*},
    platforms::aws_credentials::build_on_clock,
    support::{Exchange, serve},
};

const ROLE: &str = "<AssumeRoleResponse><AssumeRoleResult><Credentials>\
    <AccessKeyId>role-id</AccessKeyId><SecretAccessKey>role-secret</SecretAccessKey>\
    <SessionToken>role-token</SessionToken><Expiration>2100-01-01T00:00:00Z</Expiration>\
    </Credentials></AssumeRoleResult></AssumeRoleResponse>";

fn child() -> Child {
    Child::new()
        .env("ANTHROPIC_AWS_WORKSPACE_ID", "w")
        .env("AWS_EC2_METADATA_DISABLED", "true")
}

fn child_with_keys() -> Child {
    child()
        .env("AWS_REGION", "env-region")
        .env("AWS_ACCESS_KEY_ID", "env-id")
        .env("AWS_SECRET_ACCESS_KEY", SECRET_KEY)
}

#[test]
fn from_env_finds_aws_credentials_without_an_api_key() {
    child_with_keys().run(async || {
        let request = sent(ClientBuilder::from_env(), hello(MODEL)).await;
        assert_eq!(verify(&request, SECRET_KEY).access_key, "env-id");

        let error = build_error(ClientBuilder::new().region("r").workspace_id("w"));
        assert!(
            matches!(error, ConfigError::MissingSetting { .. }),
            "{error:?}"
        );
        assert_says(&error, &["credentials"]);
    });
}

#[test]
fn a_credential_in_a_default_header_outranks_the_default_credentials() {
    child_with_keys().run(async || {
        let builder = ClientBuilder::from_env().default_header("authorization", "Bearer mine");
        let (client, _) = mocked(ClientBuilder::from_env());
        let copy = client
            .to_builder()
            .default_header("authorization", "Bearer mine");
        for builder in [builder.clone(), copy] {
            let request = sent(builder, hello(MODEL)).await;
            assert_eq!(request.header("authorization"), Some("Bearer mine"));
        }

        let request = sent(builder.auth(Auth::Default), hello(MODEL)).await;
        assert_eq!(verify(&request, SECRET_KEY).access_key, "env-id");
    });
}

#[test]
fn the_default_credentials_outrank_an_api_key_only_if_chosen() {
    let child = child_with_keys().env("ANTHROPIC_AWS_API_KEY", "env-key");
    child.run(async || {
        let request = sent(ClientBuilder::from_env(), hello(MODEL)).await;
        assert_eq!(request.header("authorization"), Some("Bearer env-key"));
        let chosen = ClientBuilder::from_env().auth(Auth::Default);
        let request = sent(chosen, hello(MODEL)).await;
        assert_eq!(verify(&request, SECRET_KEY).access_key, "env-id");
    });
}

fn write_profile(sts: &str, region: &str) {
    let config = format!(
        "[profile work]\nregion = {region}\nrole_arn = arn:aws:iam::1:role/r\n\
         source_profile = keys\nendpoint_url = {sts}\n\
         [profile keys]\naws_access_key_id = file-id\naws_secret_access_key = s\n"
    );
    std::fs::write(std::env::var_os("AWS_CONFIG_FILE").unwrap(), config).unwrap();
}

/// Asserts that the client takes the region from the profile, or else from the builder.
async fn assert_uses_profile(builder: ClientBuilder) {
    assert_uses_role(builder.clone(), "work-region", "work-region").await;
    assert_uses_role(builder.region("code-region"), "", "code-region").await;
}

async fn assert_uses_role(builder: ClientBuilder, in_profile: &str, expected: &str) {
    let (sts, asked) = serve(vec![Exchange::new(200, ROLE)]);
    write_profile(&sts, in_profile);
    let (client, mock) = build_on_clock(builder);
    mock.push_json(200, MESSAGE).push_json(200, MESSAGE);

    create(&client).await.unwrap();
    create(&client).await.unwrap();

    let request = mock.last_request();
    let host = request.uri.host();
    let expected_host = format!("aws-external-anthropic.{expected}.api.aws");
    assert_eq!(host, Some(&*expected_host));
    assert_eq!(verify(&request, "role-secret").access_key, "role-id");
    assert_eq!(request.header("x-amz-security-token"), Some("role-token"));
    let asked = &asked.join().unwrap()[0];
    assert!(asked.body.contains("AssumeRole"));
    let scope = format!("/{expected}/sts/");
    assert!(asked.header("authorization").unwrap().contains(&scope));
}

#[test]
fn a_profile_gives_the_region_and_the_credentials_of_its_role() {
    let child = || child().env_path("AWS_CONFIG_FILE", "config");
    child().env("AWS_PROFILE", "work").run(async || {
        assert_uses_profile(ClientBuilder::from_env()).await;
    });
    let keys = [
        ("AWS_ACCESS_KEY_ID", "env-id"),
        ("AWS_SECRET_ACCESS_KEY", "s"),
        ("ANTHROPIC_AWS_API_KEY", "env-key"),
    ];
    child().envs(keys).run(async || {
        for builder in [ClientBuilder::new(), ClientBuilder::from_env()] {
            let builder = builder.workspace_id("w").auth(Auth::Profile("work".into()));
            assert_uses_profile(builder).await;
        }
    });
    child().envs(keys).env("AWS_REGION", "r").run(async || {
        write_profile("", "r");
        let (client, _) =
            build_on_clock(ClientBuilder::from_env().auth(Auth::Profile("typo".into())));
        assert_eq!(
            client.base_url(),
            "https://aws-external-anthropic.r.api.aws"
        );
        let error = create(&client).await.unwrap_err();
        assert!(
            matches!(error, Error::Request(RequestError::Credentials(_))),
            "{error:?}"
        );
    });
}

#[test]
fn an_error_says_what_is_wrong_with_the_profile() {
    async fn assert_fails(builder: ClientBuilder, reason: &str) {
        let config = "[profile empty]\nregion = r\n\
            [profile half]\naws_secret_access_key = my-secret\n\
            [profile program]\ncredential_process = echo my-secret\n";
        std::fs::write(std::env::var_os("AWS_CONFIG_FILE").unwrap(), config).unwrap();
        let (client, _) = build_on_clock(builder);
        let error = create(&client).await.unwrap_err();
        assert_says(&error, &[reason]);
        assert_hides(&error, "my-secret");
    }
    let child = || {
        let child = child().env_path("AWS_CONFIG_FILE", "config");
        child.env("AWS_REGION", "r")
    };
    child().env("AWS_PROFILE", "typo").run(async || {
        assert_fails(ClientBuilder::from_env(), "profile `typo` was not defined").await;
    });
    child().env("AWS_PROFILE", "half").run(async || {
        assert_fails(ClientBuilder::from_env(), "missing aws_access_key_id").await;
    });
    child().run(async || {
        for (profile, reason) in [
            ("typo", "profile `typo` was not defined"),
            (
                "empty",
                "no credentials were found in the AWS profile `empty`",
            ),
            ("half", "`half`: profile missing aws_access_key_id"),
            ("program", "message is hidden"),
        ] {
            let builder = ClientBuilder::from_env().auth(Auth::Profile(profile.into()));
            assert_fails(builder, reason).await;
        }
    });
}

#[test]
fn a_copy_takes_the_region_of_its_own_profile() {
    let child = child().env_path("AWS_CONFIG_FILE", "config");
    child.env("AWS_PROFILE", "dev").run(async || {
        let config = "[profile dev]\nregion = dev-region\n[profile prod]\nregion = prod-region\n";
        std::fs::write(std::env::var_os("AWS_CONFIG_FILE").unwrap(), config).unwrap();
        let prod = || Auth::Profile("prod".into());

        let (client, _) = mocked(ClientBuilder::from_env());
        let (copy, _) = mocked(client.to_builder().auth(prod()));
        assert_eq!(copy.region(), Some("prod-region"));
        let (copy, _) = mocked(copy.to_builder().auth(Auth::Default));
        assert_eq!(copy.region(), Some("dev-region"));
        let (copy, _) = mocked(copy.to_builder().auth(Auth::ApiKey("key".into())));
        assert_eq!(copy.region(), Some("dev-region"));

        let (client, _) = mocked(ClientBuilder::new().workspace_id("w").auth(prod()));
        assert_says(
            &build_error(client.to_builder().auth(Auth::Default)),
            &["region"],
        );
    });
}

#[test]
fn a_copy_takes_the_fips_setting_of_its_own_profile() {
    let child = child().env_path("AWS_CONFIG_FILE", "config");
    child.env("AWS_PROFILE", "dev").run(async || {
        let config = "[profile dev]\nregion = r\nuse_fips_endpoint = false\n\
            [profile plain]\nregion = r\n\
            [profile gov]\nregion = r\nuse_fips_endpoint = true\n";
        std::fs::write(std::env::var_os("AWS_CONFIG_FILE").unwrap(), config).unwrap();
        let gov = || Auth::Profile("gov".into());

        let (client, _) = mocked(ClientBuilder::from_env());
        let copy = client.to_builder().auth(gov());
        assert_says(&build_error(copy.clone()), &["FIPS", "base_url"]);
        build(copy.base_url("https://fips.test"));

        let (plain, _) = mocked(client.to_builder().auth(Auth::Profile("plain".into())));
        assert_says(
            &build_error(plain.to_builder().auth(gov())),
            &["FIPS", "base_url"],
        );

        // An explicit SDK setting still outranks the new profile.
        let config = SdkConfig::builder().use_fips(false).build();
        let (client, _) = mocked(ClientBuilder::from_env().sdk_config(&config));
        build(client.to_builder().auth(gov()));
    });
}

#[test]
fn a_region_only_sdk_config_preserves_the_new_profiles_fips_setting() {
    let child = child().env_path("AWS_CONFIG_FILE", "config");
    child.env("AWS_PROFILE", "dev").run(async || {
        let config = "[profile dev]\nregion = r\nuse_fips_endpoint = false\n\
            [profile gov]\nregion = r\nuse_fips_endpoint = true\n";
        std::fs::write(std::env::var_os("AWS_CONFIG_FILE").unwrap(), config).unwrap();
        let sdk = SdkConfig::builder()
            .region(aws_types::region::Region::new("us-east-1"))
            .build();
        assert_eq!(sdk.use_fips(), None);
        let builder = ClientBuilder::from_env().sdk_config(&sdk);
        let gov = || Auth::Profile("gov".into());
        assert_says(
            &build_error(builder.clone().auth(gov())),
            &["FIPS", "base_url"],
        );
        let (client, _) = mocked(builder);
        assert_says(
            &build_error(client.to_builder().auth(gov())),
            &["FIPS", "base_url"],
        );
    });
}

#[test]
fn a_fips_setting_applies_to_the_lookup_of_credentials() {
    let child = child()
        .env("AWS_USE_FIPS_ENDPOINT", "true")
        .env("AWS_PROFILE", "web")
        .env_path("AWS_CONFIG_FILE", "config");
    child.run(async || {
        let token = std::env::var_os("AWS_CONFIG_FILE").unwrap();
        let (sts, _) = serve(vec![Exchange::new(
            200,
            ROLE.replace("AssumeRoleRes", "AssumeRoleWithWebIdentityRes"),
        )]);
        let config = format!(
            "[profile web]\nregion = r\nrole_arn = arn:aws:iam::1:role/r\n\
             web_identity_token_file = {}\nendpoint_url = {sts}\n",
            token.display()
        );
        std::fs::write(&token, config).unwrap();
        let builder = ClientBuilder::from_env().base_url("https://fips.test");
        let (client, mock) = build_on_clock(builder.max_retries(0));
        mock.push_json(200, MESSAGE);
        // STS refuses an endpoint of one's own beside the FIPS setting, before it sends anything.
        create(&client).await.unwrap_err();
    });
}

#[test]
fn a_container_gives_credentials() {
    let keys = r#"{"AccessKeyId":"container-id","SecretAccessKey":"container-secret","Token":"t","Expiration":"2100-01-01T00:00:00Z"}"#;
    let (endpoint, _) = serve(vec![Exchange::new(200, keys)]);
    let child = || child().env("AWS_REGION", "r");
    let found = child().env("AWS_CONTAINER_CREDENTIALS_FULL_URI", endpoint);
    found.run(async || {
        let (client, mock) = build_on_clock(ClientBuilder::from_env());
        mock.push_json(200, MESSAGE);
        create(&client).await.unwrap();
        let key = verify(&mock.last_request(), "container-secret").access_key;
        assert_eq!(key, "container-id");
    });
    let invalid = child().env("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI", "my secret");
    invalid.run(async || {
        let (client, _) = build_on_clock(ClientBuilder::from_env());
        let error = create(&client).await.unwrap_err();
        assert_hides(&error, "my secret");
        assert!(!error.is_retryable());
    });
}

#[test]
fn a_rejected_role_does_not_log_the_session_token() {
    let child = child().env_path("AWS_CONFIG_FILE", "config");
    child.env("AWS_PROFILE", "work").run(async || {
        let rejection = "<ErrorResponse><Error><Code>SignatureDoesNotMatch</Code>\
            <Message>x-amz-security-token:my-session-token</Message></Error></ErrorResponse>";
        let (sts, asked) = serve(vec![Exchange::new(403, rejection)]);
        write_profile(&sts, "r");
        let (client, _) = build_on_clock(ClientBuilder::from_env().max_retries(0));
        let lines = Lines::default();
        let writer = lines.clone();
        tracing_subscriber::fmt()
            .with_max_level(Level::DEBUG)
            .with_writer(move || writer.clone())
            .init();

        create(&client).await.unwrap_err();

        assert_eq!(asked.join().unwrap().len(), 1);
        let log = lines.text();
        assert!(
            log.contains("failed to load assume role credentials"),
            "{log}"
        );
        assert!(!log.contains("my-session-token"), "{log}");
    });
}

#[test]
fn a_fips_setting_in_the_environment_needs_a_base_url() {
    let child = child_with_keys().env("AWS_USE_FIPS_ENDPOINT", "true");
    child.run(async || {
        assert_says(
            &build_error(ClientBuilder::from_env()),
            &["FIPS", "base_url"],
        );
        build(ClientBuilder::from_env().base_url("https://fips.test"));
        let config = SdkConfig::builder().use_fips(false).build();
        build(ClientBuilder::from_env().sdk_config(&config));
        build(ClientBuilder::from_env().auth(Auth::ApiKey("key".into())));
    });
    let child = child_with_keys().env("AWS_USE_FIPS_ENDPOINT", "true");
    child.env("ANTHROPIC_AWS_API_KEY", "key").run(async || {
        build(ClientBuilder::from_env());
    });
}

#[test]
fn a_fips_setting_in_a_named_profile_needs_a_base_url() {
    let child = child().env_path("AWS_CONFIG_FILE", "config");
    child.run(async || {
        let config = "[profile gov]\nregion = r\nuse_fips_endpoint = true\n\
            [profile dev]\nregion = r\nmax_attempts = invalid\n";
        std::fs::write(std::env::var_os("AWS_CONFIG_FILE").unwrap(), config).unwrap();
        let gov = ClientBuilder::from_env().auth(Auth::Profile("gov".into()));
        assert_says(&build_error(gov.clone()), &["FIPS", "base_url"]);
        build(gov.base_url("https://fips.test"));
        build(ClientBuilder::from_env().auth(Auth::Profile("dev".into())));
    });
}

#[test]
fn without_any_credentials_a_request_fails() {
    child().env("AWS_REGION", "r").run(async || {
        let (client, mock) = build_on_clock(ClientBuilder::from_env());
        let error = create(&client).await.unwrap_err();
        assert!(
            matches!(error, Error::Request(RequestError::Credentials(_))),
            "{error:?}"
        );
        assert!(!error.is_retryable());
        assert!(mock.requests().is_empty());
    });
}

/// Uses up the budget that tokio gives a task until it waits.
fn use_up_budget() {
    let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    for _ in 0..1000 {
        sender.send(()).unwrap();
    }
    while receiver.recv().now_or_never().is_some() {}
    assert!(!receiver.is_empty());
}

#[test]
fn a_busy_task_finds_the_region_and_the_fips_setting() {
    let child = || {
        child()
            .env_path("AWS_CONFIG_FILE", "config")
            .env("AWS_PROFILE", "work")
    };
    child().run(async || {
        write_profile("", "work-region");
        use_up_budget();
        let (client, _) = mocked(ClientBuilder::from_env());
        assert_eq!(client.region(), Some("work-region"));
    });
    child().env("AWS_USE_FIPS_ENDPOINT", "true").run(async || {
        write_profile("", "work-region");
        use_up_budget();
        assert_says(&build_error(ClientBuilder::from_env()), &["FIPS"]);
    });
}
