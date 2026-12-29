//! Shared order authorization checks.

use crate::internal::approval::{ApprovalRecord, ApprovalStatus};
use crate::internal::config::PaperTradingConfig;
use crate::internal::domain::{AccountId, ErrorCode, GatewayError, ValidatedOrder};
use time::OffsetDateTime;

pub(super) fn validate_paper_account(
    config: &PaperTradingConfig,
    account: &AccountId,
) -> Result<(), GatewayError> {
    if !config.enabled {
        return Err(GatewayError::new(
            ErrorCode::PaperTradingDisabled,
            "Paper trading is disabled",
            false,
            Some("Enable paper trading explicitly".to_string()),
        ));
    }
    if !config.allowed_accounts.contains(account) {
        return Err(GatewayError::new(
            ErrorCode::PaperTradingDisabled,
            "Account is not in the paper trading allowlist",
            false,
            Some("Use an allowlisted paper account".to_string()),
        ));
    }
    Ok(())
}

pub(super) fn validate_approved_preview(
    approval: &ApprovalRecord,
    order: &ValidatedOrder,
    expected: crate::internal::approval::ApprovalPurpose,
    now: OffsetDateTime,
    missing_code: ErrorCode,
    missing_message: &'static str,
    missing_action: &'static str,
) -> Result<(), GatewayError> {
    if approval.status == ApprovalStatus::Consumed {
        return Err(GatewayError::new(
            ErrorCode::ApprovalConsumed,
            "Approval was already consumed by a previous submit",
            false,
            Some("Create a new approval for a fresh preview".to_string()),
        ));
    }

    if approval.status != ApprovalStatus::Approved
        || approval.purpose != expected
        || approval.approved_at.is_none()
        || approval.account_id != order.account_id
        || approval.expires_at <= now
    {
        return Err(GatewayError::new(
            missing_code,
            missing_message,
            false,
            Some(missing_action.to_string()),
        ));
    }

    if approval.preview_id != order.preview_id {
        return Err(GatewayError::new(
            ErrorCode::ApprovalPreviewMismatch,
            "Approval preview id does not match the submitted order preview id",
            false,
            Some("Submit the order produced by the approved preview".to_string()),
        ));
    }

    Ok(())
}
