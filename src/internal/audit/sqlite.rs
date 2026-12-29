//! SQLite append-only audit persistence.

use super::account_hash::AuditHmacKey;
use super::query::{AuditChainVerifyReport, AuditTail, AuditTailRecord, AuditTailRequest};
use super::redaction::{hmac_sha256_hex, scrub_audit_metadata, sha256_hex};
use super::{
    event::AuditEvent,
    export::{AuditExport, export_audit_tail_jsonl},
};
use crate::internal::approval::{ApprovalRecord, ApprovalStatus};
use crate::internal::domain::{
    AccountId, AccountMode, BracketOrderPreview, BrokerOrderId, CurrencyCode, ErrorCode,
    GatewayError, Money, OrderPreview, OrderPreviewId, ValidatedOrder, ValidatedOrderGroup,
};
use crate::internal::orders::receipt::simulation_outside_demo;
use crate::internal::orders::{IdempotencyKey, LiveOrderLifecycleRecord, LiveOrderLifecycleStatus};
use serde::{Deserialize, Serialize};
use sqlx_core::{Error as SqlxError, query::query, row::Row};
use sqlx_sqlite::{
    SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions, SqliteSynchronous,
};
use std::mem;
use std::sync::Arc;
use tracing::{error, warn};

/// SQLite-backed audit writer.
///
/// Each appended event is bound to its predecessor via a chained HMAC-SHA256
/// computed under the audit HMAC key:
///
/// ```text
/// chain_hash = HMAC(key, prev_chain_hash || ":" || event_id || ":" || sha256(payload_json))
/// ```
///
/// Deleting or reordering rows in SQLite breaks the chain on the next
/// [`tail`](Self::tail) verification call (see [`tail_verified`](Self::tail_verified)).
#[derive(Clone)]
pub struct SqliteAuditWriter {
    pub(super) pool: SqlitePool,
    pub(super) audit_hmac_key: Arc<AuditHmacKey>,
}

/// Persisted order preview bound to the validated order it authorized.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct OrderPreviewRecord {
    /// Legacy records without an environment remain readable for inspection and replay.
    #[serde(default)]
    pub account_mode: Option<AccountMode>,
    /// Non-executable preview returned to the operator.
    pub preview: OrderPreview,
    /// Validated order candidate that must match approval at submit time.
    pub validated_order: ValidatedOrder,
}

impl OrderPreviewRecord {
    /// Require a known, matching preview environment before reusing this candidate.
    pub fn require_mode(&self, expected: AccountMode) -> Result<(), GatewayError> {
        if expected == AccountMode::Unknown || self.account_mode != Some(expected) {
            return Err(GatewayError::new(
                ErrorCode::ApprovalPreviewMismatch,
                "Preview account mode is missing or differs from the requested operation",
                false,
                Some("Create a fresh preview for the intended account and environment".into()),
            ));
        }
        Ok(())
    }
}

/// Persisted bracket preview bound to its three validated legs.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct OrderGroupRecord {
    /// Non-executable bracket preview returned to the operator.
    pub preview: BracketOrderPreview,
    /// Validated group candidate that must match approvals at submit time.
    pub validated_group: ValidatedOrderGroup,
}

/// Pending order idempotency record that may require broker-side recovery.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PendingOrderIdempotencyRecord {
    /// Idempotency key.
    pub idempotency_key: String,
    /// Canonical request hash.
    pub request_hash: String,
    /// Creation timestamp.
    pub created_at: i64,
    /// Last update timestamp.
    pub updated_at: i64,
    /// Broker recovery context persisted before the writer call.
    pub recovery_context: Option<OrderIdempotencyRecoveryContext>,
}

/// Pending live order that still needs broker lifecycle reconciliation.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PendingLiveOrderRecord {
    /// Account id used for broker status polling.
    pub account_id: AccountId,
    /// Broker order id returned by the live writer.
    pub broker_order_id: BrokerOrderId,
    /// Last lifecycle status recorded by the gateway.
    pub last_status: LiveOrderLifecycleStatus,
    /// First time the order was added to the reconciliation backlog.
    pub created_at: i64,
    /// Last time the reconciler polled broker status for this order.
    pub last_polled_at: i64,
}

/// Server-side live submit counters derived from durable audit workflow state.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct LiveRateCounts {
    /// Submitted live orders inside the configured frequency window.
    pub submitted_in_window: u32,
    /// Submitted live orders in the current local session history.
    pub submitted_in_session: u32,
    /// Submitted live notional in the requested currency.
    pub session_notional: Option<Money>,
}

/// Order workflow family for idempotency recovery payloads.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderIdempotencyWorkflow {
    /// Paper order workflow.
    Paper,
    /// Live order workflow.
    Live,
}

/// Writer operation recorded before the broker boundary.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderIdempotencyOperation {
    /// Submit operation; IBKR lookup uses the idempotency key as `cOID`.
    Submit,
    /// Cancel operation; lookup uses the known broker order id when present.
    Cancel,
    /// Modify operation; lookup uses the known broker order id.
    Modify,
}

/// Context needed to recover a pending order writer call after a crash.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct OrderIdempotencyRecoveryContext {
    /// Paper or live workflow.
    pub workflow: OrderIdempotencyWorkflow,
    /// Submit, cancel, or modify operation.
    pub operation: OrderIdempotencyOperation,
    /// Account id used for broker-side lookup.
    pub account_id: AccountId,
    /// Broker order id for cancel or modify recovery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub broker_order_id: Option<BrokerOrderId>,
}

/// Safe projection for a single operation. Request and failure payloads stay private.
#[derive(Deserialize, Serialize)]
pub(crate) struct OrderEvidence {
    pub workflow: OrderIdempotencyWorkflow,
    pub operation: OrderIdempotencyOperation,
    pub writer_state: String,
    pub receipt_status: Option<LiveOrderLifecycleStatus>,
    pub simulation: Option<bool>,
    #[serde(skip_serializing)]
    pub broker_order_id: Option<BrokerOrderId>,
}

impl SqliteAuditWriter {
    #[cfg(test)]
    pub(crate) fn test_pool(&self) -> &SqlitePool {
        &self.pool
    }

    pub(super) fn snapshot_reader(pool: SqlitePool, audit_hmac_key: Arc<AuditHmacKey>) -> Self {
        Self {
            pool,
            audit_hmac_key,
        }
    }
    /// Derives the audit-safe account identity without exposing key material.
    pub fn compute_account_id_hash(
        &self,
        account_id: &str,
    ) -> Result<crate::internal::domain::AccountIdHash, GatewayError> {
        self.audit_hmac_key.compute_account_id_hash(account_id)
    }

    /// Reads the durable operator gate. Missing state always means closed.
    pub async fn live_kill_switch(
        &self,
    ) -> Result<crate::internal::orders::KillSwitch, GatewayError> {
        let row = query(
            "SELECT payload_json FROM gateway_controls WHERE control_name = 'live_kill_switch'",
        )
        .fetch_optional(&self.pool)
        .await
        .map_err(|err| map_audit_error(err, "read live kill switch"))?;
        match row {
            None => Ok(crate::internal::orders::KillSwitch::closed(
                crate::internal::domain::LocalUserId::from_static("gateway"),
                "not enabled by an operator",
            )),
            Some(row) => {
                let payload: String = row
                    .try_get("payload_json")
                    .map_err(|err| map_audit_error(err, "decode live kill switch"))?;
                serde_json::from_str(&payload).map_err(|_| {
                    GatewayError::new(
                        ErrorCode::AuditWriteFailed,
                        "Invalid durable live kill switch",
                        false,
                        None,
                    )
                })
            }
        }
    }

    /// Updates the operator gate shared by every process using this database.
    pub async fn set_live_kill_switch(
        &self,
        value: &crate::internal::orders::KillSwitch,
    ) -> Result<(), GatewayError> {
        if value.is_open() {
            self.ensure_workflow_writes_allowed().await?;
        }
        let payload = serialize_audit_payload(value, "serialize live kill switch")?;
        query("INSERT INTO gateway_controls (control_name, payload_json) VALUES ('live_kill_switch', ?1) ON CONFLICT(control_name) DO UPDATE SET payload_json = excluded.payload_json")
            .bind(payload).execute(&self.pool).await.map_err(|err| map_audit_error(err, "set live kill switch"))?;
        Ok(())
    }

    /// Opens a SQLite audit writer and ensures the schema exists.
    ///
    /// Every pooled connection uses WAL and FULL commit synchronization for
    /// durable approval, idempotency and control state. In-memory databases
    /// remain nonpersistent. Filesystem and hardware durability are external.
    pub async fn connect(
        database_url: &str,
        audit_hmac_key: Arc<AuditHmacKey>,
    ) -> Result<Self, GatewayError> {
        let options = database_url
            .parse::<SqliteConnectOptions>()
            .map_err(|err| map_audit_error(err, "parse audit SQLite options"))?
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Full);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .map_err(|err| map_audit_error(err, "open audit sqlite pool"))?;

        let mut schema = pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|e| map_audit_error(e, "begin schema upgrade"))?;
        query(include_str!("migrations/0001_audit_events.sql"))
            .execute(&mut *schema)
            .await
            .map_err(|err| map_audit_error(err, "apply audit schema migration"))?;
        query(include_str!("migrations/0002_paper_orders.sql"))
            .execute(&mut *schema)
            .await
            .map_err(|err| map_audit_error(err, "apply order workflow schema migration"))?;
        query(include_str!(
            "migrations/0003_live_orders_reconciliation.sql"
        ))
        .execute(&mut *schema)
        .await
        .map_err(|err| map_audit_error(err, "apply live reconciliation schema migration"))?;
        query(include_str!("migrations/0004_order_groups.sql"))
            .execute(&mut *schema)
            .await
            .map_err(|err| map_audit_error(err, "apply order group schema migration"))?;
        query(include_str!("migrations/0005_approval_reservations.sql"))
            .execute(&mut *schema)
            .await
            .map_err(|err| map_audit_error(err, "apply approval reservation migration"))?;
        query(include_str!("migrations/0006_gateway_controls.sql"))
            .execute(&mut *schema)
            .await
            .map_err(|err| map_audit_error(err, "apply runtime control migration"))?;
        query(include_str!(
            "migrations/0007_live_execution_reservations.sql"
        ))
        .execute(&mut *schema)
        .await
        .map_err(|err| map_audit_error(err, "apply live execution reservation migration"))?;
        query(include_str!("migrations/0008_broker_order_tickets.sql"))
            .execute(&mut *schema)
            .await
            .map_err(|err| map_audit_error(err, "apply broker ticket migration"))?;
        ensure_order_idempotency_columns(&mut schema).await?;
        // Older versions also locked the account for a pending cancellation.
        // Leave the per-request record intact to prevent a duplicate DELETE.
        query(
            "DELETE FROM live_execution_reservations AS r WHERE EXISTS (
            SELECT 1 FROM order_idempotency_records AS i
            WHERE i.idempotency_key = r.idempotency_key
              AND i.workflow_kind = 'live' AND i.operation = 'cancel')",
        )
        .execute(&mut *schema)
        .await
        .map_err(|e| map_audit_error(e, "release legacy account-wide cancel reservations"))?;
        schema
            .commit()
            .await
            .map_err(|e| map_audit_error(e, "commit schema upgrade"))?;

        load_last_chain_hash(&pool).await?;

        Ok(Self {
            pool,
            audit_hmac_key,
        })
    }

    /// Appends one audit event.
    ///
    /// Sensitive keys in `event.metadata` are replaced with `"[REDACTED]"`
    /// before the row is written, and a `RedactionRecord` is appended to the
    /// event's redaction trail. The persisted row also carries a `chain_hash`
    /// that binds it to the previous row so deletions or reorderings become
    /// detectable on tail verification.
    pub async fn append(&self, event: &AuditEvent) -> Result<(), GatewayError> {
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|err| map_audit_error(err, "begin audit append transaction"))?;
        self.append_in(&mut tx, event).await?;
        tx.commit()
            .await
            .map_err(|e| map_audit_error(e, "commit audit append transaction"))
    }

    async fn append_in(
        &self,
        connection: &mut sqlx_sqlite::SqliteConnection,
        event: &AuditEvent,
    ) -> Result<(), GatewayError> {
        let event = scrub_event_for_persistence(event);
        let event = &event;
        let payload = serde_json::to_string(event).map_err(|err| {
            error!(
                target: "audit",
                category = ?err.classify(),
                event_id = %event.event_id.as_uuid(),
                "failed to serialize audit event"
            );
            GatewayError::new(
                ErrorCode::AuditWriteFailed,
                "Failed to serialize audit event",
                true,
                Some("Inspect audit serialization".to_string()),
            )
        })?;

        let current_chain_hash = load_last_chain_hash(&mut *connection).await?;
        let chain_hash = compute_chain_hash(
            &self.audit_hmac_key,
            &current_chain_hash,
            event.event_id.as_uuid().to_string().as_str(),
            &payload,
        )?;
        query("INSERT INTO audit_events (event_id, event_type, timestamp, payload_json, chain_hash) VALUES (?1, ?2, ?3, ?4, ?5)")
            .bind(event.event_id.as_uuid().to_string())
            .bind(event.event_type.as_str())
            .bind(event.timestamp.unix_timestamp())
            .bind(payload).bind(&chain_hash)
            .execute(&mut *connection).await
            .map_err(|err| map_audit_error(err, "insert audit event"))?;
        Ok(())
    }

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

    /// Returns recent audit events, newest first.
    pub async fn tail(&self, request: AuditTailRequest) -> Result<AuditTail, GatewayError> {
        let rows = query(
            "SELECT sequence_id, payload_json FROM audit_events ORDER BY sequence_id DESC LIMIT ?1",
        )
        .bind(i64::from(request.normalized_limit()))
        .fetch_all(&self.pool)
        .await
        .map_err(|err| map_audit_error(err, "tail audit events"))?;

        let mut events = Vec::with_capacity(rows.len());
        for row in rows {
            let sequence_id = row
                .try_get::<i64, _>("sequence_id")
                .map_err(|err| map_audit_error(err, "decode audit sequence_id"))?;
            let payload_json = row
                .try_get::<String, _>("payload_json")
                .map_err(|err| map_audit_error(err, "decode audit payload_json"))?;
            let event = serde_json::from_str::<AuditEvent>(&payload_json).map_err(|err| {
                error!(
                    target: "audit",
                    category = ?err.classify(),
                    line = err.line(),
                    column = err.column(),
                    sequence_id,
                    "failed to deserialize audit event"
                );
                GatewayError::new(
                    ErrorCode::AuditWriteFailed,
                    "Failed to deserialize audit event",
                    true,
                    Some("Inspect local audit storage".to_string()),
                )
            })?;
            events.push(AuditTailRecord { sequence_id, event });
        }

        Ok(AuditTail { events })
    }

    /// Returns recent audit events and verifies the chain hash of every row
    /// matches the recomputed HMAC. Returns an error on the first break.
    pub async fn tail_verified(
        &self,
        request: AuditTailRequest,
    ) -> Result<AuditTail, GatewayError> {
        let limit = request.normalized_limit() as usize;
        let mut recent = std::collections::VecDeque::with_capacity(limit);
        let report = self
            .scan_chain(|sequence_id, payload| {
                if recent.len() == limit {
                    recent.pop_front();
                }
                recent.push_back((sequence_id, payload));
            })
            .await?;
        if !report.chain_valid {
            return Err(GatewayError::new(
                ErrorCode::AuditWriteFailed,
                "Audit chain hash mismatch detected",
                false,
                Some("Investigate the audit storage for tampering".to_string()),
            ));
        }
        let mut events = Vec::with_capacity(recent.len());
        for (sequence_id, payload) in recent.into_iter().rev() {
            let event = serde_json::from_str(&payload).map_err(|_| {
                GatewayError::new(
                    ErrorCode::AuditWriteFailed,
                    "Failed to deserialize audit event",
                    false,
                    None,
                )
            })?;
            events.push(AuditTailRecord { sequence_id, event });
        }
        Ok(AuditTail { events })
    }

    /// Verifies the entire audit HMAC chain without returning event payloads.
    pub async fn verify_chain(&self) -> Result<AuditChainVerifyReport, GatewayError> {
        self.scan_chain(|_, _| {}).await
    }

    async fn scan_chain(
        &self,
        mut visit: impl FnMut(i64, String),
    ) -> Result<AuditChainVerifyReport, GatewayError> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|err| map_audit_error(err, "begin audit verification"))?;
        let mut after: Option<i64> = None;
        let mut prev = String::new();
        let mut events_scanned = 0usize;
        loop {
            // A fixed read snapshot and bounded keyset batches avoid loading the
            // entire retained audit history into memory.
            let rows = query(verification_page_sql(after))
                .bind(after)
                .fetch_all(&mut *tx)
                .await
                .map_err(|err| map_audit_error(err, "read audit verification batch"))?;
            if rows.is_empty() {
                break;
            }
            for row in rows {
                events_scanned += 1;
                let sequence_id = row
                    .try_get::<i64, _>("sequence_id")
                    .map_err(|err| map_audit_error(err, "decode audit sequence_id"))?;
                let event_id = row
                    .try_get::<String, _>("event_id")
                    .map_err(|err| map_audit_error(err, "decode audit event_id"))?;
                let payload_json = row
                    .try_get::<String, _>("payload_json")
                    .map_err(|err| map_audit_error(err, "decode audit payload_json"))?;
                let stored_chain_hash = row
                    .try_get::<String, _>("chain_hash")
                    .map_err(|err| map_audit_error(err, "decode audit chain_hash"))?;
                let expected =
                    compute_chain_hash(&self.audit_hmac_key, &prev, &event_id, &payload_json)?;
                if expected != stored_chain_hash {
                    warn!(
                        target: "audit",
                        sequence_id,
                        "audit chain hash mismatch detected during verification"
                    );
                    return Ok(AuditChainVerifyReport {
                        events_scanned,
                        chain_valid: false,
                        first_break_at_sequence: Some(sequence_id),
                        first_break_event_id: Some(event_id),
                    });
                }
                visit(sequence_id, payload_json);
                prev = stored_chain_hash;
                after = Some(sequence_id);
            }
        }

        Ok(AuditChainVerifyReport {
            events_scanned,
            chain_valid: true,
            first_break_at_sequence: None,
            first_break_event_id: None,
        })
    }

    /// Exports recent audit events as redacted JSONL.
    pub async fn export_jsonl(
        &self,
        request: AuditTailRequest,
    ) -> Result<AuditExport, GatewayError> {
        let limit = request.normalized_limit();
        let tail = self.tail(request).await?;
        export_audit_tail_jsonl(&tail, limit)
    }

    /// Persists one approval record for later paper/live submit validation.
    pub async fn append_approval(&self, approval: &ApprovalRecord) -> Result<(), GatewayError> {
        let payload = serialize_audit_payload(approval, "serialize approval record")?;
        let account_id_hash = self
            .audit_hmac_key
            .compute_account_id_hash(approval.account_id.as_str())?;
        query(
            "INSERT INTO approval_records (approval_id, preview_id, account_id_hash, status, approved_by, approved_at, expires_at, payload_json) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )
        .bind(approval.approval_id.as_uuid().to_string())
        .bind(approval.preview_id.as_uuid().to_string())
        .bind(account_id_hash.as_str())
        .bind(approval_status_name(approval.status))
        .bind(approval.approved_by.as_str())
        .bind(approval.approved_at.map(|timestamp| timestamp.unix_timestamp()))
        .bind(approval.expires_at.unix_timestamp())
        .bind(payload)
        .execute(&self.pool)
        .await
        .map_err(|err| map_audit_error(err, "insert approval record"))?;
        Ok(())
    }

    /// Persists a paper preview. Use an explicit mode for live candidates.
    pub async fn append_order_preview(
        &self,
        preview: &OrderPreview,
        validated_order: &ValidatedOrder,
    ) -> Result<(), GatewayError> {
        self.append_order_preview_for_mode(preview, validated_order, AccountMode::Paper)
            .await
    }

    /// Binds the preview to the account mode used during risk evaluation.
    pub async fn append_order_preview_for_mode(
        &self,
        preview: &OrderPreview,
        validated_order: &ValidatedOrder,
        account_mode: AccountMode,
    ) -> Result<(), GatewayError> {
        if account_mode == AccountMode::Unknown {
            return Err(GatewayError::new(
                ErrorCode::OrderValidationFailed,
                "An explicit account mode is required to persist a preview",
                false,
                None,
            ));
        }
        if preview.preview_id != validated_order.preview_id
            || preview.validated_order_id != validated_order.validated_order_id
        {
            return Err(GatewayError::new(
                ErrorCode::OrderValidationFailed,
                "Order preview and validated order identifiers do not match",
                false,
                Some("Create a fresh preview before approval".to_string()),
            ));
        }

        let record = OrderPreviewRecord {
            account_mode: Some(account_mode),
            preview: preview.clone(),
            validated_order: validated_order.clone(),
        };
        let payload = serialize_audit_payload(&record, "serialize order preview record")?;
        let account_id_hash = self
            .audit_hmac_key
            .compute_account_id_hash(validated_order.account_id.as_str())?;
        query(
            "INSERT INTO order_preview_records (preview_id, validated_order_id, account_id_hash, expires_at, payload_json) VALUES (?1, ?2, ?3, ?4, ?5)",
        )
        .bind(preview.preview_id.as_uuid().to_string())
        .bind(preview.validated_order_id.as_uuid().to_string())
        .bind(account_id_hash.as_str())
        .bind(preview.expires_at.unix_timestamp())
        .bind(payload)
        .execute(&self.pool)
        .await
        .map_err(|err| map_audit_error(err, "insert order preview record"))?;
        Ok(())
    }

    /// Persists a created bracket preview for later approval binding.
    pub async fn append_order_group(
        &self,
        preview: &BracketOrderPreview,
        validated_group: &ValidatedOrderGroup,
    ) -> Result<(), GatewayError> {
        if preview.group_id != validated_group.group_id
            || preview.parent.preview_id != validated_group.parent.preview_id
            || preview.take_profit.preview_id != validated_group.take_profit.preview_id
            || preview.stop_loss.preview_id != validated_group.stop_loss.preview_id
        {
            return Err(GatewayError::new(
                ErrorCode::OrderValidationFailed,
                "Bracket preview and validated group identifiers do not match",
                false,
                Some("Create a fresh bracket preview before approval".to_string()),
            ));
        }

        let record = OrderGroupRecord {
            preview: preview.clone(),
            validated_group: validated_group.clone(),
        };
        let payload = serialize_audit_payload(&record, "serialize order group record")?;
        let account_id_hash = self
            .audit_hmac_key
            .compute_account_id_hash(validated_group.account_id.as_str())?;
        query(
            "INSERT OR REPLACE INTO order_groups (group_id, account_id, payload_json, created_at) VALUES (?1, ?2, ?3, ?4)",
        )
        .bind(preview.group_id.as_uuid().to_string())
        .bind(account_id_hash.as_str())
        .bind(payload)
        .bind(time::OffsetDateTime::now_utc().unix_timestamp())
        .execute(&self.pool)
        .await
        .map_err(|err| map_audit_error(err, "insert order group record"))?;
        Ok(())
    }

    /// Loads a bracket group by the exact set of leg preview ids.
    pub async fn load_order_group_for_previews(
        &self,
        parent_preview_id: &OrderPreviewId,
        take_profit_preview_id: &OrderPreviewId,
        stop_loss_preview_id: &OrderPreviewId,
    ) -> Result<Option<OrderGroupRecord>, GatewayError> {
        let rows = query("SELECT payload_json FROM order_groups ORDER BY created_at DESC")
            .fetch_all(&self.pool)
            .await
            .map_err(|err| map_audit_error(err, "load order group records"))?;

        for row in rows {
            let payload_json = row
                .try_get::<String, _>("payload_json")
                .map_err(|err| map_audit_error(err, "decode order group payload_json"))?;
            let record: OrderGroupRecord =
                deserialize_audit_payload(&payload_json, "order group record", "bracket preview")?;
            if &record.preview.parent.preview_id == parent_preview_id
                && &record.preview.take_profit.preview_id == take_profit_preview_id
                && &record.preview.stop_loss.preview_id == stop_loss_preview_id
            {
                return Ok(Some(record));
            }
        }
        Ok(None)
    }

    /// Loads a persisted order preview by id.
    pub async fn load_order_preview(
        &self,
        preview_id: &OrderPreviewId,
    ) -> Result<Option<OrderPreviewRecord>, GatewayError> {
        let row = query("SELECT payload_json FROM order_preview_records WHERE preview_id = ?1")
            .bind(preview_id.as_uuid().to_string())
            .fetch_optional(&self.pool)
            .await
            .map_err(|err| map_audit_error(err, "load order preview record"))?;

        let Some(row) = row else {
            return Ok(None);
        };
        let payload_json = row
            .try_get::<String, _>("payload_json")
            .map_err(|err| map_audit_error(err, "decode order preview payload_json"))?;
        deserialize_audit_payload(&payload_json, "order preview record", "preview").map(Some)
    }

    /// Loads an approval record by id.
    pub async fn load_approval(
        &self,
        approval_id: &crate::internal::approval::ApprovalId,
    ) -> Result<Option<ApprovalRecord>, GatewayError> {
        let row = query("SELECT payload_json FROM approval_records WHERE approval_id = ?1")
            .bind(approval_id.as_uuid().to_string())
            .fetch_optional(&self.pool)
            .await
            .map_err(|err| map_audit_error(err, "load approval record"))?;

        let Some(row) = row else {
            return Ok(None);
        };
        let payload_json = row
            .try_get::<String, _>("payload_json")
            .map_err(|err| map_audit_error(err, "decode approval payload_json"))?;
        deserialize_audit_payload(&payload_json, "approval record", "approval").map(Some)
    }

    /// Marks an approval as consumed after a successful submit.
    pub async fn mark_approval_consumed(
        &self,
        approval: &ApprovalRecord,
    ) -> Result<(), GatewayError> {
        let mut consumed = approval.clone();
        consumed.status = ApprovalStatus::Consumed;
        let payload = serialize_audit_payload(&consumed, "serialize consumed approval record")?;
        query("UPDATE approval_records SET status = ?1, payload_json = ?2 WHERE approval_id = ?3")
            .bind(approval_status_name(consumed.status))
            .bind(payload)
            .bind(consumed.approval_id.as_uuid().to_string())
            .execute(&self.pool)
            .await
            .map_err(|err| map_audit_error(err, "mark approval consumed"))?;
        Ok(())
    }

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
            _ => {
                return Err(GatewayError::new(
                    ErrorCode::AuditWriteFailed,
                    "Unknown order idempotency status",
                    true,
                    Some("Inspect local idempotency storage".to_string()),
                ));
            }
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
            return Err(super::state_backup::quarantine_error());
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
        let rows = query("SELECT a.payload_json FROM approval_records a JOIN approval_reservations r ON a.approval_id = r.approval_id WHERE r.idempotency_key = ?1")
            .bind(key.as_str()).fetch_all(&self.pool).await.map_err(|err| map_audit_error(err, "load reserved approvals"))?;
        rows.into_iter()
            .map(|row| {
                let payload: String = row
                    .try_get("payload_json")
                    .map_err(|err| map_audit_error(err, "decode reserved approval"))?;
                serde_json::from_str(&payload).map_err(|_| approval_reservation_error())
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
        let approval_payloads = approvals
            .iter()
            .map(|approval| {
                let mut consumed = approval.clone();
                consumed.status = ApprovalStatus::Consumed;
                let payload =
                    serialize_audit_payload(&consumed, "serialize consumed approval record")?;
                Ok((
                    approval_status_name(consumed.status).to_string(),
                    payload,
                    consumed.approval_id.as_uuid().to_string(),
                ))
            })
            .collect::<Result<Vec<_>, GatewayError>>()?;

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
            approval_payloads,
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
        approval_payloads: Vec<(String, String, String)>,
    ) -> Result<(), GatewayError> {
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        let row =
            query("SELECT request_hash FROM order_idempotency_records WHERE idempotency_key = ?1")
                .bind(idempotency_key.as_str())
                .fetch_optional(&mut *tx)
                .await
                .map_err(|error| {
                    map_audit_error(error, "load order idempotency record for completion")
                })?;
        if let Some(row) = row {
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

        for (status, payload, approval_id) in approval_payloads {
            query(
                "UPDATE approval_records SET status = ?1, payload_json = ?2 WHERE approval_id = ?3",
            )
            .bind(status)
            .bind(payload)
            .bind(approval_id)
            .execute(&mut *tx)
            .await
            .map_err(|error| map_audit_error(error, "mark approval consumed"))?;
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
        let payload_json = serialize_audit_payload(payload, "serialize idempotency payload")?;
        let result_hash = sha256_hex(payload_json.as_bytes());
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        let row =
            query("SELECT request_hash FROM order_idempotency_records WHERE idempotency_key = ?1")
                .bind(idempotency_key.as_str())
                .fetch_optional(&self.pool)
                .await
                .map_err(|err| {
                    map_audit_error(err, "load order idempotency record for completion")
                })?;
        if let Some(row) = row {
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
            query(
                "UPDATE order_idempotency_records SET usage_count=NULL, result_hash = ?1, payload_json = ?2, status = ?3, updated_at = ?4, failure_json = NULL WHERE idempotency_key = ?5",
            )
            .bind(result_hash)
            .bind(payload_json)
            .bind("submitted")
            .bind(now)
            .bind(idempotency_key.as_str())
            .execute(&self.pool)
            .await
            .map_err(|err| map_audit_error(err, "complete order idempotency record"))?;
        } else {
            query(
                "INSERT INTO order_idempotency_records (idempotency_key, request_hash, result_hash, created_at, payload_json, status, updated_at, failure_json) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL)",
            )
            .bind(idempotency_key.as_str())
            .bind(request_hash)
            .bind(result_hash)
            .bind(now)
            .bind(payload_json)
            .bind("submitted")
            .bind(now)
            .execute(&self.pool)
            .await
            .map_err(|err| map_audit_error(err, "insert completed order idempotency record"))?;
        }
        Ok(())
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

fn decode_recovery_context(
    payload_json: &str,
) -> Result<Option<OrderIdempotencyRecoveryContext>, GatewayError> {
    if payload_json.trim().is_empty() || payload_json.trim() == "{}" {
        return Ok(None);
    }
    deserialize_audit_payload(payload_json, "idempotency recovery context", "idempotency").map(Some)
}

/// Reads the most recent `chain_hash` from `audit_events`, returning empty when
/// the table is empty. Used to seed the writer at construction so chained
/// appends survive process restarts on existing databases.
async fn load_last_chain_hash<'e>(
    executor: impl sqlx_core::executor::Executor<'e, Database = sqlx_sqlite::Sqlite>,
) -> Result<String, GatewayError> {
    let row = query("SELECT chain_hash FROM audit_events ORDER BY sequence_id DESC LIMIT 1")
        .fetch_optional(executor)
        .await
        .map_err(|err| map_audit_error(err, "load last chain_hash"))?;

    let Some(row) = row else {
        return Ok(String::new());
    };
    row.try_get::<String, _>("chain_hash")
        .map_err(|err| map_audit_error(err, "decode last chain_hash"))
}

async fn ensure_order_idempotency_columns(
    tx: &mut sqlx_sqlite::SqliteConnection,
) -> Result<(), GatewayError> {
    // Column discovery and ALTER TABLE share the schema writer lock.
    let columns = query("PRAGMA table_info(order_idempotency_records)")
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| map_audit_error(e, "inspect receipt columns"))?
        .into_iter()
        .map(|row| row.try_get::<String, _>("name"))
        .collect::<Result<std::collections::BTreeSet<_>, _>>()
        .map_err(|e| map_audit_error(e, "decode receipt columns"))?;
    for (name, ddl) in [
        (
            "status",
            "ALTER TABLE order_idempotency_records ADD COLUMN status TEXT NOT NULL DEFAULT 'submitted'",
        ),
        (
            "updated_at",
            "ALTER TABLE order_idempotency_records ADD COLUMN updated_at INTEGER",
        ),
        (
            "failure_json",
            "ALTER TABLE order_idempotency_records ADD COLUMN failure_json TEXT",
        ),
        (
            "tracking_indexed",
            "ALTER TABLE order_idempotency_records ADD COLUMN tracking_indexed INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "usage_count",
            "ALTER TABLE order_idempotency_records ADD COLUMN usage_count INTEGER",
        ),
        (
            "usage_account",
            "ALTER TABLE order_idempotency_records ADD COLUMN usage_account TEXT",
        ),
        (
            "usage_amount",
            "ALTER TABLE order_idempotency_records ADD COLUMN usage_amount TEXT",
        ),
        (
            "usage_currency",
            "ALTER TABLE order_idempotency_records ADD COLUMN usage_currency TEXT",
        ),
        (
            "operation",
            "ALTER TABLE order_idempotency_records ADD COLUMN operation TEXT",
        ),
        (
            "workflow_kind",
            "ALTER TABLE order_idempotency_records ADD COLUMN workflow_kind TEXT",
        ),
    ] {
        if !columns.contains(name) {
            query(ddl)
                .execute(&mut *tx)
                .await
                .map_err(|err| map_audit_error(err, "add order idempotency column"))?;
        }
    }

    for statement in [
        "CREATE INDEX IF NOT EXISTS unindexed_usage ON order_idempotency_records(usage_count) WHERE status='submitted' AND usage_count IS NULL",
        "CREATE INDEX IF NOT EXISTS live_usage ON order_idempotency_records(usage_account,created_at,usage_count,usage_currency,usage_amount) WHERE status='submitted' AND usage_count>0",
        "CREATE INDEX IF NOT EXISTS legacy_tracking ON order_idempotency_records(created_at,updated_at) WHERE status='submitted' AND workflow_kind IS NULL AND tracking_indexed=0",
        "CREATE INDEX IF NOT EXISTS unresolved_receipts ON order_idempotency_records(status,created_at)",
        "CREATE INDEX IF NOT EXISTS missing_receipt_timestamp ON order_idempotency_records(updated_at) WHERE updated_at IS NULL",
    ] {
        query(statement)
            .execute(&mut *tx)
            .await
            .map_err(|e| map_audit_error(e, "index order receipts"))?;
    }
    query("UPDATE order_idempotency_records SET updated_at = created_at WHERE updated_at IS NULL")
        .execute(&mut *tx)
        .await
        .map_err(|err| map_audit_error(err, "backfill order idempotency updated_at"))?;
    Ok(())
}

/// Computes `HMAC(key, prev_chain_hash || ":" || event_id || ":" || sha256(payload_json))`.
fn compute_chain_hash(
    key: &AuditHmacKey,
    prev_chain_hash: &str,
    event_id: &str,
    payload_json: &str,
) -> Result<String, GatewayError> {
    let payload_digest = sha256_hex(payload_json.as_bytes());
    let material = format!("{prev_chain_hash}:{event_id}:{payload_digest}");
    hmac_sha256_hex(key.as_bytes(), material.as_bytes()).map_err(|err| {
        error!(
            target: "audit",
            error = %err,
            "failed to compute audit chain hash"
        );
        GatewayError::new(
            ErrorCode::AuditWriteFailed,
            "Failed to compute audit chain hash",
            true,
            Some("Retry the audit write".to_string()),
        )
    })
}

/// Returns a clone of `event` with sensitive metadata keys redacted in place
/// and matching redaction records appended. Allocations occur only when at
/// least one key needs to be scrubbed.
fn scrub_event_for_persistence(event: &AuditEvent) -> AuditEvent {
    let mut cloned = event.clone();
    let original = mem::take(&mut cloned.metadata);
    let (scrubbed, mut new_redactions) = scrub_audit_metadata(original);
    cloned.metadata = scrubbed;
    cloned.redactions.append(&mut new_redactions);
    cloned
}

fn verification_page_sql(after: Option<i64>) -> &'static str {
    if after.is_some() {
        "SELECT sequence_id, event_id, payload_json, chain_hash FROM audit_events WHERE sequence_id > ?1 ORDER BY sequence_id ASC LIMIT 256"
    } else {
        "SELECT sequence_id, event_id, payload_json, chain_hash FROM audit_events WHERE ?1 IS NULL ORDER BY sequence_id ASC LIMIT 256"
    }
}

fn serialize_audit_payload<T: serde::Serialize>(
    value: &T,
    operation: &'static str,
) -> Result<String, GatewayError> {
    serde_json::to_string(value).map_err(|err| {
        error!(
            target: "audit",
            operation,
            category = ?err.classify(),
            "failed to serialize audit-side payload"
        );
        GatewayError::new(
            ErrorCode::AuditWriteFailed,
            "Failed to serialize audit-side payload",
            true,
            Some("Inspect local audit serialization".to_string()),
        )
    })
}

fn deserialize_audit_payload<T: serde::de::DeserializeOwned>(
    payload: &str,
    record: &'static str,
    storage: &'static str,
) -> Result<T, GatewayError> {
    serde_json::from_str(payload).map_err(|err| {
        // Serde error messages may quote the offending input verbatim.
        error!(
            target: "audit",
            record,
            category = ?err.classify(),
            line = err.line(),
            column = err.column(),
            "failed to deserialize audit-side payload"
        );
        GatewayError::new(
            ErrorCode::AuditWriteFailed,
            format!("Failed to deserialize {record}"),
            true,
            Some(format!("Inspect local {storage} storage")),
        )
    })
}

const fn approval_status_name(status: ApprovalStatus) -> &'static str {
    match status {
        ApprovalStatus::Pending => "pending",
        ApprovalStatus::Approved => "approved",
        ApprovalStatus::Consumed => "consumed",
        ApprovalStatus::Expired => "expired",
        ApprovalStatus::Revoked => "revoked",
    }
}

const fn live_status_name(status: LiveOrderLifecycleStatus) -> &'static str {
    match status {
        LiveOrderLifecycleStatus::Submitted => "submitted",
        LiveOrderLifecycleStatus::Open => "open",
        LiveOrderLifecycleStatus::PendingCancel => "pending_cancel",
        LiveOrderLifecycleStatus::Filled => "filled",
        LiveOrderLifecycleStatus::Cancelled => "cancelled",
        LiveOrderLifecycleStatus::Refused => "refused",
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

pub(super) fn map_audit_error(error: SqlxError, operation: &'static str) -> GatewayError {
    // Keep SQLite diagnostics (e.g. FULL, BUSY, constraint codes) without
    // emitting driver messages that can contain file paths or data.
    let sqlite_code = error
        .as_database_error()
        .and_then(|db| db.code())
        .and_then(|code| code.parse::<i32>().ok());
    let category = match error {
        SqlxError::Database(_) => "database",
        SqlxError::Io(_) => "io",
        SqlxError::Configuration(_) => "configuration",
        SqlxError::PoolTimedOut => "pool timeout",
        SqlxError::PoolClosed => "pool closed",
        SqlxError::Decode(_) | SqlxError::ColumnDecode { .. } => "decode",
        _ => "driver",
    };
    error!(
        target: "audit",
        operation,
        category,
        sqlite_code,
        "audit storage operation failed"
    );
    GatewayError::new(
        ErrorCode::AuditWriteFailed,
        "Audit storage operation failed",
        true,
        Some("Check local audit SQLite storage".to_string()),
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

#[cfg(test)]
mod serialization_failure_tests {
    use super::serialize_audit_payload;
    use crate::internal::domain::ErrorCode;
    struct BrokenSerializer;
    impl serde::Serialize for BrokenSerializer {
        fn serialize<S: serde::Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
            Err(serde::ser::Error::custom("intentional serialization fault"))
        }
    }
    #[test]
    fn failed_serialization_returns_an_audit_error_without_a_partial_payload() {
        let result = serialize_audit_payload(&BrokenSerializer, "test failed receipt");
        assert!(
            matches!(result, Err(error) if error.code == ErrorCode::AuditWriteFailed && error.retryable)
        );
    }
}

#[cfg(test)]
mod durability_tests {
    #[test]
    fn bundled_sqlite_includes_wal_page_size_fix() {
        const { assert!(libsqlite3_sys::SQLITE_VERSION_NUMBER >= 3_054_000) };
    }

    #[tokio::test]
    async fn retained_audit_pages_use_an_index_range_instead_of_repeated_full_scans()
    -> Result<(), Box<dyn std::error::Error>> {
        use sqlx_core::row::Row;
        let writer = super::SqliteAuditWriter::connect(
            "sqlite::memory:",
            std::sync::Arc::new(super::AuditHmacKey::ephemeral()?),
        )
        .await?;
        let rows = sqlx_core::query::query(sqlx_core::sql_str::AssertSqlSafe(format!(
            "EXPLAIN QUERY PLAN {}",
            super::verification_page_sql(Some(100))
        )))
        .bind(100_i64)
        .fetch_all(&writer.pool)
        .await?;
        assert!(rows.iter().any(|row| {
            row.try_get::<String, _>("detail")
                .is_ok_and(|plan| plan.contains("SEARCH"))
        }));
        Ok(())
    }

    #[tokio::test]
    async fn unavailable_storage_refuses_writes_without_partial_workflow_records()
    -> Result<(), Box<dyn std::error::Error>> {
        let writer = super::SqliteAuditWriter::connect(
            "sqlite::memory:",
            std::sync::Arc::new(super::AuditHmacKey::ephemeral()?),
        )
        .await?;
        sqlx_core::query::query("PRAGMA query_only = ON")
            .execute(&writer.pool)
            .await?;
        let key = crate::internal::orders::IdempotencyKey::new("failed-storage")?;
        assert!(writer.insert_order_pending(&key, "request").await.is_err());
        let event = crate::internal::mcp::build_mcp_tool_event(
            "ibkr_health",
            "ibkr:health:read",
            super::super::AuditResultStatus::Completed,
        );
        assert!(writer.append(&event).await.is_err());
        sqlx_core::query::query("PRAGMA query_only = OFF")
            .execute(&writer.pool)
            .await?;
        assert!(writer.pending_order_idempotency_records().await?.is_empty());
        assert_eq!(writer.verify_chain().await?.events_scanned, 0);
        writer.insert_order_pending(&key, "request").await?;
        Ok(())
    }

    #[tokio::test]
    async fn workflow_connections_require_full_commit_durability()
    -> Result<(), Box<dyn std::error::Error>> {
        use sqlx_core::row::Row;
        let writer = super::SqliteAuditWriter::connect(
            "sqlite::memory:",
            std::sync::Arc::new(super::AuditHmacKey::ephemeral()?),
        )
        .await?;
        let row = sqlx_core::query::query("PRAGMA synchronous")
            .fetch_one(&writer.pool)
            .await?;
        assert_eq!(row.try_get::<i64, _>(0)?, 2);
        Ok(())
    }
}
