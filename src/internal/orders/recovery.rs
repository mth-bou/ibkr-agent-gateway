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
    recover(audit_writer, backend).await
}

async fn recover(
    audit_writer: &SqliteAuditWriter,
    backend: &(impl super::snapshot::OrderSource + ?Sized),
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
        // A single client order ID cannot establish the fate of all three
        // bracket legs. Keep every approval reserved for operator review.
        if approvals.len() > 1
            || approvals
                .iter()
                .any(|approval| approval.purpose == ApprovalPurpose::LiveBracket)
        {
            report.unresolved += 1;
            continue;
        }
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
    use super::recover;
    use crate::internal::audit::{
        AuditHmacKey, OrderIdempotencyOperation, OrderIdempotencyRecoveryContext,
        OrderIdempotencyWorkflow, SqliteAuditWriter,
    };
    use crate::internal::domain::{
        AccountId, BrokerOrderId, ErrorCode, GatewayError, ReadOnlyOrderStatus,
    };
    use crate::internal::orders::IdempotencyKey;
    use crate::internal::orders::snapshot::fixtures::{OrderFixture, broker_order};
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

        let mut order = broker_order(
            "U1234567",
            idempotency_key.as_str(),
            ReadOnlyOrderStatus::Open,
        );
        order.broker_order_id = BrokerOrderId::from_static("broker-123");
        let backend = OrderFixture::found(idempotency_key.as_str(), order);
        let report = recover(&writer, &backend).await?;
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

        let report = recover(&writer, &OrderFixture::default()).await?;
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
            let missing = recover(&writer, &OrderFixture::default()).await?;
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
            let backend = OrderFixture::found(
                key.as_str(),
                broker_order("U1234567", key.as_str(), ReadOnlyOrderStatus::Open),
            );
            let found = recover(&writer, &backend).await?;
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
            assert_eq!(recover(&writer, &backend).await?.scanned, 0);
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
                        let backend = OrderFixture::found(
                            "broker-recovered",
                            broker_order("U1234567", "original-submit-coid", status),
                        );
                        let report = recover(&writer, &backend).await?;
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
            let backend = OrderFixture::found(
                key.as_str(),
                broker_order(account, coid, ReadOnlyOrderStatus::Open),
            );
            let report = recover(&writer, &backend).await?;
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
            let backend =
                OrderFixture::found(key.as_str(), broker_order("U1234567", key.as_str(), status));
            assert_eq!(recover(&writer, &backend).await?.completed, 1);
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

    #[tokio::test]
    async fn malformed_and_legacy_reservations_cannot_steal_another_submit()
    -> Result<(), Box<dyn std::error::Error>> {
        let writer =
            SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?))
                .await?;
        let context = OrderIdempotencyRecoveryContext {
            workflow: OrderIdempotencyWorkflow::Paper,
            operation: OrderIdempotencyOperation::Submit,
            account_id: AccountId::from_static("DU1234567"),
            broker_order_id: None,
        };
        writer
            .insert_order_pending(&IdempotencyKey::new("legacy")?, "hash")
            .await?;
        let valid = IdempotencyKey::new("valid")?;
        for key in [&IdempotencyKey::new("invalid")?, &valid] {
            writer
                .insert_order_pending_with_context(key, "hash", Some(&context))
                .await?;
        }
        sqlx_core::query::query("UPDATE order_idempotency_records SET idempotency_key=' ' WHERE idempotency_key='invalid'").execute(writer.test_pool()).await?;
        let backend = OrderFixture::snapshot(vec![broker_order(
            "DU1234567",
            valid.as_str(),
            ReadOnlyOrderStatus::Filled,
        )]);
        let result = recover(&writer, &backend).await?;
        assert_eq!(
            (result.scanned, result.completed, result.unresolved),
            (3, 1, 2)
        );
        let replayed = writer
            .replay_order_idempotency(&valid, "hash")
            .await?
            .ok_or("missing receipt")?;
        assert_eq!(replayed["status"], "filled");
        assert_eq!(writer.pending_order_idempotency_records().await?.len(), 2);
        Ok(())
    }

    #[tokio::test]
    async fn recovery_keeps_unknown_orders_open_and_never_invents_missing_exposure()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::internal::approval::{ApprovalPurpose, ApprovalService};
        use crate::internal::domain::{LocalUserId, OrderPreviewId};
        let writer =
            SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?))
                .await?;
        let mut context = OrderIdempotencyRecoveryContext {
            workflow: OrderIdempotencyWorkflow::Live,
            operation: OrderIdempotencyOperation::Submit,
            account_id: AccountId::from_static("U1234567"),
            broker_order_id: None,
        };
        let approval = ApprovalService::default().create_for(
            OrderPreviewId::new(),
            context.account_id.clone(),
            LocalUserId::from_static("operator"),
            300,
            ApprovalPurpose::LiveSubmit,
        );
        let mut order = broker_order("U1234567", "client", ReadOnlyOrderStatus::Unknown);
        assert!(
            super::approved_notional(&writer, &[approval], &order)
                .await?
                .is_none()
        );
        let (payload, live) = super::recovered_payload(&context, order.clone(), None)?;
        assert_eq!(payload["status"], "submitted");
        assert!(live.ok_or("live record")?.notional.is_none());
        context.workflow = OrderIdempotencyWorkflow::Paper;
        for (status, expected) in [
            (ReadOnlyOrderStatus::Unknown, "submitted"),
            (ReadOnlyOrderStatus::Cancelled, "cancelled"),
        ] {
            order.status = status;
            let (payload, live) = super::recovered_payload(&context, order.clone(), None)?;
            assert_eq!(payload["status"], expected);
            assert!(live.is_none());
        }
        // A date outside RFC 3339 must not produce a replayable receipt.
        order.updated_at = Some(time::OffsetDateTime::UNIX_EPOCH.replace_year(-1)?);
        assert_eq!(
            super::recovered_payload(&context, order, None)
                .err()
                .map(|e| e.code),
            Some(ErrorCode::AuditWriteFailed)
        );
        Ok(())
    }

    #[tokio::test]
    async fn one_matching_leg_cannot_complete_a_bracket_reservation()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::internal::approval::{ApprovalPurpose, ApprovalService};
        use crate::internal::domain::{LocalUserId, OrderPreviewId};
        for (workflow, account, purpose) in [
            (
                OrderIdempotencyWorkflow::Live,
                "U1234567",
                ApprovalPurpose::LiveBracket,
            ),
            (
                OrderIdempotencyWorkflow::Paper,
                "DU1234567",
                ApprovalPurpose::Paper,
            ),
        ] {
            let writer =
                SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?))
                    .await?;
            let context = OrderIdempotencyRecoveryContext {
                workflow,
                operation: OrderIdempotencyOperation::Submit,
                account_id: AccountId::from_static(account),
                broker_order_id: None,
            };
            let mut service = ApprovalService::default();
            let mut approvals = Vec::new();
            for _ in 0..3 {
                let approval = service.create_for(
                    OrderPreviewId::new(),
                    context.account_id.clone(),
                    LocalUserId::from_static("operator"),
                    300,
                    purpose.clone(),
                );
                writer.append_approval(&approval).await?;
                approvals.push(approval);
            }
            let key = IdempotencyKey::new("bracket")?;
            writer
                .insert_order_pending_with_approvals(&key, "hash", Some(&context), &approvals)
                .await?;
            let backend = OrderFixture::snapshot(vec![broker_order(
                account,
                key.as_str(),
                ReadOnlyOrderStatus::Filled,
            )]);
            let report = recover(&writer, &backend).await?;
            assert_eq!((report.completed, report.unresolved), (0, 1));
            assert_eq!(writer.reserved_approvals(&key).await?.len(), 3);
            assert!(writer.replay_order_idempotency(&key, "hash").await.is_err());
            assert!(writer.pending_live_orders().await?.is_empty());
        }
        Ok(())
    }
}
