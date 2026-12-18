// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

//! File access for profiles: permission checks and atomic writes.

use std::{
    fs,
    io::{self, Read as _, Seek as _, Write as _},
    path::{Path, PathBuf},
    time::Duration,
};

use crate::{credentials::with_path, transport::AsyncSleep};

/// How long a program waits for the lock of a file that another program holds.
const LOCK_WAIT: Duration = Duration::from_secs(5);

/// Who may read a file.
#[derive(Clone, Copy)]
pub(super) enum Access {
    All,
    Owner,
}

/// Reads a file. On Unix, fails if other users can write to it. With [`Access::Owner`], also fails
/// if they have any other access to it.
pub(super) fn read(path: &Path, access: Access) -> io::Result<Vec<u8>> {
    // Opening a FIFO would block.
    if fs::metadata(path).is_ok_and(|found| !found.is_file()) {
        let message = format!("{} is not a file", path.display());
        return Err(io::Error::new(io::ErrorKind::InvalidData, message));
    }
    let failed = |error| with_path(error, "read", path);
    let mut file = fs::File::open(path).map_err(failed)?;
    check_permissions(&file, path, access)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(failed)?;
    Ok(bytes)
}

/// Like [`read`], for text.
pub(super) fn read_text(path: &Path, access: Access) -> io::Result<String> {
    String::from_utf8(read(path, access)?).map_err(|error| {
        let error = io::Error::new(io::ErrorKind::InvalidData, error.utf8_error());
        with_path(error, "read", path)
    })
}

#[cfg(unix)]
fn check_permissions(file: &fs::File, path: &Path, access: Access) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    let metadata = file
        .metadata()
        .map_err(|error| with_path(error, "read", path))?;
    let mode = metadata.permissions().mode() & 0o777;
    let (forbidden, fix) = match access {
        Access::All => (0o022, "go-w"),
        Access::Owner => (0o077, "600"),
    };
    if mode & forbidden == 0 {
        return Ok(());
    }
    let path = path.display();
    let message = format!(
        "{path} has permissions that are too open (mode {mode:04o}); run `chmod {fix} {path}`"
    );
    Err(io::Error::new(io::ErrorKind::PermissionDenied, message))
}

#[cfg(not(unix))]
#[expect(clippy::unnecessary_wraps, reason = "only Unix has modes")]
fn check_permissions(_: &fs::File, _: &Path, _: Access) -> io::Result<()> {
    Ok(())
}

/// Writes a file atomically, for its owner alone, if `unchanged` returns true. A symlink is
/// replaced, because it could point at any file. A caller that has read the target as
/// credentials passes the target's path, and the result of [`lock()`] for it.
pub(super) fn write_if(
    path: &Path,
    bytes: &[u8],
    _lock: &Lock,
    unchanged: impl FnOnce() -> io::Result<bool>,
) -> io::Result<()> {
    let failed = |error| with_path(error, "write", path);
    let pending = AtomicWrite::new(path)
        .and_then(|mut pending| {
            pending.file.write_all(bytes)?;
            pending.file.sync_all()?;
            Ok(pending)
        })
        .map_err(failed)?;
    // The check comes last, so that a program that takes no lock has little time to change the
    // file before it is replaced.
    if unchanged()? {
        pending.commit(bytes).map_err(failed)?;
    }
    Ok(())
}

/// The lock that programs hold while they check and change a file: an exclusive lock on the file
/// `<path>.lock`. It is empty if that file could not be locked.
pub(in crate::credentials) struct Lock {
    _file: Option<fs::File>,
}

/// Takes the lock of `path`. If another program holds it, waits up to [`LOCK_WAIT`] in all.
pub(in crate::credentials) async fn lock(path: &Path, sleep: &impl AsyncSleep) -> Lock {
    let mut waited = Duration::ZERO;
    let locked = async {
        let mut name = path.as_os_str().to_owned();
        name.push(".lock");
        let mut file = fs::OpenOptions::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;

            file.mode(0o600);
        }
        create_dir(path)?;
        let file = file.write(true).create(true).truncate(false).open(name)?;
        let mut wait = Duration::from_millis(1);
        loop {
            match file.try_lock().map_err(io::Error::from) {
                Err(error) if error.kind() == io::ErrorKind::WouldBlock && waited < LOCK_WAIT => {
                    sleep.sleep(wait).await;
                    waited += wait;
                    wait = (wait * 2).min(Duration::from_millis(250));
                }
                locked => break locked.map(|()| file),
            }
        }
    };
    let locked = locked.await.inspect_err(|error| {
        tracing::debug!(
            target: "anthropic::credentials",
            %error,
            path = %path.display(),
            waited_ms = waited.as_millis(),
            "could not lock the credentials file, so it is written without the lock"
        );
    });
    Lock { _file: locked.ok() }
}

/// Checks that [`write_if()`] can be expected to succeed.
pub(in crate::credentials) fn check_writable(path: &Path) -> io::Result<()> {
    // A file can be mounted read-only in a writable directory.
    match fs::OpenOptions::new().write(true).open(path) {
        Err(error) if error.kind() == io::ErrorKind::ReadOnlyFilesystem => Err(error),
        // A full disk can still have room for an empty file.
        _ => AtomicWrite::new(path).and_then(|mut it| it.file.write_all(&[0; 4096])),
    }
    .map_err(|error| with_path(error, "write", path))
}

/// A temporary file that replaces `path` on commit and is removed on drop. It is used instead of
/// the `tempfile` crate, which the default build does not depend on.
struct AtomicWrite {
    path: PathBuf,
    temporary: PathBuf,
    file: fs::File,
}

impl AtomicWrite {
    fn new(path: &Path) -> io::Result<Self> {
        let path = path.to_owned();
        let temporary = parent(&path).join(format!(
            ".{}.{:016x}.tmp",
            path.file_name().unwrap_or_default().to_string_lossy(),
            crate::random::u64()
        ));
        let mut file = fs::OpenOptions::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;

            file.mode(0o600);
        }
        create_dir(&path)?;
        let file = file.write(true).create_new(true).open(&temporary)?;
        Ok(Self {
            path,
            temporary,
            file,
        })
    }

    /// Replaces the file with the temporary file, to which the caller has written `bytes`.
    fn commit(self, bytes: &[u8]) -> io::Result<()> {
        match fs::rename(&self.temporary, &self.path) {
            // A bind-mounted file cannot be replaced, so it is written in place.
            Err(error) if error.kind() == io::ErrorKind::ResourceBusy => {
                let mut mounted = fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&self.path)?;
                check_permissions(&mounted, &self.path, Access::Owner)?;
                let mut old = Vec::new();
                mounted.read_to_end(&mut old)?;
                // JSON may end in spaces, so no old text is left behind if the program is killed here.
                let mut new = bytes.to_vec();
                new.resize(new.len().max(old.len()), b' ');
                return overwrite(&mut mounted, &new).inspect_err(|_| {
                    // The old contents have their space on the disk already.
                    let _ = overwrite(&mut mounted, &old);
                });
            }
            renamed => renamed?,
        }
        // Best effort: makes the rename durable on systems that can sync a directory.
        if let Ok(dir) = fs::File::open(parent(&self.path)) {
            let _ = dir.sync_all();
        }
        Ok(())
    }
}

impl Drop for AtomicWrite {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.temporary);
    }
}

/// Creates the directory of `path`, for its owner alone, unless there is one.
fn create_dir(path: &Path) -> io::Result<()> {
    let mut dir = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;

        dir.mode(0o700);
    }
    dir.recursive(true).create(parent(path))
}

fn overwrite(file: &mut fs::File, bytes: &[u8]) -> io::Result<()> {
    file.rewind()?;
    file.write_all(bytes)?;
    file.set_len(bytes.len() as u64)?;
    file.sync_all()
}

fn parent(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}
