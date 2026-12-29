//! Audit review commands.

use crate::cli::output::{print_output, write_stdout};
use crate::internal::audit::{AuditHmacKey, AuditTailRequest, SqliteAuditWriter};
use crate::internal::domain::{ErrorCode, GatewayError};
use std::sync::Arc;

/// Reads recent audit events from SQLite.
pub async fn tail(
    runtime_writer: &SqliteAuditWriter,
    database_url: &str,
    limit: u32,
    json: bool,
) -> Result<(), GatewayError> {
    let output = if database_url.trim().is_empty() {
        runtime_writer
            .tail_verified(AuditTailRequest::new(limit))
            .await?
    } else {
        let writer = SqliteAuditWriter::connect(database_url, cli_audit_key()?).await?;
        writer.tail(AuditTailRequest::new(limit)).await?
    };
    print_output(json, "audit tail loaded", &output)
}

/// Bounded monitoring for the configured database. The result labels the verification scope.
pub(crate) async fn tail_recent(
    writer: &SqliteAuditWriter,
    limit: u32,
    json: bool,
) -> Result<(), GatewayError> {
    let output = writer.tail_recent(AuditTailRequest::new(limit)).await?;
    print_output(
        json,
        "Only recent audit records verified. Earlier history was skipped.",
        &serde_json::json!({"verification":"recent_only","events":output.events}),
    )
}

/// Exports recent audit events as JSONL.
pub async fn export(
    runtime_writer: &SqliteAuditWriter,
    database_url: &str,
    limit: u32,
    json: bool,
) -> Result<(), GatewayError> {
    let output = if database_url.trim().is_empty() {
        runtime_writer
            .export_jsonl(AuditTailRequest::new(limit))
            .await?
    } else {
        let writer = SqliteAuditWriter::connect(database_url, cli_audit_key()?).await?;
        writer.export_jsonl(AuditTailRequest::new(limit)).await?
    };
    if json {
        print_output(true, "audit export loaded", &output)
    } else {
        write_stdout(format_args!("{}", output.payload_jsonl))
    }
}

/// Verifies the full chained HMAC audit log.
pub async fn verify(
    runtime_writer: &SqliteAuditWriter,
    database_url: &str,
    hmac_secret_env: &str,
    json: bool,
) -> Result<(), GatewayError> {
    let output = if database_url.trim().is_empty() {
        runtime_writer.verify_chain().await?
    } else {
        if hmac_secret_env.trim().is_empty() {
            return Err(GatewayError::new(
                ErrorCode::ConfigInvalid,
                "External audit verification requires an audit HMAC key",
                false,
                Some("Pass --hmac-secret-env with the original audit HMAC secret".to_string()),
            ));
        }
        let writer =
            SqliteAuditWriter::connect(database_url, audit_key_from_env(hmac_secret_env)?).await?;
        writer.verify_chain().await?
    };
    print_output(json, "audit chain verified", &output)?;
    if output.chain_valid {
        Ok(())
    } else {
        Err(GatewayError::new(
            ErrorCode::AuditChainInvalid,
            "Audit chain verification failed",
            false,
            Some("Investigate local audit storage for tampering".to_string()),
        ))
    }
}

/// External tail and export read existing rows without verifying their HMAC.
/// External verification always loads the original key separately.
fn cli_audit_key() -> Result<Arc<AuditHmacKey>, GatewayError> {
    Ok(Arc::new(AuditHmacKey::ephemeral()?))
}

pub(super) fn audit_key_from_env(env_name: &str) -> Result<Arc<AuditHmacKey>, GatewayError> {
    let value = crate::cli::runtime::secret_from_env(env_name, "--hmac-secret-env")?;
    Ok(Arc::new(AuditHmacKey::new(value.into_bytes())?))
}
