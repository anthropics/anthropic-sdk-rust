// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

#![doc = include_str!("lib.md")]
#![forbid(unsafe_code)]
#![warn(
    missing_debug_implementations,
    missing_docs,
    rust_2018_idioms,
    unreachable_pub
)]
#![warn(clippy::pedantic)]
// The shared code supports every kind of API, and this API may not use all of it.
#![allow(dead_code, unused_imports, unused_macros)]
// docs.rs builds with every feature and labels feature-gated items.
#![cfg_attr(docsrs, feature(doc_cfg))]
#![cfg_attr(docsrs, doc(auto_cfg(hide(target_family, values("wasm")))))]
// Links to feature-gated items resolve only when the feature is enabled.
#![cfg_attr(
    not(all(
        feature = "reqwest-0_13",
        feature = "admin",
        feature = "managed-agents",
        feature = "opentelemetry-0_33",
        feature = "schemars",
        feature = "test-util"
    )),
    allow(rustdoc::broken_intra_doc_links)
)]
#![allow(clippy::doc_markdown, reason = "docs name products and headers")]
#![allow(clippy::needless_pass_by_value, reason = "setters take values")]
#![allow(clippy::similar_names, reason = "names come from the API")]
#![allow(unknown_lints, reason = "the next lint is new in Rust 1.98")]
#![allow(clippy::unused_async_trait_impl, reason = "`async fn` is clearer")]
#![warn(unknown_lints)]
#![cfg_attr(test, allow(clippy::too_many_lines))]

// Declared first, so that rustdoc lists the methods defined in these modules before the methods
// that other modules add to the same types.
pub mod call;
mod client;
// The docs and names are generated from the API's spec.
#[allow(
    clippy::doc_lazy_continuation,
    clippy::doc_overindented_list_items,
    clippy::iter_not_returning_iterator,
    clippy::self_named_constructors,
    clippy::should_implement_trait
)]
pub mod resources;
pub mod transport;
mod unvalidated;

pub mod builder;
pub mod credentials;
mod data;
mod dispatch;
pub mod error;
mod helpers;
mod host;
mod into_params;
pub mod middleware;
mod multipart;
mod nullable;
mod optional;
pub mod pagination;
pub mod platforms;
mod random;
pub mod streaming;
pub mod telemetry;
mod time;
mod timestamp;
// The docs, names, fields and variants of these types are generated from the API's spec.
#[allow(
    clippy::doc_lazy_continuation,
    clippy::doc_overindented_list_items,
    clippy::iter_not_returning_iterator,
    clippy::large_enum_variant,
    clippy::len_without_is_empty,
    clippy::many_single_char_names,
    clippy::match_same_arms,
    clippy::should_implement_trait,
    clippy::struct_excessive_bools,
    clippy::struct_field_names,
    clippy::too_many_arguments,
    clippy::too_many_lines,
    clippy::type_complexity,
    clippy::wildcard_imports
)]
pub mod types;
pub mod webhooks;
mod wire;

// Declared after `platforms`, so that rustdoc lists the platform clients' constructors first.
mod hosts;

#[doc(inline)]
pub use crate::types::shared::ErrorType;
#[doc(no_inline)]
pub use ::http::{HeaderMap, Method, StatusCode, header};
#[doc(inline)]
pub use call::{ApiResponse, Call, RequestOptions};
pub use client::{Client, ClientBuilder};
#[doc(inline)]
pub use error::{
    ApiError, ApiErrorKind, BodyError, CallError, ConfigError, DecodeError, Error, ErrorEvent,
    StreamError, WebhookError,
};
pub use helpers::json_schema;
pub use into_params::IntoParams;
pub use multipart::Upload;
pub use nullable::{IntoNullable, Nullable, OptionExt, ValueOrNull};
pub use optional::IntoOption;
#[doc(inline)]
pub use pagination::Page;
pub use timestamp::{Date, Timestamp};
#[doc(inline)]
pub use transport::BoxError;
pub use unvalidated::Unvalidated;

/// The version of this crate, which is sent in the `user-agent` header.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// A `Result` whose error type defaults to [`Error`].
pub type Result<T, E = Error> = std::result::Result<T, E>;

// Checks that the types that callers move between tasks and hold across an `.await` are `Send`,
// `Sync` and `Unpin`.
const _: () = {
    const fn assert_shared<T: Send + Sync + Unpin + 'static>() {}
    assert_shared::<Client>();
    assert_shared::<ClientBuilder>();
    assert_shared::<Call<()>>();
    assert_shared::<call::CallFuture<()>>();
    assert_shared::<RequestOptions>();
    assert_shared::<ApiResponse<()>>();
    assert_shared::<Upload>();
    assert_shared::<middleware::Next>();
    assert_shared::<middleware::SharedMiddleware>();
    assert_shared::<Page<()>>();
    assert_shared::<pagination::AutoPager<()>>();
    assert_shared::<pagination::Pages<()>>();
    assert_shared::<streaming::ByteStream>();
    assert_shared::<streaming::EventStream<()>>();
    assert_shared::<streaming::JsonlStream<()>>();
    assert_shared::<transport::Body>();
    assert_shared::<transport::SharedHttpClient>();
    assert_shared::<transport::SharedAsyncSleep>();
    assert_shared::<transport::TransportError>();
    assert_shared::<types::beta::messages::BetaToolRunner>();
    assert_shared::<types::beta::messages::BetaRunnableTool>();
};

// The README's examples are doc tests.
#[cfg(all(doctest, feature = "reqwest"))]
#[doc = include_str!("../README.md")]
struct ReadmeDoctests;
