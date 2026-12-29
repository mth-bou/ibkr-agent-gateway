//! Explicit bounded monitoring. Full verification remains the default.

use super::{
    AuditContext, AuditTail, AuditTailRecord, AuditTailRequest, ErrorCode, GatewayError,
    SqliteAuditWriter, compute_chain_hash, deserialize_audit_payload,
};
use sqlx_core::{query::query, row::Row};

impl SqliteAuditWriter {
    pub(crate) async fn tail_recent(
        &self,
        request: AuditTailRequest,
    ) -> Result<AuditTail, GatewayError> {
        let limit = request.normalized_limit() as usize;
        // One SQLite snapshot. The extra row supplies only the predecessor hash,
        // never a claim that the prefix itself was verified.
        let rows=query("SELECT sequence_id,event_id,payload_json,chain_hash FROM audit_events ORDER BY sequence_id DESC LIMIT ?1")
            .bind(i64::from(request.normalized_limit())+1)
            .fetch_all(&self.pool).await.audit_context("read recent audit links")?;
        let mut events = Vec::with_capacity(rows.len().min(limit));
        for (index, row) in rows.iter().take(limit).enumerate() {
            let prev = rows
                .get(index + 1)
                .map(|p| p.try_get::<&str, _>("chain_hash"))
                .transpose()
                .audit_context("decode recent audit link")?
                .unwrap_or_default();
            let id: &str = row
                .try_get("event_id")
                .audit_context("decode recent audit link")?;
            let payload: &str = row
                .try_get("payload_json")
                .audit_context("decode recent audit link")?;
            let stored: &str = row
                .try_get("chain_hash")
                .audit_context("decode recent audit link")?;
            if stored != compute_chain_hash(&self.audit_hmac_key, prev, id, payload)? {
                return Err(GatewayError::new(
                    ErrorCode::AuditChainInvalid,
                    "Recent audit chain link is invalid",
                    false,
                    Some("Preserve the database and run audit verify".into()),
                ));
            }
            events.push(AuditTailRecord {
                sequence_id: row
                    .try_get("sequence_id")
                    .audit_context("decode recent audit link")?,
                event: deserialize_audit_payload(payload, "recent audit event", "audit")?,
            });
        }
        Ok(AuditTail { events })
    }
}

#[tokio::test]
async fn recent_reads_check_each_returned_link_without_claiming_earlier_integrity()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::internal::audit::{AuditEvent, AuditHmacKey, AuditResultStatus};
    let writer = SqliteAuditWriter::connect(
        "sqlite::memory:",
        std::sync::Arc::new(AuditHmacKey::ephemeral()?),
    )
    .await?;
    let request = AuditTailRequest::new(2);
    assert!(writer.tail_recent(request).await?.events.is_empty());
    for _ in 0..4 {
        writer
            .append(&AuditEvent::local_tool(
                "read",
                "test",
                AuditResultStatus::Completed,
            ))
            .await?;
    }
    assert_eq!(
        writer.tail_verified(request).await?,
        writer.tail_recent(request).await?
    );
    query("UPDATE audit_events SET payload_json='{}' WHERE sequence_id=1")
        .execute(writer.test_pool())
        .await?;
    assert_eq!(writer.tail_recent(request).await?.events.len(), 2);
    assert!(writer.tail_verified(request).await.is_err());
    query("UPDATE audit_events SET payload_json='{}' WHERE sequence_id=3")
        .execute(writer.test_pool())
        .await?;
    assert_eq!(
        writer.tail_recent(request).await.err().map(|e| e.code),
        Some(ErrorCode::AuditChainInvalid)
    );
    Ok(())
}
