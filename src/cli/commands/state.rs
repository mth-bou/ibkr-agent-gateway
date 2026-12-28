//! Offline maintenance bypasses broker construction, startup recovery and MCP.

use crate::{
    cli::{StateCommand, output::print_output},
    internal::{
        audit::{AuditHmacKey, backup_state_file, restore_state},
        domain::{ErrorCode, GatewayError},
    },
};
use std::sync::Arc;

pub async fn run(command: &StateCommand, json: bool) -> Result<(), GatewayError> {
    let name = match command {
        StateCommand::Backup {
            hmac_secret_env, ..
        }
        | StateCommand::Restore {
            hmac_secret_env, ..
        } => hmac_secret_env,
    };
    if name.is_empty()
        || !name
            .bytes()
            .all(|value| value.is_ascii_alphanumeric() || value == b'_')
    {
        return Err(GatewayError::new(
            ErrorCode::ConfigInvalid,
            "Invalid HMAC environment-variable name",
            false,
            None,
        ));
    }
    let key = Arc::new(AuditHmacKey::new(
        std::env::var(name)
            .map_err(|_| {
                GatewayError::new(
                    ErrorCode::ConfigInvalid,
                    "State maintenance requires its configured HMAC environment variable",
                    false,
                    None,
                )
            })?
            .into_bytes(),
    )?);
    match command {
        StateCommand::Backup {
            database, output, ..
        } => {
            let report = backup_state_file(database, output, key).await?;
            print_output(json, "complete runtime state backed up", &report)
        }
        StateCommand::Restore { input, output, .. } => {
            let report = restore_state(input, output, key).await?;
            print_output(
                json,
                "runtime state restored with broker writes quarantined",
                &report,
            )
        }
    }
}
