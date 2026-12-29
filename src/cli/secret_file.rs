//! Bounded, single-line secret files for unattended local clients.
use crate::internal::domain::{ErrorCode, GatewayError};
use std::fs;
use std::io::Read;
use std::path::Path;

pub(super) fn read(path: &Path) -> Result<String, GatewayError> {
    const LIMIT: u64 = 4096;
    let invalid = || {
        GatewayError::new(
        ErrorCode::ConfigInvalid,
        "The configured secret file is missing, unsafe or invalid",
        false,
        Some("Use a private regular file with one UTF-8 line, at most 4096 bytes (Unix mode 0600)".into()),
    )
    };
    let metadata = fs::symlink_metadata(path).map_err(|_| invalid())?;
    if !metadata.is_file() || metadata.len() > LIMIT {
        return Err(invalid());
    }
    let file = fs::File::open(path).map_err(|_| invalid())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let opened = file.metadata().map_err(|_| invalid())?;
        if opened.mode() & 0o077 != 0
            || opened.nlink() != 1
            || opened.ino() != metadata.ino()
            || opened.dev() != metadata.dev()
        {
            return Err(invalid());
        }
    }
    let mut value = String::new();
    file.take(LIMIT + 1)
        .read_to_string(&mut value)
        .map_err(|_| invalid())?;
    if value.len() > LIMIT as usize {
        return Err(invalid());
    }
    if value.ends_with('\n') {
        value.pop();
        if value.ends_with('\r') {
            value.pop();
        }
    }
    if value.trim().is_empty() || value.contains(['\n', '\r', '\0']) {
        return Err(invalid());
    }
    Ok(value)
}
