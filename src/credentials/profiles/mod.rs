// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

//! Profiles: named authentication settings, stored in files.
//!
//! A profile contains the settings of an [OAuth login](UserOAuth) or of a
//! [workload identity](OidcFederation). Profiles are shared with the other Anthropic SDKs and with
//! the [`ant` CLI], Anthropic's command-line tool. [`ConfigDir`] reads them.
//!
//! [`ClientBuilder::profile`](crate::ClientBuilder::profile) authenticates with a saved profile, and
//! [`profile_config`](crate::ClientBuilder::profile_config) with one built in code.
//!
//! [`ant` CLI]: https://platform.claude.com/docs/en/cli-sdks-libraries/cli/quickstart

mod client;
mod config;
mod dir;
mod files;
pub(super) mod resolve;
mod stored;

use std::io;

use serde_json::Value;

pub use config::{
    Authentication, IdentityTokenSource, OidcFederation, ProfileConfig, UnknownAuthentication,
    UserOAuth,
};
pub use dir::ConfigDir;
pub(super) use files::check_writable;
pub(super) use stored::{StoredCredentials, saved_elsewhere};

/// The format version of profile files and credentials files.
const VERSION: &str = "1.0";

/// Rejects a file whose `version` entry names another major version. The entry is a string or a
/// number, and a file without one counts as 1.0.
fn check_version(version: &Value) -> io::Result<()> {
    let is_known = |version: &str| version.split('.').next() == VERSION.split('.').next();
    let number = version.as_number().map(ToString::to_string);
    match version.as_str().or(number.as_deref()) {
        Some(version) if !is_known(version) => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!("its format version is {version}; this version of the SDK supports {VERSION}"),
        )),
        _ => Ok(()),
    }
}
