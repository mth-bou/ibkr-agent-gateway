#![cfg(unix)]
use std::{ffi::OsStr, os::unix::ffi::OsStrExt, process::Command};

#[test]
fn invalid_os_path_reports_a_normal_config_error() -> Result<(), Box<dyn std::error::Error>> {
    let output = Command::new(env!("CARGO_BIN_EXE_ibkr-agent"))
        .arg("--config")
        .arg(OsStr::from_bytes(b"missing-\xff.yaml"))
        .args(["health", "--json"])
        .output()?;
    assert_eq!(output.status.code(), Some(7));
    let error: serde_json::Value = serde_json::from_slice(&output.stderr)?;
    assert_eq!(error["code"], "CONFIG_INVALID");
    Ok(())
}
