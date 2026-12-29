//! Crash recovery for order idempotency write-ahead records.

use super::lifecycle::{
    LiveOrderLifecycleRecord, LiveOrderLifecycleStatus, PaperOrderLifecycleRecord,
    PaperOrderLifecycleStatus,
};
use crate::internal::approval::{ApprovalPurpose, ApprovalRecord};
use crate::internal::audit::{
    OrderIdempotencyOperation, OrderIdempotencyRecoveryContext, OrderIdempotencyWorkflow,
    SqliteAuditWriter,
};
use crate::internal::backend::IbkrBackend;
use crate::internal::domain::{
    AccountMode, ErrorCode, GatewayError, Money, ReadOnlyOrderRecord, ReadOnlyOrderStatus,
};
use crate::internal::orders::IdempotencyKey;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use tracing::warn;

/// Summary returned after scanning pending writer records.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct OrderIdempotencyRecoveryReport {
    /// Pending records inspected.
    pub scanned: usize,
    /// Records completed from broker-side order state.
    pub completed: usize,
    /// Records authoritatively cleared as absent (currently always zero).
    /// A missing order in a bounded broker view is not authoritative absence.
    pub cleared_missing: usize,
    /// Records retained because broker evidence cannot prove the write outcome.
    pub unresolved: usize,
}

/// Recovers pending or ambiguously failed submits by exact account and `cOID`.
///
/// Missing rows, unavailable capabilities, and broker failures keep ownership
/// reserved. Cancel/modify records remain unresolved: the current order state
/// alone does not prove that a particular operation was accepted.
pub async fn recover_pending_order_idempotency(
    audit_writer: &SqliteAuditWriter,
    backend: &dyn IbkrBackend,
) -> Result<OrderIdempotencyRecoveryReport, GatewayError> {
    if audit_writer.workflow_writes_blocked().await? {
        return Ok(Default::default());
    }
    let pending = audit_writer.pending_order_idempotency_records().await?;
    let mut report = OrderIdempotencyRecoveryReport {
        scanned: pending.len(),
        ..OrderIdempotencyRecoveryReport::default()
    };

    let mut lookup = super::snapshot::OrderLookup::new(backend, true);
    for record in pending {
        let Some(context) = record.recovery_context else {
            report.unresolved += 1;
            continue;
        };
        if context.operation != OrderIdempotencyOperation::Submit {
            report.unresolved += 1;
            continue;
        }
        let idempotency_key = match IdempotencyKey::new(record.idempotency_key.clone()) {
            Ok(idempotency_key) => idempotency_key,
            Err(_) => {
                report.unresolved += 1;
                continue;
            }
        };
        let order = match lookup
            .find(&context.account_id, idempotency_key.as_str())
            .await
        {
            Ok(order) => order,
            Err(error) => {
                warn!(
                    target: "orders.recovery",
                    error_code = ?error.code,
                    "order idempotency recovery left pending record unresolved"
                );
                report.unresolved += 1;
                continue;
            }
        };
        if order.account_id != context.account_id
            || order.client_order_id.as_deref() != Some(idempotency_key.as_str())
        {
            report.unresolved += 1;
            continue;
        }
        let approvals = audit_writer.reserved_approvals(&idempotency_key).await?;
        let notional = if context.workflow == OrderIdempotencyWorkflow::Live {
            approved_notional(audit_writer, &approvals, &order).await?
        } else {
            None
        };
        let (payload, live_lifecycle) = recovered_payload(&context, order, notional)?;
        if let Some(lifecycle) = live_lifecycle {
            audit_writer
                .complete_live_order_workflow(
                    &idempotency_key,
                    &record.request_hash,
                    &payload,
                    &lifecycle,
                    &approvals,
                )
                .await?;
        } else {
            audit_writer
                .complete_order_workflow(
                    &idempotency_key,
                    &record.request_hash,
                    &payload,
                    &approvals,
                )
                .await?;
        }
        report.completed += 1;
    }

    Ok(report)
}

// Use the original approved exposure, even if the preview has since expired.
// A legacy receipt or contradictory broker evidence cannot establish a value.
async fn approved_notional(
    audit: &SqliteAuditWriter,
    approvals: &[ApprovalRecord],
    order: &ReadOnlyOrderRecord,
) -> Result<Option<Money>, GatewayError> {
    let [approval] = approvals else {
        return Ok(None);
    };
    if approval.purpose != ApprovalPurpose::LiveSubmit || approval.account_id != order.account_id {
        return Ok(None);
    }
    let Some(record) = audit.load_order_preview(&approval.preview_id).await? else {
        return Ok(None);
    };
    let candidate = &record.validated_order;
    if record.account_mode != Some(AccountMode::Live)
        || candidate.account_id != order.account_id
        || candidate.preview_id != approval.preview_id
        || order
            .contract_id
            .as_ref()
            .is_some_and(|id| id != &candidate.contract_id)
        || order.side.is_some_and(|side| side != candidate.side)
        || order
            .quantity
            .as_ref()
            .is_some_and(|q| q != &candidate.quantity)
        || order
            .limit_price
            .as_ref()
            .is_some_and(|p| Some(p) != candidate.limit_price.as_ref())
        || order
            .currency
            .as_ref()
            .is_some_and(|c| Some(c) != candidate.limit_price.as_ref().map(|p| &p.currency))
    {
        return Ok(None);
    }
    Ok(LiveOrderLifecycleStatus::from_read_only_order_status(order.status).notional(candidate))
}

fn recovered_payload(
    context: &OrderIdempotencyRecoveryContext,
    order: ReadOnlyOrderRecord,
    notional: Option<Money>,
) -> Result<(serde_json::Value, Option<LiveOrderLifecycleRecord>), GatewayError> {
    let updated_at = order.updated_at.unwrap_or_else(OffsetDateTime::now_utc);
    match context.workflow {
        OrderIdempotencyWorkflow::Paper => {
            let status = paper_status(order.status);
            serde_json::to_value(PaperOrderLifecycleRecord {
                account_id: order.account_id,
                broker_order_id: order.broker_order_id,
                status,
                updated_at,
            })
            .map(|payload| (payload, None))
        }
        OrderIdempotencyWorkflow::Live => {
            let status = LiveOrderLifecycleStatus::from_read_only_order_status(order.status);
            let lifecycle = LiveOrderLifecycleRecord {
                account_id: order.account_id,
                broker_order_id: order.broker_order_id,
                status,
                notional,
                execution_correlation: None,
                updated_at,
            };
            serde_json::to_value(&lifecycle).map(|payload| (payload, Some(lifecycle)))
        }
    }
    .map_err(|_| {
        GatewayError::new(
            ErrorCode::AuditWriteFailed,
            "Unable to serialize recovered order lifecycle",
            true,
            Some("Inspect pending idempotency recovery".to_string()),
        )
    })
}

const fn paper_status(status: ReadOnlyOrderStatus) -> PaperOrderLifecycleStatus {
    match status {
        ReadOnlyOrderStatus::Open => PaperOrderLifecycleStatus::Open,
        ReadOnlyOrderStatus::Filled => PaperOrderLifecycleStatus::Filled,
        ReadOnlyOrderStatus::Cancelled => PaperOrderLifecycleStatus::Cancelled,
        ReadOnlyOrderStatus::Unknown => PaperOrderLifecycleStatus::Submitted,
    }
}

#[cfg(test)]
mod tests {
    use super::recover_pending_order_idempotency;
    use crate::internal::audit::{
        AuditHmacKey, OrderIdempotencyOperation, OrderIdempotencyRecoveryContext,
        OrderIdempotencyWorkflow, SqliteAuditWriter,
    };
    use crate::internal::backend::{BackendResult, IbkrBackend};
    use crate::internal::domain::{
        AccountCapabilityProfile, AccountId, BrokerAccount, BrokerOrderId, BrokerSessionStatus,
        ContractCandidate, ContractId, ErrorCode, GatewayError, HistoricalBar,
        HistoricalBarsRequest, MarketSnapshot, OrdersHistory, OrdersHistoryRequest, PnlRealtime,
        PnlSnapshot, ReadOnlyOrderRecord, ReadOnlyOrderStatus,
    };
    use crate::internal::orders::IdempotencyKey;
    use async_trait::async_trait;
    use std::sync::Arc;

    #[tokio::test]
    async fn recovery_completes_submit_pending_from_client_order_id()
    -> Result<(), Box<dyn std::error::Error>> {
        let writer =
            SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?))
                .await?;
        let idempotency_key = IdempotencyKey::new("coid-recovery-key")?;
        let request_hash = "submit-request-hash";
        let context = OrderIdempotencyRecoveryContext {
            workflow: OrderIdempotencyWorkflow::Live,
            operation: OrderIdempotencyOperation::Submit,
            account_id: AccountId::from_static("U1234567"),
            broker_order_id: None,
        };
        writer
            .insert_order_pending_with_context(&idempotency_key, request_hash, Some(&context))
            .await?;

        let backend = RecoveryBackend::found(
            "coid-recovery-key",
            ReadOnlyOrderRecord {
                account_id: AccountId::from_static("U1234567"),
                broker_order_id: BrokerOrderId::from_static("broker-123"),
                client_order_id: Some("coid-recovery-key".to_string()),
                status: ReadOnlyOrderStatus::Open,
                side: None,
                quantity: None,
                filled_quantity: None,
                contract_id: None,
                limit_price: None,
                currency: None,
                created_at: None,
                updated_at: None,
            },
        );

        let report = recover_pending_order_idempotency(&writer, &backend).await?;
        assert_eq!(report.scanned, 1);
        assert_eq!(report.completed, 1);
        assert!(writer.pending_order_idempotency_records().await?.is_empty());
        let replayed = writer
            .replay_order_idempotency(&idempotency_key, request_hash)
            .await?
            .ok_or("recovered idempotency record must replay")?;
        assert_eq!(replayed["broker_order_id"], "broker-123");
        assert_eq!(replayed["status"], "open");
        let backlog = writer.pending_live_orders().await?;
        assert_eq!(backlog.len(), 1);
        assert_eq!(backlog[0].broker_order_id.as_str(), "broker-123");
        Ok(())
    }

    #[tokio::test]
    async fn recovery_retains_pending_when_broker_lookup_cannot_prove_absence()
    -> Result<(), Box<dyn std::error::Error>> {
        let writer =
            SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?))
                .await?;
        let idempotency_key = IdempotencyKey::new("missing-coid-key")?;
        let request_hash = "missing-request-hash";
        let context = OrderIdempotencyRecoveryContext {
            workflow: OrderIdempotencyWorkflow::Paper,
            operation: OrderIdempotencyOperation::Submit,
            account_id: AccountId::from_static("DU1234567"),
            broker_order_id: None,
        };
        writer
            .insert_order_pending_with_context(&idempotency_key, request_hash, Some(&context))
            .await?;

        let report =
            recover_pending_order_idempotency(&writer, &RecoveryBackend::missing()).await?;
        assert_eq!(report.scanned, 1);
        assert_eq!(report.cleared_missing, 0);
        assert_eq!(report.unresolved, 1);
        assert_eq!(writer.pending_order_idempotency_records().await?.len(), 1);
        assert!(
            writer
                .replay_order_idempotency(&idempotency_key, request_hash)
                .await
                .is_err()
        );
        Ok(())
    }

    fn broker_order(
        account: &str,
        coid: &str,
        status: ReadOnlyOrderStatus,
    ) -> Result<ReadOnlyOrderRecord, Box<dyn std::error::Error>> {
        Ok(ReadOnlyOrderRecord {
            account_id: AccountId::new(account).ok_or("test account")?,
            broker_order_id: BrokerOrderId::from_static("broker-recovered"),
            client_order_id: Some(coid.to_string()),
            status,
            side: None,
            quantity: None,
            filled_quantity: None,
            contract_id: None,
            limit_price: None,
            currency: None,
            created_at: None,
            updated_at: None,
        })
    }

    #[tokio::test]
    async fn submit_recovery_holds_approval_through_ambiguity_then_consumes_it_atomically()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::internal::approval::{ApprovalService, ApprovalStatus};
        use crate::internal::domain::{LocalUserId, OrderPreviewId};
        for failed_after_writer in [false, true] {
            let writer =
                SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?))
                    .await?;
            let key = IdempotencyKey::new("approval-recovery-owner")?;
            let context = OrderIdempotencyRecoveryContext {
                workflow: OrderIdempotencyWorkflow::Live,
                operation: OrderIdempotencyOperation::Submit,
                account_id: AccountId::from_static("U1234567"),
                broker_order_id: None,
            };
            let approval = ApprovalService::default().create_approval(
                OrderPreviewId::new(),
                context.account_id.clone(),
                LocalUserId::from_static("operator"),
                300,
            );
            writer.append_approval(&approval).await?;
            writer
                .insert_order_pending_with_approvals(
                    &key,
                    "hash",
                    Some(&context),
                    std::slice::from_ref(&approval),
                )
                .await?;
            if failed_after_writer {
                writer
                    .mark_order_failed_after_writer(
                        &key,
                        "hash",
                        &GatewayError::new(
                            ErrorCode::BrokerBackendUnavailable,
                            "timeout after broker accepted submit",
                            true,
                            None,
                        ),
                    )
                    .await?;
            }
            let backlog = writer.pending_order_idempotency_records().await?;
            assert_eq!(
                backlog.len(),
                1,
                "ambiguous failed submits must be recoverable too"
            );
            let missing =
                recover_pending_order_idempotency(&writer, &RecoveryBackend::missing()).await?;
            assert_eq!(missing.unresolved, 1);
            assert_eq!(missing.cleared_missing, 0);
            assert_eq!(writer.reserved_approvals(&key).await?.len(), 1);
            let competing = IdempotencyKey::new("approval-recovery-competitor")?;
            assert_eq!(
                writer
                    .insert_order_pending_with_approvals(
                        &competing,
                        "other",
                        Some(&context),
                        std::slice::from_ref(&approval)
                    )
                    .await
                    .err()
                    .ok_or("reserved approval reused")?
                    .code,
                ErrorCode::ApprovalConsumed
            );
            let backend = RecoveryBackend::found(
                key.as_str(),
                broker_order("U1234567", key.as_str(), ReadOnlyOrderStatus::Open)?,
            );
            let found = recover_pending_order_idempotency(&writer, &backend).await?;
            assert_eq!(found.completed, 1);
            assert_eq!(
                writer
                    .load_approval(&approval.approval_id)
                    .await?
                    .ok_or("approval missing")?
                    .status,
                ApprovalStatus::Consumed
            );
            assert_eq!(writer.pending_live_orders().await?.len(), 1);
            assert!(
                writer
                    .replay_order_idempotency(&key, "hash")
                    .await?
                    .is_some()
            );
            assert!(writer.pending_order_idempotency_records().await?.is_empty());
            assert_eq!(
                recover_pending_order_idempotency(&writer, &backend)
                    .await?
                    .scanned,
                0
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn cancel_and_modify_current_order_state_does_not_prove_operation_success()
    -> Result<(), Box<dyn std::error::Error>> {
        for workflow in [
            OrderIdempotencyWorkflow::Live,
            OrderIdempotencyWorkflow::Paper,
        ] {
            for operation in [
                OrderIdempotencyOperation::Cancel,
                OrderIdempotencyOperation::Modify,
            ] {
                for status in [
                    ReadOnlyOrderStatus::Open,
                    ReadOnlyOrderStatus::Cancelled,
                    ReadOnlyOrderStatus::Filled,
                    ReadOnlyOrderStatus::Unknown,
                ] {
                    for failed_after_writer in [false, true] {
                        let writer = SqliteAuditWriter::connect(
                            "sqlite::memory:",
                            Arc::new(AuditHmacKey::ephemeral()?),
                        )
                        .await?;
                        let key = IdempotencyKey::new("ambiguous-operation")?;
                        let context = OrderIdempotencyRecoveryContext {
                            workflow,
                            operation,
                            account_id: AccountId::from_static("U1234567"),
                            broker_order_id: Some(BrokerOrderId::from_static("broker-recovered")),
                        };
                        writer
                            .insert_order_pending_with_context(&key, "hash", Some(&context))
                            .await?;
                        if failed_after_writer {
                            writer
                                .mark_order_failed_after_writer(
                                    &key,
                                    "hash",
                                    &GatewayError::new(
                                        ErrorCode::BrokerResponseInvalid,
                                        "ambiguous result",
                                        true,
                                        None,
                                    ),
                                )
                                .await?;
                        }
                        let backend = RecoveryBackend::found(
                            "broker-recovered",
                            broker_order("U1234567", "original-submit-coid", status)?,
                        );
                        let report = recover_pending_order_idempotency(&writer, &backend).await?;
                        assert_eq!(report.completed, 0);
                        assert_eq!(report.cleared_missing, 0);
                        assert!(
                            writer.replay_order_idempotency(&key, "hash").await.is_err(),
                            "order state must not invent a cancel/modify receipt"
                        );
                        if failed_after_writer {
                            assert_eq!(
                                report.scanned, 0,
                                "failed_after_writer backlog is submit-only"
                            );
                        } else {
                            assert_eq!(report.unresolved, 1);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn submit_recovery_requires_matching_account_and_exact_client_order_id()
    -> Result<(), Box<dyn std::error::Error>> {
        for (account, coid) in [("U9999999", "recovery-key"), ("U1234567", "different-key")] {
            let writer =
                SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?))
                    .await?;
            let key = IdempotencyKey::new("recovery-key")?;
            let context = OrderIdempotencyRecoveryContext {
                workflow: OrderIdempotencyWorkflow::Live,
                operation: OrderIdempotencyOperation::Submit,
                account_id: AccountId::from_static("U1234567"),
                broker_order_id: None,
            };
            writer
                .insert_order_pending_with_context(&key, "hash", Some(&context))
                .await?;
            let backend = RecoveryBackend::found(
                key.as_str(),
                broker_order(account, coid, ReadOnlyOrderStatus::Open)?,
            );
            let report = recover_pending_order_idempotency(&writer, &backend).await?;
            assert_eq!(report.completed, 0);
            assert_eq!(report.unresolved, 1);
            assert_eq!(writer.pending_order_idempotency_records().await?.len(), 1);
            assert!(writer.pending_live_orders().await?.is_empty());
        }
        Ok(())
    }

    #[tokio::test]
    async fn terminal_submit_recovery_removes_existing_live_reconciliation_backlog()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::internal::orders::{LiveOrderLifecycleRecord, LiveOrderLifecycleStatus};
        for status in [ReadOnlyOrderStatus::Filled, ReadOnlyOrderStatus::Cancelled] {
            let writer =
                SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?))
                    .await?;
            let key = IdempotencyKey::new("terminal-recovery")?;
            let context = OrderIdempotencyRecoveryContext {
                workflow: OrderIdempotencyWorkflow::Live,
                operation: OrderIdempotencyOperation::Submit,
                account_id: AccountId::from_static("U1234567"),
                broker_order_id: None,
            };
            writer
                .insert_order_pending_with_context(&key, "hash", Some(&context))
                .await?;
            writer
                .upsert_live_order_pending(&LiveOrderLifecycleRecord {
                    account_id: context.account_id.clone(),
                    broker_order_id: BrokerOrderId::from_static("broker-recovered"),
                    status: LiveOrderLifecycleStatus::Submitted,
                    notional: None,
                    execution_correlation: None,
                    updated_at: time::OffsetDateTime::now_utc(),
                })
                .await?;
            let backend = RecoveryBackend::found(
                key.as_str(),
                broker_order("U1234567", key.as_str(), status)?,
            );
            assert_eq!(
                recover_pending_order_idempotency(&writer, &backend)
                    .await?
                    .completed,
                1
            );
            assert!(writer.pending_live_orders().await?.is_empty());
            assert!(
                writer
                    .replay_order_idempotency(&key, "hash")
                    .await?
                    .is_some()
            );
        }
        Ok(())
    }

    struct RecoveryBackend {
        expected_lookup: Option<String>,
        order: Option<ReadOnlyOrderRecord>,
    }

    impl RecoveryBackend {
        fn found(expected_lookup: &str, order: ReadOnlyOrderRecord) -> Self {
            Self {
                expected_lookup: Some(expected_lookup.to_string()),
                order: Some(order),
            }
        }

        const fn missing() -> Self {
            Self {
                expected_lookup: None,
                order: None,
            }
        }
    }

    #[async_trait]
    impl IbkrBackend for RecoveryBackend {
        async fn session_status(&self) -> BackendResult<BrokerSessionStatus> {
            Err(unused_backend_method())
        }

        async fn keepalive(&self) -> BackendResult<BrokerSessionStatus> {
            Err(unused_backend_method())
        }

        async fn list_accounts(&self) -> BackendResult<Vec<BrokerAccount>> {
            Err(unused_backend_method())
        }

        async fn account_summary(
            &self,
            _account_id: &AccountId,
        ) -> BackendResult<serde_json::Value> {
            Err(unused_backend_method())
        }

        async fn portfolio_snapshot(
            &self,
            _account_id: &AccountId,
        ) -> BackendResult<serde_json::Value> {
            Err(unused_backend_method())
        }

        async fn positions(
            &self,
            _account_id: &AccountId,
        ) -> BackendResult<Vec<serde_json::Value>> {
            Err(unused_backend_method())
        }

        async fn search_contracts(&self, _query: &str) -> BackendResult<Vec<ContractCandidate>> {
            Err(unused_backend_method())
        }

        async fn resolve_contract(&self, _query: &str) -> BackendResult<ContractCandidate> {
            Err(unused_backend_method())
        }

        async fn market_snapshot(
            &self,
            _contract_id: &ContractId,
        ) -> BackendResult<MarketSnapshot> {
            Err(unused_backend_method())
        }

        async fn historical_bars(
            &self,
            _request: &HistoricalBarsRequest,
        ) -> BackendResult<Vec<HistoricalBar>> {
            Err(unused_backend_method())
        }

        async fn orders(&self, _account_id: &AccountId) -> BackendResult<Vec<ReadOnlyOrderRecord>> {
            Err(unused_backend_method())
        }

        async fn order_status(
            &self,
            _account_id: &AccountId,
            order_lookup_id: &str,
        ) -> BackendResult<ReadOnlyOrderRecord> {
            if self.expected_lookup.as_deref() == Some(order_lookup_id)
                && let Some(order) = &self.order
            {
                return Ok(order.clone());
            }
            Err(GatewayError::new(
                ErrorCode::BrokerCapabilityUnavailable,
                "Order status was not found",
                false,
                Some("Use a known broker order id".to_string()),
            ))
        }

        async fn executions(
            &self,
            _account_id: &AccountId,
        ) -> BackendResult<Vec<serde_json::Value>> {
            Err(unused_backend_method())
        }

        async fn pnl_daily(&self, _account_id: &AccountId) -> BackendResult<PnlSnapshot> {
            Err(unused_backend_method())
        }

        async fn pnl_realtime(&self, _account_id: &AccountId) -> BackendResult<PnlRealtime> {
            Err(unused_backend_method())
        }

        async fn orders_history(
            &self,
            _request: &OrdersHistoryRequest,
        ) -> BackendResult<OrdersHistory> {
            Err(unused_backend_method())
        }

        async fn account_metadata(
            &self,
            _account_id: &AccountId,
        ) -> BackendResult<AccountCapabilityProfile> {
            Err(unused_backend_method())
        }
    }

    fn unused_backend_method() -> GatewayError {
        GatewayError::new(
            ErrorCode::BrokerCapabilityUnavailable,
            "Unused backend method",
            false,
            None,
        )
    }
}
