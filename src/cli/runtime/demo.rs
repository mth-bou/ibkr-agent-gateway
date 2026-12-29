//! Per-user storage for the unconfigured fake backend only.

use crate::cli::profile::home_directory;
use crate::internal::domain::{ErrorCode, GatewayError};
use crate::internal::private_fs;
use std::{fs, io};

fn unavailable() -> GatewayError {
    GatewayError::new(
        ErrorCode::ConfigInvalid,
        "Cannot open a private demo database",
        false,
        Some("Check ~/.ibkr-agent-demo permissions or pass an explicit --config".into()),
    )
}

fn created_or_existing<T>(result: io::Result<T>) -> Result<(), GatewayError> {
    match result {
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(_) => Err(unavailable()),
    }
}

pub(super) fn audit_database_url() -> Result<String, GatewayError> {
    // In-process Cargo tests use independent databases. Tests of the executable
    // exercise the persistent path below with isolated home directories.
    if std::env::current_exe()
        .is_ok_and(|path| path.parent().is_some_and(|parent| parent.ends_with("deps")))
    {
        return Ok("sqlite::memory:".into());
    }
    let home = home_directory()?;
    // The setup directory must remain absent until init. Never migrate or
    // inspect a legacy database from the shared temporary directory.
    let directory = home.join(".ibkr-agent-demo");
    created_or_existing(private_fs::create_dir(&directory))?;
    let dir = fs::symlink_metadata(&directory).map_err(|_| unavailable())?;
    if !dir.is_dir() {
        return Err(unavailable());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if dir.mode() & 0o077 != 0
            || dir.uid() != fs::metadata(home).map_err(|_| unavailable())?.uid()
        {
            return Err(unavailable());
        }
    }

    let database = directory.join("audit.sqlite3");
    let url = super::sqlite_url_from_path(&database)?;
    created_or_existing(private_fs::create_file(&database))?;
    let file = fs::symlink_metadata(&database).map_err(|_| unavailable())?;
    if !file.is_file() {
        return Err(unavailable());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if file.mode() & 0o077 != 0 || file.uid() != dir.uid() || file.nlink() != 1 {
            return Err(unavailable());
        }
    }
    Ok(url)
}
