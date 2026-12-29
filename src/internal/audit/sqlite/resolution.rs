//! Offline disposition of one externally verified, unapplied live operation.

use super::{AuditEvent, AuditHmacKey, SqliteAuditWriter, map_audit_error};
use crate::internal::{
    audit::{AuditResultStatus, hmac_sha256_hex, state_backup::quarantine_error},
    domain::{AccountId, AuditEventId, ErrorCode, GatewayError},
    orders::IdempotencyKey,
};
use sqlx_core::{query::query, row::Row};
use sqlx_sqlite::{SqliteConnectOptions, SqlitePoolOptions, SqliteSynchronous};
use std::{path::Path, sync::Arc};
use time::OffsetDateTime;

fn refused() -> GatewayError {
    GatewayError::new(
        ErrorCode::LiveGateMissing,
        "No matching unresolved live reservation eligible for offline resolution",
        false,
        Some("Check the original database, key, account and operation. Stop writers, close the live switch and wait at least one minute after a crash.".into()),
    )
}

impl SqliteAuditWriter {
    // Use the existing database without creating it, changing journal mode,
    // running migrations or connecting to a broker.
    pub(crate) async fn resolve_unapplied_live_write(
        database: &Path,
        key: Arc<AuditHmacKey>,
        account: &AccountId,
        id: &IdempotencyKey,
        evidence: &str,
    ) -> Result<AuditEventId, GatewayError> {
        let options = SqliteConnectOptions::new()
            .filename(database)
            .create_if_missing(false)
            .synchronous(SqliteSynchronous::Full);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .map_err(|e| map_audit_error(e, "open existing workflow database"))?;
        let writer = Self::snapshot_reader(pool, key);
        let result = writer.resolve_unapplied(account, id, evidence).await;
        writer.pool.close().await;
        result
    }

    async fn resolve_unapplied(
        &self,
        account: &AccountId,
        id: &IdempotencyKey,
        evidence: &str,
    ) -> Result<AuditEventId, GatewayError> {
        let hash = self.compute_account_id_hash(account.as_str())?;
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|e| map_audit_error(e, "start offline resolution"))?;
        let controls = query("SELECT
            EXISTS(SELECT 1 FROM gateway_controls WHERE control_name='restoration_quarantine'),
            (SELECT json_extract(payload_json, '$.state') FROM gateway_controls WHERE control_name='live_kill_switch')")
            .fetch_one(&mut *tx).await.map_err(|e|map_audit_error(e,"read operator controls"))?;
        if controls.try_get::<bool, _>(0).map_err(|_| refused())? {
            return Err(quarantine_error());
        }
        // Require an explicit operator close, including on older databases.
        if controls
            .try_get::<Option<&str>, _>(1)
            .map_err(|_| refused())?
            != Some("closed")
        {
            return Err(refused());
        }
        let now = OffsetDateTime::now_utc().unix_timestamp();
        let row = query("SELECT i.operation, i.status FROM order_idempotency_records AS i
            JOIN live_execution_reservations AS r ON r.idempotency_key=i.idempotency_key
            WHERE i.idempotency_key=?1 AND r.account_id_hash=?2
              AND i.workflow_kind='live' AND i.operation IN ('submit','modify')
              AND json_extract(i.payload_json, '$.account_id')=?3
              AND json_extract(i.payload_json, '$.operation')=i.operation
              AND json_extract(i.payload_json, '$.workflow')='live'
              AND (i.status='failed_after_writer' OR (i.status='pending_writer' AND i.updated_at<=?4))")
            .bind(id.as_str()).bind(hash.as_str()).bind(account.as_str()).bind(now-60)
            .fetch_optional(&mut *tx).await.map_err(|e|map_audit_error(e,"verify unresolved operation"))?
            .ok_or_else(refused)?;
        if !self.scan_chain_in(&mut tx, |_, _| {}).await?.chain_valid {
            return Err(GatewayError::new(
                ErrorCode::AuditChainInvalid,
                "Cannot resolve against a broken audit chain",
                false,
                None,
            ));
        }

        let mut event =
            AuditEvent::local_tool("state.resolve-live", "", AuditResultStatus::Completed);
        // Authority here is possession of the original offline key and database.
        event.scopes.clear();
        event.account_id_hash = Some(hash);
        event.input_hash = Some(
            hmac_sha256_hex(self.audit_hmac_key.as_bytes(), id.as_str().as_bytes())
                .map_err(|_| refused())?,
        );
        let evidence_digest = hmac_sha256_hex(self.audit_hmac_key.as_bytes(), evidence.as_bytes())
            .map_err(|_| refused())?;
        event
            .metadata
            .insert("evidence_digest".into(), evidence_digest.into());
        for field in ["operation", "status"] {
            event.metadata.insert(
                field.into(),
                row.try_get::<String, _>(field)
                    .map_err(|_| refused())?
                    .into(),
            );
        }
        event
            .metadata
            .insert("resolution".into(), "not_applied".into());
        self.append_in(&mut tx, &event).await?;

        // Retain the key and all approval reservations permanently. No retry
        // or reopening of the kill switch is implied by releasing this lock.
        query("UPDATE order_idempotency_records SET status='resolved_not_applied', updated_at=?1 WHERE idempotency_key=?2")
            .bind(now).bind(id.as_str()).execute(&mut *tx).await.map_err(|e|map_audit_error(e,"retire unresolved operation"))?;
        query("DELETE FROM live_execution_reservations WHERE idempotency_key=?1")
            .bind(id.as_str())
            .execute(&mut *tx)
            .await
            .map_err(|e| map_audit_error(e, "release resolved account reservation"))?;
        tx.commit()
            .await
            .map_err(|e| map_audit_error(e, "commit offline resolution"))?;
        Ok(event.event_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internal::{
        audit::{
            OrderIdempotencyOperation, OrderIdempotencyRecoveryContext, OrderIdempotencyWorkflow,
        },
        domain::{BrokerOrderId, LocalUserId},
        orders::KillSwitch,
    };

    #[tokio::test]
    async fn stale_modify_resolution_is_atomic_and_refuses_quarantine_or_a_broken_chain()
    -> Result<(), Box<dyn std::error::Error>> {
        let db =
            SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?))
                .await?;
        let account = AccountId::from_static("U1234567");
        let ctx = OrderIdempotencyRecoveryContext {
            workflow: OrderIdempotencyWorkflow::Live,
            operation: OrderIdempotencyOperation::Modify,
            account_id: account.clone(),
            broker_order_id: Some(BrokerOrderId::from_static("999")),
        };
        db.set_live_kill_switch(&KillSwitch::closed(
            LocalUserId::from_static("operator"),
            "stop",
        ))
        .await?;
        let id = IdempotencyKey::new("modify")?;
        db.insert_order_pending_with_context(&id, "hash", Some(&ctx))
            .await?;
        query("UPDATE order_idempotency_records SET updated_at=0")
            .execute(db.test_pool())
            .await?;
        query("INSERT INTO gateway_controls (control_name,payload_json) VALUES ('restoration_quarantine','{}')").execute(db.test_pool()).await?;
        assert!(db.resolve_unapplied(&account, &id, "case").await.is_err());
        query("DELETE FROM gateway_controls WHERE control_name='restoration_quarantine'")
            .execute(db.test_pool())
            .await?;
        query("CREATE TRIGGER reject_resolution BEFORE UPDATE ON order_idempotency_records BEGIN SELECT RAISE(ABORT,'rollback'); END").execute(db.test_pool()).await?;
        assert!(db.resolve_unapplied(&account, &id, "case").await.is_err());
        assert_eq!(db.verify_chain().await?.events_scanned, 0);
        query("DROP TRIGGER reject_resolution")
            .execute(db.test_pool())
            .await?;
        db.resolve_unapplied(&account, &id, "case").await?;
        let other = IdempotencyKey::new("another")?;
        db.insert_order_pending_with_context(&other, "hash", Some(&ctx))
            .await?;
        query("UPDATE order_idempotency_records SET updated_at=0")
            .execute(db.test_pool())
            .await?;
        query("UPDATE audit_events SET payload_json='{}'")
            .execute(db.test_pool())
            .await?;
        assert_eq!(
            db.resolve_unapplied(&account, &other, "case")
                .await
                .err()
                .map(|e| e.code),
            Some(ErrorCode::AuditChainInvalid)
        );
        assert_eq!(db.pending_order_idempotency_records().await?.len(), 1);
        Ok(())
    }
}
