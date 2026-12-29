//! Paper submit flow.

use super::idempotency::{IdempotencyKey, IdempotencyStore, stable_request_hash};
use super::lifecycle::{PaperOrderLifecycleRecord, PaperOrderLifecycleStatus};
use super::paper_writer::PaperOrderWriter;
use crate::internal::approval::{ApprovalRecord, ApprovalStatus};
use crate::internal::config::PaperTradingConfig;
use crate::internal::domain::{ErrorCode, GatewayError, ValidatedOrder};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

/// Paper submit request.
#[derive(Clone, Debug)]
pub struct PaperSubmitRequest {
    /// Validated preview-only order.
    pub order: ValidatedOrder,
    /// Approval record.
    pub approval: ApprovalRecord,
    /// Idempotency key.
    pub idempotency_key: IdempotencyKey,
    /// Paper config.
    pub paper_config: PaperTradingConfig,
}

/// Paper submit result.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PaperSubmitResult {
    /// Lifecycle record.
    pub lifecycle: PaperOrderLifecycleRecord,
    /// Idempotency key.
    pub idempotency_key: IdempotencyKey,
    /// Approval after successful one-time consumption.
    pub consumed_approval: ApprovalRecord,
}

/// Validates and submits a paper order through a [`PaperOrderWriter`].
pub async fn submit_paper_order(
    request: PaperSubmitRequest,
    writer: &dyn PaperOrderWriter,
    idempotency_store: &mut IdempotencyStore,
) -> Result<PaperSubmitResult, GatewayError> {
    super::approval_gate::validate_paper_account(&request.paper_config, &request.order.account_id)?;

    let now = OffsetDateTime::now_utc();
    super::approval_gate::validate_approved_preview(
        &request.approval,
        &request.order,
        crate::internal::approval::ApprovalPurpose::Paper,
        now,
        ErrorCode::PaperApprovalRequired,
        "A matching approved preview is required",
        "Approve the preview before paper submit",
    )?;
    if request.order.expires_at <= now {
        return Err(GatewayError::new(
            ErrorCode::PaperApprovalRequired,
            "Paper submit cannot use an expired preview",
            false,
            Some("Create and approve a fresh paper preview".to_string()),
        ));
    }

    let request_hash = stable_request_hash(
        "paper.submit",
        &PaperSubmitFingerprint {
            order: &request.order,
            approval: &request.approval,
        },
    )?;
    let idempotency_key = request.idempotency_key.clone();
    if let Some(result) = idempotency_store.begin_with_approval(
        idempotency_key.clone(),
        request_hash,
        Some(&request.approval),
    )? {
        return Ok(result);
    }

    let response = writer.submit_paper(&request.order, &idempotency_key).await;
    let receipt =
        IdempotencyStore::writer_result(Some(idempotency_store), &idempotency_key, response)?;
    let status =
        PaperOrderLifecycleStatus::from_submit_receipt_status(receipt.broker_status.as_deref());
    let mut consumed_approval = request.approval.clone();
    consumed_approval.status = ApprovalStatus::Consumed;

    let result = PaperSubmitResult {
        lifecycle: PaperOrderLifecycleRecord {
            account_id: request.order.account_id,
            broker_order_id: receipt.broker_order_id,
            status,
            updated_at: now,
        },
        idempotency_key,
        consumed_approval,
    };
    idempotency_store.complete(&result.idempotency_key, &result)?;
    Ok(result)
}

#[derive(Serialize)]
struct PaperSubmitFingerprint<'a> {
    order: &'a ValidatedOrder,
    approval: &'a ApprovalRecord,
}
