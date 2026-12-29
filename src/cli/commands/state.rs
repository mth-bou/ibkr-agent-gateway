//! Offline maintenance bypasses broker construction, startup recovery and MCP.

use crate::{
    cli::{StateCommand, output::print_output},
    internal::{
        audit::{AuditHmacKey, SqliteAuditWriter, backup_state_file, restore_state},
        domain::{ErrorCode, GatewayError},
        orders::IdempotencyKey,
    },
};

pub async fn run(command: &StateCommand, json: bool) -> Result<(), GatewayError> {
    let source = match command {
        StateCommand::Backup { key, .. }
        | StateCommand::ResolveLive { key, .. }
        | StateCommand::Restore { key, .. } => key,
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
        StateCommand::ResolveLive {
            database,
            account,
            idempotency_key,
            evidence_reference,
            confirm_not_applied,
            ..
        } => {
            if !confirm_not_applied || !(1..=256).contains(&evidence_reference.trim().len()) {
                return Err(GatewayError::new(
                    ErrorCode::ConfigInvalid,
                    "Resolution requires independent confirmation and an evidence reference",
                    false,
                    None,
                ));
            }
            let account = super::account::parse_account_id(account)?;
            let id = IdempotencyKey::new(idempotency_key)?;
            let event_id = SqliteAuditWriter::resolve_unapplied_live_write(
                database,
                key,
                &account,
                &id,
                evidence_reference.trim(),
            )
            .await?;
            print_output(
                json,
                "Unapplied operation resolved. Live kill switch remains closed.",
                &serde_json::json!({"status":"resolved_not_applied","audit_event_id":event_id}),
            )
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
