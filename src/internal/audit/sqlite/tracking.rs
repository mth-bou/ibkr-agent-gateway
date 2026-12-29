//! Live reconciliation backlog and account counters.

use super::{
    LiveRateCounts, PendingLiveOrderRecord, SqliteAuditWriter, live_status_name, map_audit_error,
};
use crate::internal::audit::AuditEvent;
use crate::internal::domain::{AccountId, BrokerOrderId, CurrencyCode, ErrorCode, GatewayError};
use crate::internal::orders::receipt::simulation_outside_demo;
use crate::internal::orders::{LiveOrderLifecycleRecord, LiveOrderLifecycleStatus};
use sqlx_core::{query::query, row::Row};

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
            .map_err(|e| map_audit_error(e, "begin reconciliation"))?;
        let statement = if status.is_terminal() {
            query(
                "DELETE FROM live_orders_pending WHERE account_id=?1 AND broker_order_id=?2 AND last_status=?3 AND last_polled_at=?4",
            )
        } else {
            query(
                "UPDATE live_orders_pending SET last_status=?5,last_polled_at=unixepoch() WHERE account_id=?1 AND broker_order_id=?2 AND last_status=?3 AND last_polled_at=?4",
            )
        };
        let mut statement = statement
            .bind(pending.account_id.as_str())
            .bind(pending.broker_order_id.as_str())
            .bind(live_status_name(pending.last_status))
            .bind(pending.last_polled_at);
        if !status.is_terminal() {
            statement = statement.bind(live_status_name(status));
        }
        let result = statement
            .execute(&mut *tx)
            .await
            .map_err(|e| map_audit_error(e, "apply reconciliation"))?;
        if result.rows_affected() != 1 {
            return Ok(false);
        }
        if let Some(event) = event {
            self.append_in(&mut tx, event).await?;
        }
        tx.commit()
            .await
            .map_err(|e| map_audit_error(e, "commit reconciliation"))?;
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
        query(
            "INSERT INTO live_orders_pending (account_id, broker_order_id, last_status, created_at, last_polled_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(account_id, broker_order_id) DO UPDATE SET
                last_status = excluded.last_status,
                last_polled_at = excluded.last_polled_at",
        )
        .bind(lifecycle.account_id.as_str())
        .bind(lifecycle.broker_order_id.as_str())
        .bind(live_status_name(lifecycle.status))
        .bind(now)
        .bind(now)
        .execute(&self.pool)
        .await
        .map_err(|err| map_audit_error(err, "upsert pending live order"))?;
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
            .map_err(|err| map_audit_error(err, "remove pending live order"))?;
        Ok(())
    }

    /// Lists live orders that are still non-terminal and should be polled.
    pub async fn pending_live_orders(&self) -> Result<Vec<PendingLiveOrderRecord>, GatewayError> {
        let rows = query(
            "SELECT account_id, broker_order_id, last_status, created_at, last_polled_at
             FROM live_orders_pending
             ORDER BY last_polled_at ASC, created_at ASC",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|err| map_audit_error(err, "list pending live orders"))?;

        rows.into_iter()
            .map(|row| {
                let account_id = row
                    .try_get::<String, _>("account_id")
                    .map_err(|err| map_audit_error(err, "decode live order account_id"))?;
                let broker_order_id = row
                    .try_get::<String, _>("broker_order_id")
                    .map_err(|err| map_audit_error(err, "decode live order broker_order_id"))?;
                let last_status = row
                    .try_get::<String, _>("last_status")
                    .map_err(|err| map_audit_error(err, "decode live order last_status"))?;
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
                    last_status: parse_live_status(&last_status)?,
                    created_at: row
                        .try_get::<i64, _>("created_at")
                        .map_err(|err| map_audit_error(err, "decode live order created_at"))?,
                    last_polled_at: row
                        .try_get::<i64, _>("last_polled_at")
                        .map_err(|err| map_audit_error(err, "decode live order last_polled_at"))?,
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
                .map_err(|e| map_audit_error(e, "begin backlog migration"))?;
            let first_upgrade = query(
                "INSERT OR IGNORE INTO gateway_controls(control_name,payload_json)
                VALUES ('typed_backlog_v1','true')",
            )
            .execute(&mut *tx)
            .await
            .map_err(|e| map_audit_error(e, "record backlog upgrade"))?;
            if first_upgrade.rows_affected() == 1 {
                // Older rebuilds treated paper receipts as live. Preserve mixed and
                // unclassified evidence, and never modify the original receipts.
                query("DELETE FROM live_orders_pending WHERE (account_id,broker_order_id) IN (
                    SELECT json_extract(payload_json,'$.account_id'), json_extract(payload_json,'$.broker_order_id')
                    FROM order_idempotency_records WHERE status='submitted' AND json_valid(payload_json)
                    GROUP BY 1,2 HAVING MIN(workflow_kind IS 'paper')=1
                )").execute(&mut *tx).await.map_err(|e|map_audit_error(e,"retire paper-only tracking entries"))?;
            }
            let rows = query(
                "SELECT rowid, payload_json, created_at FROM order_idempotency_records
                WHERE status='submitted' AND workflow_kind IS NULL AND tracking_indexed=0
                ORDER BY created_at, updated_at, rowid LIMIT 256",
            )
            .fetch_all(&mut *tx)
            .await
            .map_err(|e| map_audit_error(e, "read legacy receipts"))?;
            for row in &rows {
                let payload: &str = row
                    .try_get("payload_json")
                    .map_err(|e| map_audit_error(e, "decode legacy receipt"))?;
                let rowid: i64 = row
                    .try_get("rowid")
                    .map_err(|e| map_audit_error(e, "decode legacy row"))?;
                let created: i64 = row
                    .try_get("created_at")
                    .map_err(|e| map_audit_error(e, "decode legacy time"))?;
                if let Ok(value) = serde_json::from_str::<serde_json::Value>(payload)
                    && !simulation_outside_demo(&value)
                    && value.get("execution_correlation").is_some()
                    && let Ok(order) = serde_json::from_value::<LiveOrderLifecycleRecord>(value)
                {
                    if order.status.is_terminal() {
                        query("DELETE FROM live_orders_pending WHERE account_id=?1 AND broker_order_id=?2 AND last_polled_at<=?3")
                        .bind(order.account_id.as_str()).bind(order.broker_order_id.as_str()).bind(created)
                        .execute(&mut *tx).await.map_err(|e|map_audit_error(e,"retire legacy order"))?;
                    } else {
                        query("INSERT INTO live_orders_pending(account_id,broker_order_id,last_status,created_at,last_polled_at)
                          VALUES(?1,?2,?3,?4,?4) ON CONFLICT(account_id,broker_order_id) DO UPDATE SET last_status=excluded.last_status,last_polled_at=excluded.last_polled_at WHERE last_polled_at<=excluded.last_polled_at")
                        .bind(order.account_id.as_str()).bind(order.broker_order_id.as_str()).bind(live_status_name(order.status)).bind(created)
                        .execute(&mut *tx).await.map_err(|e|map_audit_error(e,"track legacy order"))?;
                    }
                }
                query("UPDATE order_idempotency_records SET tracking_indexed=1 WHERE rowid=?1")
                    .bind(rowid)
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| map_audit_error(e, "mark migrated order"))?;
            }
            tx.commit()
                .await
                .map_err(|e| map_audit_error(e, "commit backlog migration"))?;
            if rows.len() < 256 {
                break;
            }
        }
        let count: i64 =
            sqlx_core::query_scalar::query_scalar("SELECT COUNT(*) FROM live_orders_pending")
                .fetch_one(&self.pool)
                .await
                .map_err(|e| map_audit_error(e, "count pending orders"))?;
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
