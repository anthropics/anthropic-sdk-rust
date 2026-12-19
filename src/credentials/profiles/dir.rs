// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

use std::{
    io,
    path::{Path, PathBuf},
};

use serde::Deserialize as _;
use serde_json::Value;

use super::{
    ProfileConfig,
    config::Object,
    files::{self, Access},
};
use crate::credentials::{env::Env, with_path};

/// The directory that contains the [profiles](super).
///
/// A profile is the file `configs/<name>.json`, and its tokens are in `credentials/<name>.json` by
/// default. The file `active_config` names the active profile, which
/// [`ClientBuilder::from_env`](crate::ClientBuilder::from_env) uses if it finds no other
/// credential.
///
/// ```no_run
/// use anthropic::credentials::profiles::ConfigDir;
///
/// let dir = ConfigDir::from_env()?;
/// let name = dir.active_profile()?;
/// println!("{name}: {:?}", dir.load(&name)?.base_url);
/// # Ok::<(), std::io::Error>(())
/// ```
///
/// # Errors
///
/// A profile name may contain only ASCII letters, digits, `_`, `.` and `-`, and cannot be empty,
/// `.` or `..`. A method that is given any other name fails with
/// [`InvalidInput`](io::ErrorKind::InvalidInput). The message of an error about a file includes
/// the file's path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigDir {
    path: PathBuf,
}

impl ConfigDir {
    /// Uses the directory at `path`.
    #[must_use]
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Uses the directory named by `ANTHROPIC_CONFIG_DIR`, or else the default directory.
    ///
    /// The default is `%APPDATA%\Anthropic` on Windows. On other systems it is
    /// `$XDG_CONFIG_HOME/anthropic` if that variable is an absolute path, and otherwise
    /// `~/.config/anthropic`.
    ///
    /// `XDG_CONFIG_HOME`, `HOME`, `APPDATA` and `USERPROFILE` are ignored unless they are absolute
    /// paths. A leading `~` in a variable is not expanded.
    ///
    /// # Errors
    ///
    /// Fails with [`InvalidInput`](io::ErrorKind::InvalidInput) if `ANTHROPIC_CONFIG_DIR` is a
    /// relative path, and with [`NotFound`](io::ErrorKind::NotFound) if no variable locates the
    /// directory.
    pub fn from_env() -> io::Result<Self> {
        Self::from_vars(&Env::Process)
    }

    /// Returns the path of the directory.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns the name in the file `active_config`, or `default` if there is none.
    /// `ANTHROPIC_PROFILE` is not read. This does blocking I/O.
    ///
    /// # Errors
    ///
    /// Fails if `active_config` exists and cannot be read, or if its mode lets the group or others
    /// write (Unix only).
    pub fn active_profile(&self) -> io::Result<String> {
        Ok(self
            .chosen_profile()?
            .unwrap_or_else(|| "default".to_owned()))
    }

    /// Reads a profile, without [filling it from the environment](ProfileConfig::fill_from_env).
    /// This does blocking I/O.
    ///
    /// You can pass the profile to [`profile_config`](crate::ClientBuilder::profile_config).
    ///
    /// # Errors
    ///
    /// Fails if the file cannot be read or parsed as a profile. It does not check whether a client
    /// can authenticate with the profile. Besides the usual kinds of I/O errors, the error kind is:
    ///
    /// - [`NotFound`](io::ErrorKind::NotFound) if there is no such profile,
    /// - [`InvalidData`](io::ErrorKind::InvalidData) if the file is not a profile,
    /// - [`Unsupported`](io::ErrorKind::Unsupported) if this SDK does not support the major
    ///   version of the file's format, and
    /// - [`PermissionDenied`](io::ErrorKind::PermissionDenied) if the file's mode lets the group or
    ///   others write (Unix only).
    pub fn load(&self, name: &str) -> io::Result<ProfileConfig> {
        let path = self.config_path(name)?;
        let invalid = |error: serde_json::Error| {
            let error = io::Error::new(io::ErrorKind::InvalidData, error);
            with_path(error, "read the profile", &path)
        };
        let text = files::read_text(&path, Access::All)?;
        let Object(entries) = crate::wire::parse(&text).map_err(invalid)?;
        let profile = Value::Object(entries);
        // A file of a later version may not have the shape of a profile of this one.
        let checked = match &profile["version"] {
            version @ (Value::Null | Value::String(_) | Value::Number(_)) => {
                super::check_version(version)
            }
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "its version is neither a string nor a number",
            )),
        };
        checked.map_err(|error| with_path(error, "read the profile", &path))?;
        let mut config = ProfileConfig::deserialize(profile).map_err(invalid)?;
        config.default_login_path = Some(self.file("credentials", name)?);
        config.path = Some(path);
        Ok(config)
    }

    pub(in crate::credentials) fn config_path(&self, name: &str) -> io::Result<PathBuf> {
        self.file("configs", name)
    }

    pub(in crate::credentials) fn from_vars(env: &Env) -> io::Result<Self> {
        // A relative path would load a profile from the working directory, and a profile chooses
        // the host that tokens are sent to.
        let absolute = |name| env.path(name).filter(|path| path.is_absolute());
        let default = || {
            if cfg!(windows) {
                let roaming = || Some(absolute("USERPROFILE")?.join("AppData").join("Roaming"));
                Some(absolute("APPDATA").or_else(roaming)?.join("Anthropic"))
            } else {
                let config = || Some(absolute("HOME")?.join(".config"));
                let config = absolute("XDG_CONFIG_HOME").or_else(config)?;
                Some(config.join("anthropic"))
            }
        };
        let chosen = env.path("ANTHROPIC_CONFIG_DIR");
        if let Some(path) = chosen.as_ref().filter(|path| path.is_relative()) {
            let path = path.to_string_lossy();
            let hint = if path.starts_with('~') {
                "; `~` is not expanded"
            } else {
                ""
            };
            let message =
                format!("ANTHROPIC_CONFIG_DIR must be an absolute path, but it is {path:?}{hint}");
            return Err(io::Error::new(io::ErrorKind::InvalidInput, message));
        }
        let path = chosen.or_else(default);
        path.map(Self::new).ok_or_else(|| {
            let home = if cfg!(windows) { "APPDATA" } else { "HOME" };
            let message = format!(
                "set ANTHROPIC_CONFIG_DIR or {home} to an absolute path to locate the profile directory"
            );
            io::Error::new(io::ErrorKind::NotFound, message)
        })
    }

    pub(in crate::credentials) fn chosen_profile(&self) -> io::Result<Option<String>> {
        let path = self.path.join("active_config");
        match files::read_text(&path, Access::All) {
            Ok(name) => Ok(Some(name.trim().to_owned()).filter(|name| !name.is_empty())),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn file(&self, dir: &str, name: &str) -> io::Result<PathBuf> {
        if !is_name(name) {
            let message = format!(
                "{name:?} is not a valid profile name: use only ASCII letters, digits, `_`, `.` and `-`, and not an empty name, `.` or `..`"
            );
            return Err(io::Error::new(io::ErrorKind::InvalidInput, message));
        }
        Ok(self.path.join(dir).join(format!("{name}.json")))
    }
}

fn is_name(name: &str) -> bool {
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-');
    !matches!(name, "" | "." | "..") && name.chars().all(plain)
}
