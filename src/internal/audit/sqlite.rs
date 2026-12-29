//! SQLite append-only audit persistence.

mod approvals;
mod recent;
mod resolution;
mod schema;
mod tracking;
mod workflows;

use super::account_hash::AuditHmacKey;
use super::query::{AuditChainVerifyReport, AuditTail, AuditTailRecord, AuditTailRequest};
use super::redaction::{hmac_sha256_hex, scrub_audit_metadata, sha256_hex};
use super::{
    event::AuditEvent,
    export::{AuditExport, export_audit_tail_jsonl},
};
use crate::internal::approval::ApprovalStatus;
use crate::internal::domain::{
    AccountId, AccountMode, BracketOrderPreview, BrokerOrderId, CurrencyCode, ErrorCode,
    GatewayError, Money, OrderPreview, ValidatedOrder, ValidatedOrderGroup,
};
use crate::internal::orders::LiveOrderLifecycleStatus;
use serde::{Deserialize, Serialize};
use sqlx_core::{Error as SqlxError, query::query, row::Row};
use sqlx_sqlite::SqlitePool;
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
/// [`Self::tail_verified`] checks the retained chain. [`Self::tail`] only reads rows.
#[derive(Clone)]
pub struct SqliteAuditWriter {
    pub(super) pool: SqlitePool,
    pub(super) audit_hmac_key: Arc<AuditHmacKey>,
}

/// Persisted order preview bound to the validated order it authorized.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct OrderPreviewRecord<Estimate = Option<Money>> {
    /// Legacy records without an environment remain readable for inspection and replay.
    #[serde(default)]
    pub account_mode: Option<AccountMode>,
    /// Non-executable preview returned to the operator.
    pub preview: OrderPreview<Estimate>,
    /// Resolved trading currency, including for orders with no local cost estimate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract_currency: Option<CurrencyCode>,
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
    /// Opaque version used only for compare-and-swap on a local database row.
    #[serde(skip)]
    pub(crate) revision: Vec<u8>,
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
        .audit_context("read live kill switch")?;
        match row {
            None => Ok(crate::internal::orders::KillSwitch::closed(
                crate::internal::domain::LocalUserId::from_static("gateway"),
                "not enabled by an operator",
            )),
            Some(row) => {
                let payload: String = row
                    .try_get("payload_json")
                    .audit_context("decode live kill switch")?;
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
            .bind(payload).execute(&self.pool).await.audit_context("set live kill switch")?;
        Ok(())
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
            .audit_context("begin audit append transaction")?;
        self.append_in(&mut tx, event).await?;
        tx.commit()
            .await
            .audit_context("commit audit append transaction")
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
            .audit_context("insert audit event")?;
        Ok(())
    }

    /// Returns recent audit events, newest first.
    pub async fn tail(&self, request: AuditTailRequest) -> Result<AuditTail, GatewayError> {
        let rows = query(
            "SELECT sequence_id, payload_json FROM audit_events ORDER BY sequence_id DESC LIMIT ?1",
        )
        .bind(i64::from(request.normalized_limit()))
        .fetch_all(&self.pool)
        .await
        .audit_context("tail audit events")?;

        let mut events = Vec::with_capacity(rows.len());
        for row in rows {
            let sequence_id = row
                .try_get::<i64, _>("sequence_id")
                .audit_context("decode audit sequence_id")?;
            let payload_json = row
                .try_get::<String, _>("payload_json")
                .audit_context("decode audit payload_json")?;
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
        visit: impl FnMut(i64, String),
    ) -> Result<AuditChainVerifyReport, GatewayError> {
        let mut tx = self
            .pool
            .begin()
            .await
            .audit_context("begin audit verification")?;
        self.scan_chain_in(&mut tx, visit).await
    }

    async fn scan_chain_in(
        &self,
        tx: &mut sqlx_sqlite::SqliteConnection,
        mut visit: impl FnMut(i64, String),
    ) -> Result<AuditChainVerifyReport, GatewayError> {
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
                .audit_context("read audit verification batch")?;
            if rows.is_empty() {
                break;
            }
            for row in rows {
                events_scanned += 1;
                let sequence_id = row
                    .try_get::<i64, _>("sequence_id")
                    .audit_context("decode audit sequence_id")?;
                let event_id = row
                    .try_get::<String, _>("event_id")
                    .audit_context("decode audit event_id")?;
                let payload_json = row
                    .try_get::<String, _>("payload_json")
                    .audit_context("decode audit payload_json")?;
                let stored_chain_hash = row
                    .try_get::<String, _>("chain_hash")
                    .audit_context("decode audit chain_hash")?;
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
        .audit_context("load last chain_hash")?;

    let Some(row) = row else {
        return Ok(String::new());
    };
    row.try_get::<String, _>("chain_hash")
        .audit_context("decode last chain_hash")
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

/// Keep the operation name at the SQL call site and the redaction policy here.
pub(super) trait AuditContext<T> {
    fn audit_context(self, operation: &'static str) -> Result<T, GatewayError>;
}

impl<T> AuditContext<T> for Result<T, SqlxError> {
    fn audit_context(self, operation: &'static str) -> Result<T, GatewayError> {
        self.map_err(|error| map_audit_error(error, operation))
    }
}

fn map_audit_error(error: SqlxError, operation: &'static str) -> GatewayError {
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
