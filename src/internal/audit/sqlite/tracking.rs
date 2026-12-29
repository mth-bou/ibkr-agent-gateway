//! Live reconciliation backlog and account counters.

use super::{
    AuditContext, LiveRateCounts, PendingLiveOrderRecord, SqliteAuditWriter, live_status_name,
};
use crate::internal::audit::AuditEvent;
use crate::internal::domain::{AccountId, BrokerOrderId, CurrencyCode, ErrorCode, GatewayError};
use crate::internal::orders::receipt::simulation_outside_demo;
use crate::internal::orders::{LiveOrderLifecycleRecord, LiveOrderLifecycleStatus};
use sqlx_core::{query::query, row::Row};

pub(super) const UPSERT_PENDING: &str =
    "INSERT INTO live_orders_pending (account_id, broker_order_id, last_status, created_at, last_polled_at, revision)
     VALUES (?1, ?2, ?3, ?4, ?4, randomblob(16))
     ON CONFLICT(account_id, broker_order_id) DO UPDATE SET
         last_status = excluded.last_status,
         last_polled_at = excluded.last_polled_at,
         revision = excluded.revision";

impl SqliteAuditWriter {
    /// Commit the observed transition and its audit event only if the polled row still matches.
    pub(crate) async fn record_poll(
        &self,
        pending: &PendingLiveOrderRecord,
        status: LiveOrderLifecycleStatus,
        event: Option<&AuditEvent>,
    ) -> Result<bool, GatewayError> {
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .audit_context("begin reconciliation")?;
        let statement = if status.is_terminal() {
            query(
                "DELETE FROM live_orders_pending WHERE account_id=?1 AND broker_order_id=?2 AND last_status=?3 AND last_polled_at=?4 AND revision=?5",
            )
        } else {
            query(
                "UPDATE live_orders_pending SET last_status=?6,last_polled_at=unixepoch(),revision=randomblob(16) WHERE account_id=?1 AND broker_order_id=?2 AND last_status=?3 AND last_polled_at=?4 AND revision=?5",
            )
        };
        let mut statement = statement
            .bind(pending.account_id.as_str())
            .bind(pending.broker_order_id.as_str())
            .bind(live_status_name(pending.last_status))
            .bind(pending.last_polled_at)
            .bind(&pending.revision);
        if !status.is_terminal() {
            statement = statement.bind(live_status_name(status));
        }
        let result = statement
            .execute(&mut *tx)
            .await
            .audit_context("apply reconciliation")?;
        if result.rows_affected() != 1 {
            return Ok(false);
        }
        if let Some(event) = event {
            self.append_in(&mut tx, event).await?;
        }
        tx.commit().await.audit_context("commit reconciliation")?;
        Ok(true)
    }

    /// Adds or updates one live order in the reconciliation backlog.
    ///
    /// Terminal lifecycle records are removed instead of kept for polling.
    pub async fn upsert_live_order_pending(
        &self,
        lifecycle: &LiveOrderLifecycleRecord,
    ) -> Result<(), GatewayError> {
        if lifecycle.status.is_terminal() {
            return self
                .remove_live_order_pending(&lifecycle.account_id, &lifecycle.broker_order_id)
                .await;
        }

        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        query(UPSERT_PENDING)
            .bind(lifecycle.account_id.as_str())
            .bind(lifecycle.broker_order_id.as_str())
            .bind(live_status_name(lifecycle.status))
            .bind(now)
            .execute(&self.pool)
            .await
            .audit_context("upsert pending live order")?;
        Ok(())
    }

    /// Removes one live order from the reconciliation backlog.
    pub async fn remove_live_order_pending(
        &self,
        account_id: &AccountId,
        broker_order_id: &BrokerOrderId,
    ) -> Result<(), GatewayError> {
        query("DELETE FROM live_orders_pending WHERE account_id = ?1 AND broker_order_id = ?2")
            .bind(account_id.as_str())
            .bind(broker_order_id.as_str())
            .execute(&self.pool)
            .await
            .audit_context("remove pending live order")?;
        Ok(())
    }

    /// Lists live orders that are still non-terminal and should be polled.
    pub async fn pending_live_orders(&self) -> Result<Vec<PendingLiveOrderRecord>, GatewayError> {
        let rows = query(
            "SELECT account_id, broker_order_id, last_status, created_at, last_polled_at, revision
             FROM live_orders_pending
             ORDER BY last_polled_at ASC, created_at ASC",
        )
        .fetch_all(&self.pool)
        .await
        .audit_context("list pending live orders")?;

        rows.into_iter()
            .map(|row| {
                let account_id = row
                    .try_get::<String, _>("account_id")
                    .audit_context("decode live order account_id")?;
                let broker_order_id = row
                    .try_get::<String, _>("broker_order_id")
                    .audit_context("decode live order broker_order_id")?;
                let last_status = row
                    .try_get::<String, _>("last_status")
                    .audit_context("decode live order last_status")?;
                Ok(PendingLiveOrderRecord {
                    account_id: AccountId::new(account_id).ok_or_else(|| {
                        GatewayError::new(
                            ErrorCode::AuditWriteFailed,
                            "Stored pending live order account id is invalid",
                            true,
                            Some("Inspect local live order reconciliation storage".to_string()),
                        )
                    })?,
                    broker_order_id: BrokerOrderId::new(broker_order_id).ok_or_else(|| {
                        GatewayError::new(
                            ErrorCode::AuditWriteFailed,
                            "Stored pending live order broker order id is invalid",
                            true,
                            Some("Inspect local live order reconciliation storage".to_string()),
                        )
                    })?,
                    revision: row
                        .try_get("revision")
                        .audit_context("decode backlog revision")?,
                    last_status: parse_live_status(&last_status)?,
                    created_at: row
                        .try_get::<i64, _>("created_at")
                        .audit_context("decode live order created_at")?,
                    last_polled_at: row
                        .try_get::<i64, _>("last_polled_at")
                        .audit_context("decode live order last_polled_at")?,
                })
            })
            .collect()
    }

    /// Rebuilds the live reconciliation backlog from completed live lifecycle
    /// idempotency records.
    pub async fn rebuild_live_order_pending_from_idempotency(&self) -> Result<usize, GatewayError> {
        if self.workflow_writes_blocked().await? {
            return Ok(0);
        }
        // Typed live completions already update the queue atomically. Replaying
        // their receipts would resurrect orders retired by reconciliation.
        loop {
            let mut tx = self
                .pool
                .begin_with("BEGIN IMMEDIATE")
                .await
                .audit_context("begin backlog migration")?;
            let first_upgrade = query(
                "INSERT OR IGNORE INTO gateway_controls(control_name,payload_json)
                VALUES ('typed_backlog_v1','true')",
            )
            .execute(&mut *tx)
            .await
            .audit_context("record backlog upgrade")?;
            if first_upgrade.rows_affected() == 1 {
                // Older rebuilds treated paper receipts as live. Preserve mixed and
                // unclassified evidence, and never modify the original receipts.
                query("DELETE FROM live_orders_pending WHERE (account_id,broker_order_id) IN (
                    SELECT json_extract(payload_json,'$.account_id'), json_extract(payload_json,'$.broker_order_id')
                    FROM order_idempotency_records WHERE status='submitted' AND json_valid(payload_json)
                    GROUP BY 1,2 HAVING MIN(workflow_kind IS 'paper')=1
                )").execute(&mut *tx).await.audit_context("retire paper-only tracking entries")?;
            }
            let rows = query(
                "SELECT rowid, payload_json, created_at FROM order_idempotency_records
                WHERE status='submitted' AND workflow_kind IS NULL AND tracking_indexed=0
                ORDER BY created_at, updated_at, rowid LIMIT 256",
            )
            .fetch_all(&mut *tx)
            .await
            .audit_context("read legacy receipts")?;
            for row in &rows {
                let payload: &str = row
                    .try_get("payload_json")
                    .audit_context("decode legacy receipt")?;
                let rowid: i64 = row.try_get("rowid").audit_context("decode legacy row")?;
                let created: i64 = row
                    .try_get("created_at")
                    .audit_context("decode legacy time")?;
                if let Ok(value) = serde_json::from_str::<serde_json::Value>(payload)
                    && !simulation_outside_demo(&value)
                    && value.get("execution_correlation").is_some()
                    && let Ok(order) = serde_json::from_value::<LiveOrderLifecycleRecord>(value)
                {
                    if order.status.is_terminal() {
                        query("DELETE FROM live_orders_pending WHERE account_id=?1 AND broker_order_id=?2 AND last_polled_at<=?3")
                        .bind(order.account_id.as_str()).bind(order.broker_order_id.as_str()).bind(created)
                        .execute(&mut *tx).await.audit_context("retire legacy order")?;
                    } else {
                        query("INSERT INTO live_orders_pending(account_id,broker_order_id,last_status,created_at,last_polled_at,revision)
                          VALUES(?1,?2,?3,?4,?4,randomblob(16)) ON CONFLICT(account_id,broker_order_id) DO UPDATE SET last_status=excluded.last_status,revision=excluded.revision,last_polled_at=excluded.last_polled_at WHERE last_polled_at<=excluded.last_polled_at")
                        .bind(order.account_id.as_str()).bind(order.broker_order_id.as_str()).bind(live_status_name(order.status)).bind(created)
                        .execute(&mut *tx).await.audit_context("track legacy order")?;
                    }
                }
                query("UPDATE order_idempotency_records SET tracking_indexed=1 WHERE rowid=?1")
                    .bind(rowid)
                    .execute(&mut *tx)
                    .await
                    .audit_context("mark migrated order")?;
            }
            tx.commit()
                .await
                .audit_context("commit backlog migration")?;
            if rows.len() < 256 {
                break;
            }
        }
        let count: i64 =
            sqlx_core::query_scalar::query_scalar("SELECT COUNT(*) FROM live_orders_pending")
                .fetch_one(&self.pool)
                .await
                .audit_context("count pending orders")?;
        Ok(usize::try_from(count).unwrap_or(usize::MAX))
    }

    /// Counts prior live submit records for server-side live rate limits.
    pub async fn live_rate_counts(
        &self,
        account_id: &AccountId,
        window_seconds: Option<u64>,
    ) -> Result<LiveRateCounts, GatewayError> {
        self.live_rate_counts_with_session_currency(account_id, window_seconds, None)
            .await
    }

    /// Counts prior live submit records and sums submitted notional for one currency.
    pub async fn live_rate_counts_with_session_currency(
        &self,
        account_id: &AccountId,
        window_seconds: Option<u64>,
        session_currency: Option<&CurrencyCode>,
    ) -> Result<LiveRateCounts, GatewayError> {
        self.session_counts(account_id, window_seconds, session_currency, false)
            .await
    }
}

fn parse_live_status(status: &str) -> Result<LiveOrderLifecycleStatus, GatewayError> {
    match status {
        "submitted" => Ok(LiveOrderLifecycleStatus::Submitted),
        "open" => Ok(LiveOrderLifecycleStatus::Open),
        "pending_cancel" => Ok(LiveOrderLifecycleStatus::PendingCancel),
        "filled" => Ok(LiveOrderLifecycleStatus::Filled),
        "cancelled" => Ok(LiveOrderLifecycleStatus::Cancelled),
        "refused" => Ok(LiveOrderLifecycleStatus::Refused),
        _ => Err(GatewayError::new(
            ErrorCode::AuditWriteFailed,
            "Stored pending live order status is invalid",
            true,
            Some("Inspect local live order reconciliation storage".to_string()),
        )),
    }
}

#[tokio::test]
async fn stale_poll_cannot_retire_a_newer_same_second_order_version()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::internal::audit::AuditHmacKey;
    use LiveOrderLifecycleStatus::{Filled, Open};
    let writer = SqliteAuditWriter::connect(
        "sqlite::memory:",
        std::sync::Arc::new(AuditHmacKey::ephemeral()?),
    )
    .await?;
    let order = LiveOrderLifecycleRecord {
        account_id: AccountId::from_static("U1234567"),
        broker_order_id: BrokerOrderId::from_static("912"),
        status: Open,
        notional: None,
        execution_correlation: None,
        updated_at: time::OffsetDateTime::now_utc(),
    };
    writer.upsert_live_order_pending(&order).await?;
    for replace in [false, true] {
        let old = writer.pending_live_orders().await?.remove(0);
        if replace {
            writer.upsert_live_order_pending(&order).await?;
        } else {
            assert!(writer.record_poll(&old, Open, None).await?);
        }
        // Pin both observations to the same wall clock second, even on a slow runner.
        query("UPDATE live_orders_pending SET last_polled_at=?1")
            .bind(old.last_polled_at)
            .execute(writer.test_pool())
            .await?;
        assert!(!writer.record_poll(&old, Filled, None).await?);
    }
    let fresh = writer.pending_live_orders().await?.remove(0);
    assert!(writer.record_poll(&fresh, Filled, None).await?);
    assert!(writer.pending_live_orders().await?.is_empty());
    Ok(())
}

#[test]
fn persisted_lifecycle_names_roundtrip_without_collapsing_terminal_states()
-> Result<(), GatewayError> {
    use LiveOrderLifecycleStatus::{Cancelled, Filled, Open, PendingCancel, Refused, Submitted};
    for status in [Submitted, Open, PendingCancel, Filled, Cancelled, Refused] {
        let wire = live_status_name(status);
        assert_eq!(serde_json::json!(status), wire);
        assert_eq!(parse_live_status(wire)?, status);
    }
    assert!(parse_live_status("unknown").is_err());
    Ok(())
}

#[tokio::test]
async fn migration_retires_an_order_even_if_its_fill_is_on_the_next_page()
-> Result<(), Box<dyn std::error::Error>> {
    let writer = SqliteAuditWriter::connect(
        "sqlite::memory:",
        std::sync::Arc::new(crate::internal::audit::AuditHmacKey::ephemeral()?),
    )
    .await?;
    query(r#"WITH RECURSIVE seq(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM seq WHERE i<257)
        INSERT INTO order_idempotency_records(idempotency_key,request_hash,created_at,status,payload_json)
        SELECT i,'h',i,'submitted',json_object(
            'account_id','U1234567','broker_order_id',CAST(i%256 AS TEXT),
            'updated_at','2026-03-01T00:00:00Z','execution_correlation',NULL,
            'status',CASE WHEN i=257 THEN 'filled' ELSE 'open' END)
        FROM seq"#).execute(&writer.pool).await?;
    assert_eq!(
        writer.rebuild_live_order_pending_from_idempotency().await?,
        255
    );
    assert!(
        writer
            .pending_live_orders()
            .await?
            .iter()
            .all(|row| row.broker_order_id.as_str() != "1")
    );
    assert_eq!(
        writer.rebuild_live_order_pending_from_idempotency().await?,
        255
    );
    Ok(())
}
