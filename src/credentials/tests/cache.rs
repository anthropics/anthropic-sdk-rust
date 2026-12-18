// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

//! The token that the workload identity of a profile caches.

use super::*;

#[tokio::test]
async fn a_workload_profile_saves_its_token() {
    let store = Store::new();
    let mock = MockHttpClient::new();
    store.workload(json!({ "workspace_id": "wrkspc_1" }));
    issue(&mock, "issued");
    answer(&mock);
    ask(&store.client(&mock)).await.expect("an answer");
    let requests = mock.requests();
    assert_eq!(requests[0].json()["workspace_id"], "wrkspc_1");
    assert_eq!(requests[1].header("anthropic-workspace-id"), None);
    let saved = store.credentials();
    assert_eq!(saved["access_token"], "issued");
    assert_eq!(saved.get("refresh_token"), None);
}

/// A workload profile with the saved token `issued`.
async fn saved_workload(mock: &MockHttpClient) -> Store {
    let store = Store::new();
    store.workload(json!({}));
    issue(mock, "issued");
    answer(mock);
    ask(&store.client(mock)).await.expect("an answer");
    store
}

#[tokio::test]
async fn a_saved_token_is_used_until_it_is_rejected() {
    let mock = MockHttpClient::new();
    let store = saved_workload(&mock).await;
    let next = store.client(&mock);
    answer(&mock);
    ask(&next).await.expect("an answer");
    assert_eq!(mock.requests().len(), 3, "no second exchange");
    assert_eq!(last_token(&mock).as_deref(), Some("issued"));

    mock.push_json(401, "{}");
    issue(&mock, "again");
    answer(&mock);
    ask(&next).await.expect("an answer");
    assert_eq!(store.credentials()["access_token"], "again");
}

#[tokio::test]
async fn a_copy_for_another_host_does_not_use_or_replace_the_saved_token() {
    let mock = MockHttpClient::new();
    let store = saved_workload(&mock).await;
    let client = store.client(&mock);
    answer(&mock);
    ask(&client).await.expect("an answer");
    let copy = build(client.to_builder().base_url("https://copy.test"), &mock);
    issue(&mock, "of the copy");
    answer(&mock);
    ask(&copy).await.expect("an answer");
    assert_eq!(last_token(&mock).as_deref(), Some("of the copy"));
    assert_eq!(mock.last_request().uri.host(), Some("copy.test"));
    assert_eq!(store.credentials()["access_token"], "issued");
}

#[tokio::test]
async fn a_cached_token_is_not_used_for_another_workload() {
    let store = Store::new();
    let mock = MockHttpClient::new();
    store.workload(json!({}));
    let ask_for = async |workspace| {
        answer(&mock);
        let env = store.env(&[("ANTHROPIC_WORKSPACE_ID", workspace)]);
        ask(&build(named(&env), &mock)).await.expect("an answer");
        last_token(&mock)
    };
    for workspace in ["wrkspc_1", "wrkspc_2"] {
        issue(&mock, workspace);
        assert_eq!(ask_for(workspace).await.as_deref(), Some(workspace));
    }

    assert_eq!(ask_for("wrkspc_2").await.as_deref(), Some("wrkspc_2"));

    // Another program replaces the token, and keeps or drops what it does not know.
    for kept in [store.credentials(), json!({})] {
        let mut saved = kept;
        saved["access_token"] = "of another program".into();
        saved["expires_at"] = in_seconds(1000).into();
        store.write("credentials/default.json", saved);
        issue(&mock, "new");
        assert_eq!(ask_for("wrkspc_2").await.as_deref(), Some("new"));
        assert_eq!(store.credentials()["access_token"], "new");
    }
}

#[tokio::test]
async fn a_rejected_exchange_does_not_use_the_token_of_another_workload() {
    let mock = MockHttpClient::new();
    let store = saved_workload(&mock).await;
    let theirs = json!({ "access_token": "theirs", "expires_at": in_seconds(1000) });
    for stored in [store.credentials(), theirs] {
        store.write("credentials/default.json", &stored);
        mock.push_json(401, "{}");
        let env = store.env(&[("ANTHROPIC_WORKSPACE_ID", "wrkspc_2")]);
        let asked = ask(&build(named(&env), &mock)).await;
        asked.expect_err("the identity token was rejected");
        assert_eq!(store.credentials(), stored);
    }
}

#[tokio::test]
async fn a_workload_profile_replaces_an_unusable_token() {
    for stored in [
        json!({ "access_token": "stored", "expires_at": in_seconds(10), "note": "kept" }),
        json!({ "access_token": "stored", "expires_at": "later", "note": "kept" }),
        json!({ "access_token": "", "note": "kept" }),
        json!({
            "access_token": "stored",
            "workspace_id": "wrkspc_other",
            "scope": "s",
            "note": "kept",
        }),
    ] {
        let store = Store::new();
        let mock = MockHttpClient::new();
        store
            .workload(json!({}))
            .write("credentials/default.json", &stored);
        issue(&mock, "issued");
        answer(&mock);
        let client = store.client(&mock);
        ask(&client).await.expect("an answer");
        assert_eq!(last_token(&mock).as_deref(), Some("issued"), "{stored}");
        let saved = store.credentials();
        assert_eq!(saved["access_token"], "issued");
        assert_eq!(saved["note"], "kept");
        assert_eq!(saved.get("workspace_id").or(saved.get("scope")), None);
    }
}

#[tokio::test]
async fn a_token_does_not_replace_a_login_that_is_saved_under_the_lock() {
    let store = Arc::new(Store::new());
    let mock = MockHttpClient::new();
    store.workload(json!({}));
    let client = client_beside_lock_holder(&store, &mock, |store| {
        store.tokens("of a login", "refresh-1", 3600);
    });
    issue(&mock, "issued");
    answer(&mock);
    ask(&client).await.expect("an answer");
    assert_eq!(last_token(&mock).as_deref(), Some("issued"));
    assert_eq!(store.credentials()["refresh_token"], "refresh-1");
}

#[tokio::test]
async fn a_token_that_expires_while_the_lock_is_awaited_does_not_replace_a_newer_one() {
    let store = Arc::new(Store::new());
    let mock = MockHttpClient::new();
    store.workload(json!({}));
    let newer = json!({ "access_token": "newer", "expires_at": in_seconds(1000) });
    let client = client_beside_lock_holder(&store, &mock, move |store| {
        std::thread::sleep(Duration::from_secs(1));
        store.write("credentials/default.json", newer);
    });
    let issued = json!({ "token_type": "Bearer", "access_token": "issued", "expires_in": 1 });
    mock.push_json(200, issued.to_string());
    answer(&mock);
    ask(&client).await.expect("an answer");
    assert_eq!(last_token(&mock).as_deref(), Some("issued"));
    assert_eq!(store.credentials()["access_token"], "newer");
}

#[tokio::test]
async fn a_workload_profile_caches_its_token_at_its_credentials_path() {
    let store = Store::new();
    let mock = MockHttpClient::new();
    let cache = store.path("cache.json");
    store.workload(json!({
        "authentication": {
            "type": "oidc_federation",
            "federation_rule_id": RULE,
            "credentials_path": cache,
        },
    }));
    issue(&mock, "issued");
    answer(&mock);
    let env = store.env(&[("ANTHROPIC_IDENTITY_TOKEN", "identity")]);
    ask(&build(named(&env), &mock)).await.expect("an answer");
    assert!(cache.exists() && !store.path("credentials/default.json").exists());
}
