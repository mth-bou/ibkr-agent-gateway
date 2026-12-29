//! Offline maintenance bypasses broker construction, startup recovery and MCP.

use crate::{
    cli::{StateCommand, output::print_output},
    internal::{
        audit::{AuditHmacKey, backup_state_file, restore_state},
        domain::{ErrorCode, GatewayError},
    },
};

pub async fn run(command: &StateCommand, json: bool) -> Result<(), GatewayError> {
    let source = match command {
        StateCommand::Backup { key, .. } | StateCommand::Restore { key, .. } => key,
    };
    let key = match (&source.hmac_secret_env, &source.hmac_secret_file) {
        (None, Some(path)) => std::sync::Arc::new(AuditHmacKey::new(
            crate::cli::secret_file::read(path)?.into_bytes(),
        )?),
        (Some(name), None)
            if !name.is_empty()
                && name
                    .bytes()
                    .all(|value| value.is_ascii_alphanumeric() || value == b'_') =>
        {
            super::audit::audit_key_from_env(name)?
        }
        _ => {
            return Err(GatewayError::new(
                ErrorCode::ConfigInvalid,
                "Invalid HMAC key source",
                false,
                None,
            ));
        }
    };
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
