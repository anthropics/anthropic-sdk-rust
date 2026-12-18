// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

//! The environment variables of the Vertex AI client.

use anthropic::platforms::{vertex, vertex::Auth};

use crate::{
    common::{child::in_env, platforms::*},
    platforms::vertex::{MODEL, builder},
};

#[test]
fn debug_output_does_not_show_an_unchecked_base_url() {
    let variable = ("ANTHROPIC_VERTEX_BASE_URL", "https://proxy.test?key=secret");
    in_env(&[variable], async || {
        let (client, _) = mocked(builder().base_url("https://proxy.test/v1"));
        let shown = format!("{client:?} {:?}", client.to_builder());
        assert!(!shown.contains("secret"), "{shown}");
    });
}

async fn url(builder: vertex::ClientBuilder) -> String {
    let builder = builder.auth(Auth::AccessToken("t".into()));
    sent(builder, hello(MODEL)).await.uri.to_string()
}

#[test]
fn settings_come_from_the_environment() {
    let variables = [
        ("CLOUD_ML_REGION", "asia-east1"),
        ("ANTHROPIC_VERTEX_PROJECT_ID", "from-ours"),
        ("GOOGLE_CLOUD_PROJECT", "from-googles"),
    ];
    in_env(&variables, async || {
        let sent_to = url(vertex::ClientBuilder::from_env()).await;
        assert!(sent_to.starts_with("https://asia-east1-aiplatform.googleapis.com/v1/projects/from-ours/locations/asia-east1/"));
        let (client, _) =
            mocked(vertex::ClientBuilder::from_env().auth(Auth::AccessToken("t".into())));
        assert_eq!(client.region(), "asia-east1");
        let sent_to = url(vertex::ClientBuilder::from_env()
            .region(" us ")
            .project(" from-code "))
        .await;
        assert!(sent_to.contains("/projects/from-code/locations/us/"));
    });
    let variables = [
        ("ANTHROPIC_VERTEX_PROJECT_ID", ""),
        ("GOOGLE_CLOUD_PROJECT", "from-googles"),
        ("ANTHROPIC_VERTEX_BASE_URL", "https://env.test/prefix"),
    ];
    in_env(&variables, async || {
        let sent_to = url(vertex::ClientBuilder::from_env().region("us")).await;
        assert!(sent_to.starts_with("https://env.test/prefix/projects/from-googles/locations/us/"));
        let (client, _) = build(builder().base_url("https://code.test"));
        assert_eq!(client.base_url(), "https://code.test");
    });
    in_env(&[("GCLOUD_PROJECT", "from-gcloud")], async || {
        let sent_to = url(vertex::ClientBuilder::from_env().region("us")).await;
        assert!(sent_to.contains("/projects/from-gcloud/"));
    });
}

#[test]
fn a_credential_header_from_the_environment_gives_way_to_one_in_code() {
    let variable = ("ANTHROPIC_CUSTOM_HEADERS", "Authorization: Bearer header");
    in_env(&[variable], async || {
        for (auth, bearer) in [
            (Auth::AccessToken("new".into()), "Bearer new"),
            (Auth::None, "Bearer header"),
        ] {
            let builder = vertex::ClientBuilder::from_env().region("us").project("p");
            let request = sent(builder.auth(auth), hello(MODEL)).await;
            assert_eq!(request.header("authorization"), Some(bearer));
        }
    });
}

#[test]
fn a_base_url_from_the_environment_loses_its_version_before_its_query() {
    for variable in [
        "https://env.test/v1?key=abc",
        "https://env.test/v1#top",
        "https://env.test/v1/",
    ] {
        in_env(&[("ANTHROPIC_VERTEX_BASE_URL", variable)], async || {
            let (client, _) = mocked(builder());
            assert_eq!(client.base_url(), "https://env.test", "{variable}");
            let (copy, _) = mocked(client.to_builder());
            assert_eq!(copy.base_url(), "https://env.test", "{variable}");

            let request = sent(copy.to_builder(), hello(MODEL)).await;
            assert!(
                request.uri.path().starts_with("/v1/projects/"),
                "{}",
                request.uri
            );
        });
    }
}

#[test]
fn an_invalid_variable_is_named() {
    let variable = ("ANTHROPIC_VERTEX_BASE_URL", "env.test/v1?key=fake-secret");
    in_env(&[variable], async || {
        let error = build_error(builder());
        assert_says(&error, &["ANTHROPIC_VERTEX_BASE_URL", "env.test/v1"]);
        assert_hides(&error, "fake-secret");
        let (client, _) = mocked(builder().base_url("https://code.test"));
        assert_eq!(client.base_url(), "https://code.test");
    });
}

#[test]
fn an_environment_base_url_can_have_a_long_fragment() {
    let value = format!("https://env.test/v1#{}", "a".repeat(65_536));
    in_env(&[("ANTHROPIC_VERTEX_BASE_URL", &value)], async || {
        let (client, _) = mocked(builder());
        assert_eq!(client.base_url(), "https://env.test");
    });
}

#[test]
fn builder_ignores_the_environment() {
    in_env(&[("CLOUD_ML_REGION", "global")], async || {
        assert_says(&build_error(vertex::Client::builder()), &["region"]);
    });
}
