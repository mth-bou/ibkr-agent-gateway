//! Order evidence, writer reservations, replay and atomic completion.

use super::{
    OrderEvidence, OrderIdempotencyOperation, OrderIdempotencyRecoveryContext,
    OrderIdempotencyWorkflow, PendingOrderIdempotencyRecord, SqliteAuditWriter,
    deserialize_audit_payload, live_status_name, map_audit_error, serialize_audit_payload,
};
use crate::internal::approval::ApprovalRecord;
use crate::internal::audit::sha256_hex;
use crate::internal::domain::{AccountId, ErrorCode, GatewayError};
use crate::internal::orders::receipt::simulation_outside_demo;
use crate::internal::orders::{IdempotencyKey, LiveOrderLifecycleRecord};
use sqlx_core::{query::query, row::Row};

impl SqliteAuditWriter {
    /// Unknown, legacy unclassified and foreign keys are indistinguishable.
    pub(crate) async fn order_evidence(
        &self,
        account: &AccountId,
        key: &IdempotencyKey,
    ) -> Result<Option<OrderEvidence>, GatewayError> {
        let payload = sqlx_core::query_scalar::query_scalar::<_, String>(
            "SELECT json_object(
                'workflow', workflow_kind, 'operation', operation, 'writer_state', status,
                'receipt_status', CASE WHEN status = 'submitted' THEN json_extract(payload_json, '$.status') END,
                'simulation', payload_json -> '$.simulation',
                'broker_order_id', json_extract(payload_json, '$.broker_order_id'))
             FROM order_idempotency_records
             WHERE idempotency_key = ?1
               AND workflow_kind IN ('paper', 'live')
               AND operation IN ('submit', 'cancel', 'modify')
               AND status IN ('pending_writer', 'failed_after_writer', 'submitted', 'resolved_not_applied')
               AND CASE WHEN json_valid(payload_json)
                   THEN json_extract(payload_json, '$.account_id') = ?2 ELSE 0 END",
        )
        .bind(key.as_str())
        .bind(account.as_str())
        .fetch_optional(&self.pool)
        .await
        .map_err(|err| map_audit_error(err, "inspect order workflow"))?;
        payload
            .as_deref()
            .map(|value| deserialize_audit_payload(value, "order evidence", "idempotency"))
            .transpose()
    }

    /// Returns a stored idempotent result when the key and request hash match.
    ///
    /// A matching key with a different hash is refused as a conflict.
    pub async fn replay_order_idempotency(
        &self,
        idempotency_key: &IdempotencyKey,
        request_hash: &str,
    ) -> Result<Option<serde_json::Value>, GatewayError> {
        let row = query(
            "SELECT request_hash, status, payload_json FROM order_idempotency_records WHERE idempotency_key = ?1",
        )
        .bind(idempotency_key.as_str())
        .fetch_optional(&self.pool)
        .await
        .map_err(|err| map_audit_error(err, "load order idempotency record"))?;

        let Some(row) = row else {
            return Ok(None);
        };
        let stored_hash = row
            .try_get::<String, _>("request_hash")
            .map_err(|err| map_audit_error(err, "decode idempotency request_hash"))?;
        if stored_hash != request_hash {
            return Err(GatewayError::new(
                ErrorCode::PaperIdempotencyConflict,
                "Idempotency key conflicts with a previous request",
                false,
                Some("Use a new idempotency key for a different request".to_string()),
            ));
        }
        let status = row
            .try_get::<String, _>("status")
            .map_err(|err| map_audit_error(err, "decode idempotency status"))?;
        match status.as_str() {
            "submitted" => {}
            "resolved_not_applied" => return Err(retired_key()),
            "pending_writer" => {
                return Err(GatewayError::new(
                    ErrorCode::PaperIdempotencyConflict,
                    "Idempotency key has a pending broker writer call",
                    true,
                    Some("Run idempotency recovery before retrying this key".to_string()),
                ));
            }
            "failed_after_writer" => {
                return Err(GatewayError::new(
                    ErrorCode::BrokerBackendUnavailable,
                    "Previous broker writer call failed before completion was recorded",
                    true,
                    Some("Inspect the broker-side order state before retrying".to_string()),
                ));
            }
            _ => return Err(unknown_state()),
        }
        let payload_json = row
            .try_get::<String, _>("payload_json")
            .map_err(|err| map_audit_error(err, "decode idempotency payload_json"))?;
        deserialize_audit_payload(&payload_json, "idempotency result", "idempotency").map(Some)
    }

    /// Stores a pending writer call before the broker adapter is invoked.
    pub async fn insert_order_pending(
        &self,
        idempotency_key: &IdempotencyKey,
        request_hash: &str,
    ) -> Result<(), GatewayError> {
        self.insert_order_pending_with_context(idempotency_key, request_hash, None)
            .await
    }

    /// Stores a pending writer call with broker recovery context.
    pub async fn insert_order_pending_with_context(
        &self,
        idempotency_key: &IdempotencyKey,
        request_hash: &str,
        recovery_context: Option<&OrderIdempotencyRecoveryContext>,
    ) -> Result<(), GatewayError> {
        self.insert_order_pending_with_approvals(
            idempotency_key,
            request_hash,
            recovery_context,
            &[],
        )
        .await
    }

    /// Atomically reserves each one-use approval and records the pending writer.
    /// Reservations survive crashes and ambiguous broker failures. They are released
    /// only when validation proves that the writer was never reached.
    pub async fn insert_order_pending_with_approvals(
        &self,
        idempotency_key: &IdempotencyKey,
        request_hash: &str,
        recovery_context: Option<&OrderIdempotencyRecoveryContext>,
        approvals: &[ApprovalRecord],
    ) -> Result<(), GatewayError> {
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        let payload_json = match recovery_context {
            Some(context) => {
                serialize_audit_payload(context, "serialize idempotency recovery context")?
            }
            None => "{}".to_string(),
        };
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|err| map_audit_error(err, "begin approval reservation"))?;
        if query("SELECT 1 FROM gateway_controls WHERE control_name = 'restoration_quarantine'")
            .fetch_optional(&mut *tx)
            .await
            .map_err(|err| map_audit_error(err, "read restoration quarantine"))?
            .is_some()
        {
            return Err(crate::internal::audit::state_backup::quarantine_error());
        }
        for approval in approvals {
            let row = query("SELECT status, expires_at, account_id_hash FROM approval_records WHERE approval_id = ?1")
                .bind(approval.approval_id.as_uuid().to_string()).fetch_optional(&mut *tx).await
                .map_err(|err| map_audit_error(err, "load approval for reservation"))?;
            let Some(row) = row else {
                return Err(approval_reservation_error());
            };
            let status: String = row
                .try_get("status")
                .map_err(|err| map_audit_error(err, "decode approval status"))?;
            let expires_at: i64 = row
                .try_get("expires_at")
                .map_err(|err| map_audit_error(err, "decode approval expiry"))?;
            let account_hash: String = row
                .try_get("account_id_hash")
                .map_err(|err| map_audit_error(err, "decode approval account"))?;
            if status != "approved"
                || expires_at <= now
                || account_hash
                    != self
                        .audit_hmac_key
                        .compute_account_id_hash(approval.account_id.as_str())?
                        .as_str()
            {
                return Err(approval_reservation_error());
            }
            let inserted = query("INSERT OR IGNORE INTO approval_reservations (approval_id, idempotency_key, reserved_at) VALUES (?1, ?2, ?3)")
                .bind(approval.approval_id.as_uuid().to_string()).bind(idempotency_key.as_str()).bind(now)
                .execute(&mut *tx).await.map_err(|err| map_audit_error(err, "reserve one-use approval"))?;
            if inserted.rows_affected() != 1 {
                return Err(approval_reservation_error());
            }
        }
        // An unknown submit/modify owns the exposure budget. Cancellations
        // still need their own idempotency key and all of the live gates.
        if let Some(context) = recovery_context
            && context.workflow == OrderIdempotencyWorkflow::Live
            && context.operation != OrderIdempotencyOperation::Cancel
        {
            let hash = self.compute_account_id_hash(context.account_id.as_str())?;
            let claim = query("INSERT OR IGNORE INTO live_execution_reservations(account_id_hash,idempotency_key) VALUES (?1,?2)")
                .bind(hash.as_str()).bind(idempotency_key.as_str()).execute(&mut *tx).await.map_err(|err|map_audit_error(err,"reserve live account execution"))?;
            if claim.rows_affected() != 1 {
                return Err(GatewayError::new(
                    ErrorCode::LiveLimitRefused,
                    "Account has an unresolved live writer operation",
                    true,
                    Some(
                        "Wait for completion or reconcile the existing broker operation"
                            .to_string(),
                    ),
                ));
            }
        }
        query("INSERT INTO order_idempotency_records (idempotency_key, request_hash, result_hash, created_at, payload_json, status, updated_at, failure_json) VALUES (?1, ?2, NULL, ?3, ?4, ?5, ?6, NULL)")
            .bind(idempotency_key.as_str()).bind(request_hash).bind(now).bind(payload_json).bind("pending_writer").bind(now)
            .execute(&mut *tx).await.map_err(|err| map_audit_error(err, "insert pending order idempotency record"))?;
        if let Some(context) = recovery_context {
            let kind = match context.workflow {
                OrderIdempotencyWorkflow::Paper => "paper",
                OrderIdempotencyWorkflow::Live => "live",
            };
            let operation = match context.operation {
                OrderIdempotencyOperation::Submit => "submit",
                OrderIdempotencyOperation::Modify => "modify",
                OrderIdempotencyOperation::Cancel => "cancel",
            };
            query("UPDATE order_idempotency_records SET workflow_kind = ?1, operation = ?3 WHERE idempotency_key = ?2").bind(kind).bind(idempotency_key.as_str()).bind(operation).execute(&mut *tx).await.map_err(|err|map_audit_error(err,"classify order workflow"))?;
        }
        tx.commit()
            .await
            .map_err(|err| map_audit_error(err, "commit approval reservation"))?;
        Ok(())
    }

    /// Loads the approvals held by a workflow for crash recovery.
    pub async fn reserved_approvals(
        &self,
        key: &IdempotencyKey,
    ) -> Result<Vec<ApprovalRecord>, GatewayError> {
        let rows = query("SELECT r.approval_id, a.payload_json FROM approval_reservations r LEFT JOIN approval_records a ON a.approval_id = r.approval_id WHERE r.idempotency_key = ?1")
            .bind(key.as_str()).fetch_all(&self.pool).await.map_err(|err| map_audit_error(err, "load reserved approvals"))?;
        rows.into_iter()
            .map(|row| {
                let payload: Option<&str> = row
                    .try_get("payload_json")
                    .map_err(|err| map_audit_error(err, "decode reserved approval"))?;
                let record: ApprovalRecord =
                    serde_json::from_str(payload.ok_or_else(approval_reservation_error)?)
                        .map_err(|_| approval_reservation_error())?;
                let expected: &str = row
                    .try_get("approval_id")
                    .map_err(|err| map_audit_error(err, "decode reserved id"))?;
                if record.approval_id.as_uuid().to_string() != expected {
                    return Err(approval_reservation_error());
                }
                Ok(record)
            })
            .collect()
    }

    /// Removes a pre-writer refusal and releases its approvals in one transaction.
    pub async fn delete_order_pending(
        &self,
        idempotency_key: &IdempotencyKey,
        request_hash: &str,
    ) -> Result<(), GatewayError> {
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|err| map_audit_error(err, "begin pre-writer cleanup"))?;
        let deleted = query("DELETE FROM order_idempotency_records WHERE idempotency_key = ?1 AND request_hash = ?2 AND status = ?3")
            .bind(idempotency_key.as_str()).bind(request_hash).bind("pending_writer").execute(&mut *tx).await
            .map_err(|err| map_audit_error(err, "delete pending workflow"))?;
        if deleted.rows_affected() == 1 {
            query("DELETE FROM live_execution_reservations WHERE idempotency_key = ?1")
                .bind(idempotency_key.as_str())
                .execute(&mut *tx)
                .await
                .map_err(|err| map_audit_error(err, "release pre-writer account reservation"))?;
            query("DELETE FROM approval_reservations WHERE idempotency_key = ?1")
                .bind(idempotency_key.as_str())
                .execute(&mut *tx)
                .await
                .map_err(|err| map_audit_error(err, "release pre-writer approvals"))?;
        }
        tx.commit()
            .await
            .map_err(|err| map_audit_error(err, "commit pre-writer cleanup"))?;
        Ok(())
    }

    /// Marks a pending writer call as failed after reaching the writer.
    pub async fn mark_order_failed_after_writer(
        &self,
        idempotency_key: &IdempotencyKey,
        request_hash: &str,
        error: &GatewayError,
    ) -> Result<(), GatewayError> {
        let failure_json = serialize_audit_payload(error, "serialize writer failure")?;
        query(
            "UPDATE order_idempotency_records SET status = ?1, updated_at = ?2, failure_json = ?3 WHERE idempotency_key = ?4 AND request_hash = ?5 AND status = ?6",
        )
        .bind("failed_after_writer")
        .bind(time::OffsetDateTime::now_utc().unix_timestamp())
        .bind(failure_json)
        .bind(idempotency_key.as_str())
        .bind(request_hash)
        .bind("pending_writer")
        .execute(&self.pool)
        .await
        .map_err(|err| map_audit_error(err, "mark order idempotency failed after writer"))?;
        Ok(())
    }

    /// Lists pending calls and ambiguously failed submits for broker recovery.
    /// Failed cancel/modify operations cannot be proven from current order state.
    pub async fn pending_order_idempotency_records(
        &self,
    ) -> Result<Vec<PendingOrderIdempotencyRecord>, GatewayError> {
        let rows = query(
            "SELECT idempotency_key, request_hash, payload_json, created_at, updated_at, status FROM order_idempotency_records WHERE status IN (?1, ?2) ORDER BY created_at ASC",
        )
        .bind("pending_writer")
        .bind("failed_after_writer")
        .fetch_all(&self.pool)
        .await
        .map_err(|err| map_audit_error(err, "list pending order idempotency records"))?;

        let mut records = Vec::new();
        for row in rows {
            let recovery_context = decode_recovery_context(
                &row.try_get::<String, _>("payload_json")
                    .map_err(|err| map_audit_error(err, "decode pending payload_json"))?,
            )?;
            let status = row
                .try_get::<String, _>("status")
                .map_err(|err| map_audit_error(err, "decode pending status"))?;
            if status == "failed_after_writer"
                && !matches!(
                    recovery_context.as_ref().map(|context| context.operation),
                    Some(OrderIdempotencyOperation::Submit)
                )
            {
                continue;
            }
            records.push(PendingOrderIdempotencyRecord {
                idempotency_key: row
                    .try_get::<String, _>("idempotency_key")
                    .map_err(|err| map_audit_error(err, "decode pending idempotency key"))?,
                request_hash: row
                    .try_get::<String, _>("request_hash")
                    .map_err(|err| map_audit_error(err, "decode pending request hash"))?,
                created_at: row
                    .try_get::<i64, _>("created_at")
                    .map_err(|err| map_audit_error(err, "decode pending created_at"))?,
                updated_at: row
                    .try_get::<i64, _>("updated_at")
                    .map_err(|err| map_audit_error(err, "decode pending updated_at"))?,
                recovery_context,
            });
        }
        Ok(records)
    }

    /// Stores a completed order workflow result for idempotent replay.
    pub async fn insert_order_idempotency(
        &self,
        idempotency_key: &IdempotencyKey,
        request_hash: &str,
        payload: &serde_json::Value,
    ) -> Result<(), GatewayError> {
        self.complete_order_idempotency(idempotency_key, request_hash, payload)
            .await
    }

    /// Atomically completes an order result and consumes its one-time approvals.
    pub async fn complete_order_workflow(
        &self,
        idempotency_key: &IdempotencyKey,
        request_hash: &str,
        payload: &serde_json::Value,
        approvals: &[ApprovalRecord],
    ) -> Result<(), GatewayError> {
        self.complete_order_workflow_inner(idempotency_key, request_hash, payload, None, approvals)
            .await
    }

    /// Atomically completes a live order result, updates reconciliation, and consumes approvals.
    pub async fn complete_live_order_workflow(
        &self,
        idempotency_key: &IdempotencyKey,
        request_hash: &str,
        payload: &serde_json::Value,
        lifecycle: &LiveOrderLifecycleRecord,
        approvals: &[ApprovalRecord],
    ) -> Result<(), GatewayError> {
        self.complete_order_workflow_inner(
            idempotency_key,
            request_hash,
            payload,
            (!simulation_outside_demo(payload)).then_some(lifecycle),
            approvals,
        )
        .await
    }

    async fn complete_order_workflow_inner(
        &self,
        idempotency_key: &IdempotencyKey,
        request_hash: &str,
        payload: &serde_json::Value,
        live_lifecycle: Option<&LiveOrderLifecycleRecord>,
        approvals: &[ApprovalRecord],
    ) -> Result<(), GatewayError> {
        let payload_json = serialize_audit_payload(payload, "serialize idempotency payload")?;
        let result_hash = sha256_hex(payload_json.as_bytes());
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|err| map_audit_error(err, "begin order workflow transaction"))?;

        // SQLx queues rollback on Drop. Wait for it before reporting failure so
        // another connection can immediately inspect or recover the reservation.
        let result = Self::persist_order_completion(
            &mut tx,
            idempotency_key,
            request_hash,
            &payload_json,
            &result_hash,
            live_lifecycle,
            approvals,
        )
        .await;

        match result {
            Ok(()) => tx
                .commit()
                .await
                .map_err(|e| map_audit_error(e, "commit order workflow transaction")),
            Err(error) => {
                tx.rollback()
                    .await
                    .map_err(|e| map_audit_error(e, "roll back order workflow transaction"))?;
                Err(error)
            }
        }
    }

    async fn persist_order_completion(
        tx: &mut sqlx_sqlite::SqliteConnection,
        idempotency_key: &IdempotencyKey,
        request_hash: &str,
        payload_json: &str,
        result_hash: &str,
        live_lifecycle: Option<&LiveOrderLifecycleRecord>,
        approvals: &[ApprovalRecord],
    ) -> Result<(), GatewayError> {
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        let row = query(
            "SELECT request_hash, status, payload_json FROM order_idempotency_records WHERE idempotency_key = ?1",
        )
        .bind(idempotency_key.as_str())
        .fetch_optional(&mut *tx)
        .await
        .map_err(|error| map_audit_error(error, "load order idempotency record for completion"))?;
        if let Some(row) = row {
            let state = row
                .try_get::<&str, _>("status")
                .map_err(|e| map_audit_error(e, "decode workflow status"))?;
            if state == "resolved_not_applied" {
                return Err(retired_key());
            }
            let stored_hash: String = row
                .try_get("request_hash")
                .map_err(|error| map_audit_error(error, "decode idempotency request_hash"))?;
            if stored_hash != request_hash {
                return Err(GatewayError::new(
                    ErrorCode::PaperIdempotencyConflict,
                    "Idempotency key conflicts with a previous request",
                    false,
                    Some("Use a new idempotency key for a different request".to_string()),
                ));
            }
            // Recovery may race a delayed response. Never replace a committed receipt
            // or reapply its effects to approvals, counters or the open order backlog.
            match state {
                "pending_writer" | "failed_after_writer" => {}
                "submitted" => {
                    let stored = row
                        .try_get::<&str, _>("payload_json")
                        .map_err(|e| map_audit_error(e, "decode completed receipt"))?;
                    return if stored == payload_json {
                        Ok(())
                    } else {
                        Err(GatewayError::new(
                            ErrorCode::PaperIdempotencyConflict,
                            "Order completion conflicts with the stored receipt",
                            false,
                            Some(
                                "Reconcile against the broker before taking further action".into(),
                            ),
                        ))
                    };
                }
                _ => return Err(unknown_state()),
            }
            query(
                "UPDATE order_idempotency_records
                 SET usage_count = NULL, result_hash = ?1, payload_json = ?2,
                     status = 'submitted', updated_at = ?3, failure_json = NULL
                 WHERE idempotency_key = ?4",
            )
            .bind(result_hash)
            .bind(payload_json)
            .bind(now)
            .bind(idempotency_key.as_str())
            .execute(&mut *tx)
            .await
            .map_err(|error| map_audit_error(error, "complete order idempotency record"))?;
        } else {
            query(
                "INSERT INTO order_idempotency_records
                 (idempotency_key, request_hash, result_hash, created_at, payload_json,
                  status, updated_at, failure_json)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'submitted', ?4, NULL)",
            )
            .bind(idempotency_key.as_str())
            .bind(request_hash)
            .bind(result_hash)
            .bind(now)
            .bind(payload_json)
            .execute(&mut *tx)
            .await
            .map_err(|error| map_audit_error(error, "insert completed order idempotency record"))?;
        }

        if let Some(lifecycle) = live_lifecycle {
            query(
                "UPDATE order_idempotency_records SET workflow_kind = 'live'
                 WHERE idempotency_key = ?1",
            )
            .bind(idempotency_key.as_str())
            .execute(&mut *tx)
            .await
            .map_err(|err| map_audit_error(err, "classify completed live workflow"))?;
            let live_result = if lifecycle.status.is_terminal() {
                query("DELETE FROM live_orders_pending WHERE account_id = ?1 AND broker_order_id = ?2")
                    .bind(lifecycle.account_id.as_str())
                    .bind(lifecycle.broker_order_id.as_str())
                    .execute(&mut *tx)
                    .await
            } else {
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
                .execute(&mut *tx)
                .await
            };
            live_result.map_err(|error| map_audit_error(error, "update pending live order"))?;
        }

        // A missing leg, a duplicate or an approval from another writer must roll
        // back the entire completion. Keep the approved metadata from storage.
        let reserved = sqlx_core::query_scalar::query_scalar::<_, i64>(
            "SELECT count(*) FROM approval_reservations WHERE idempotency_key = ?1",
        )
        .bind(idempotency_key.as_str())
        .fetch_one(&mut *tx)
        .await
        .map_err(|err| map_audit_error(err, "count reserved approvals"))?;
        if usize::try_from(reserved).ok() != Some(approvals.len()) {
            return Err(approval_reservation_error());
        }
        for approval in approvals {
            let result = query(
                "UPDATE approval_records
                 SET status = 'consumed', payload_json = json_set(payload_json, '$.status', 'consumed')
                 WHERE approval_id = ?1 AND status = 'approved' AND preview_id = ?2
                   AND EXISTS (SELECT 1 FROM approval_reservations
                               WHERE approval_id = ?1 AND idempotency_key = ?3)",
            )
            .bind(approval.approval_id.as_uuid().to_string())
            .bind(approval.preview_id.as_uuid().to_string())
            .bind(idempotency_key.as_str())
            .execute(&mut *tx)
            .await
            .map_err(|error| map_audit_error(error, "mark approval consumed"))?;
            if result.rows_affected() != 1 {
                return Err(approval_reservation_error());
            }
        }

        query("DELETE FROM live_execution_reservations WHERE idempotency_key = ?1")
            .bind(idempotency_key.as_str())
            .execute(&mut *tx)
            .await
            .map_err(|err| map_audit_error(err, "release completed account reservation"))?;

        Ok(())
    }

    /// Completes a pending or fresh order idempotency record.
    pub async fn complete_order_idempotency(
        &self,
        idempotency_key: &IdempotencyKey,
        request_hash: &str,
        payload: &serde_json::Value,
    ) -> Result<(), GatewayError> {
        self.complete_order_workflow(idempotency_key, request_hash, payload, &[])
            .await
    }
}

fn decode_recovery_context(
    payload_json: &str,
) -> Result<Option<OrderIdempotencyRecoveryContext>, GatewayError> {
    if payload_json.trim().is_empty() || payload_json.trim() == "{}" {
        return Ok(None);
    }
    deserialize_audit_payload(payload_json, "idempotency recovery context", "idempotency").map(Some)
}

fn unknown_state() -> GatewayError {
    GatewayError::new(
        ErrorCode::AuditWriteFailed,
        "Unknown order idempotency status",
        true,
        Some("Inspect local idempotency storage".to_string()),
    )
}

fn retired_key() -> GatewayError {
    GatewayError::new(
        ErrorCode::PaperIdempotencyConflict,
        "This operation was retired by an operator and cannot be replayed",
        false,
        None,
    )
}

fn approval_reservation_error() -> GatewayError {
    GatewayError::new(
        ErrorCode::ApprovalConsumed,
        "Approval is expired, consumed, or reserved by another workflow",
        false,
        Some("Use a fresh approval or reconcile its existing workflow".to_string()),
    )
}
