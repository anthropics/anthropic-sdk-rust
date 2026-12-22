// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

//! Clients for Claude on the cloud platforms of AWS, Google Cloud and Microsoft.
//!
//! Each module needs its Cargo feature, and its client has only the methods that the platform
//! supports.
//!
//! A platform's `ClientBuilder` has the methods of [`Builder`], such as `base_url`, `timeout` and
//! `build`, plus its own. `ClientBuilder::from_env()` reads environment variables for the settings
//! that you do not set. `Client::builder()` reads none and looks for no credential, so `build()`
//! fails unless you pass one.
//!
//! No platform client uses `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_BASE_URL`, or a
//! [profile](crate::credentials::profiles) or
//! [workload identity](crate::credentials::WorkloadIdentity) for the Claude API.
//! Default headers, also those in `ANTHROPIC_CUSTOM_HEADERS`, are sent to the platform, so they must
//! not contain secrets for another service. A credential header in that variable is ignored if you
//! pass a credential to `auth`. It is still sent with `Auth::None`. If you do not call `auth`, it
//! replaces the platform's credential or is sent beside it.
//!
//! An error response from AWS can repeat the values of the request's headers. The client hides
//! only the values of credential headers, such as `authorization` and `x-api-key`, so errors and
//! logs can show the values of other headers.
//!
//! [Middleware](crate::middleware) sees requests and responses in the Claude API's format. The
//! client converts each request and adds the credential afterwards. Only an API key for AWS is set
//! before, so middleware sees it. A [custom request](crate::Client::get) to another origin than the
//! base URL's is sent unconverted and without the credential.
//!
//! For code that works on any platform, convert the client into an
//! [`anthropic::Client`](crate::Client) with `into()` or `as_ref()`. There, a method that the
//! platform is known not to support fails with
//! [`RequestError::Unsupported`](crate::error::RequestError::Unsupported) before anything is sent.
//!
//! # Token providers
//!
//! Each request and each retry calls the provider in `Auth::TokenProvider` in the task that sends
//! it, so calls can overlap and are cancelled with their request. The client does not cache the
//! tokens, so the provider must cache and renew them. After status 401 the API call fails, and the
//! provider is not told. If it returns a [retryable](crate::CallError::is_retryable) error, the
//! request is retried.
//!
//! A provider that has not returned a token after two minutes is given up on, however long the
//! request's [timeout](crate::ClientBuilder::timeout) is, and the call fails with
//! [`RequestError::Credentials`](crate::error::RequestError::Credentials). Version 0.3.0 introduced
//! that limit here; before it, only the request's timeout limited a provider. It is the same
//! two-minute limit that [`ClientBuilder::credentials`](crate::ClientBuilder::credentials) documents
//! for the sources it takes.

// AWS
#[cfg(feature = "aws")]
pub mod aws;
#[cfg(any(feature = "aws", feature = "bedrock"))]
#[cfg_attr(docsrs, doc(cfg(any(feature = "aws", feature = "bedrock"))))]
mod aws_auth;
#[cfg(any(feature = "aws", feature = "bedrock"))]
pub use aws_auth::AwsPlatform;
#[cfg(any(feature = "aws", feature = "bedrock"))]
pub use {aws_credential_types, aws_types};

// Amazon Bedrock
#[cfg(feature = "bedrock")]
pub mod bedrock;

// Bedrock Mantle
#[cfg(feature = "bedrock")]
pub mod bedrock_mantle;

// Google Cloud
#[cfg(any(
    feature = "google-cloud-no-google-auth",
    feature = "vertex-no-google-auth"
))]
#[cfg_attr(
    docsrs,
    doc(cfg(any(
        feature = "google-cloud",
        feature = "google-cloud-no-google-auth",
        feature = "vertex",
        feature = "vertex-no-google-auth"
    )))
)]
mod google;
#[cfg(any(
    feature = "google-cloud-no-google-auth",
    feature = "vertex-no-google-auth"
))]
#[cfg_attr(
    docsrs,
    doc(cfg(any(
        feature = "google-cloud",
        feature = "google-cloud-no-google-auth",
        feature = "vertex",
        feature = "vertex-no-google-auth"
    )))
)]
pub use google::GooglePlatform;
#[cfg(any(feature = "google-cloud", feature = "vertex"))]
pub use google_cloud_auth;
#[cfg(feature = "google-cloud-no-google-auth")]
#[cfg_attr(
    docsrs,
    doc(cfg(any(feature = "google-cloud", feature = "google-cloud-no-google-auth")))
)]
pub mod google_cloud;
#[cfg(feature = "vertex-no-google-auth")]
#[cfg_attr(
    docsrs,
    doc(cfg(any(feature = "vertex", feature = "vertex-no-google-auth")))
)]
pub mod vertex;

// Microsoft
#[cfg(feature = "foundry")]
pub mod foundry;

// Shared
mod settings;
mod tokens;

pub use crate::client::{Builder, ClaudeApi, Platform};

/// The `gen_ai.provider.name` of a platform's spans, if it is not `anthropic`. An extension of the
/// platform's `Host`.
#[derive(Clone)]
pub(crate) struct GenAiProvider(pub(crate) &'static str);
