//! Non-executable order preview construction.

use crate::internal::{
    audit::SqliteAuditWriter,
    backend::IbkrBackend,
    config::OrderPreviewConfig,
    domain::{
        AccountMode, AuditEventId, ErrorCode, GatewayError, Money, OrderContractInput, OrderIntent,
        OrderPreview, PreviewOrderType, ValidatedOrder,
    },
    risk::{RiskDecision, RiskPolicy, validate_order_intent},
};
use rust_decimal::Decimal;
use serde::Serialize;

/// Expose the validated environment without changing the public SDK's preview types.
#[derive(Serialize)]
pub(crate) struct AccountPreview<T> {
    pub account_mode: AccountMode,
    #[serde(flatten)]
    pub preview: T,
}

/// Explicit non-executable preview policy. Execution keeps its own independent gates.
pub(crate) fn preview_warnings(intent: &OrderIntent) -> Result<Vec<String>, GatewayError> {
    let policy = RiskPolicy {
        enabled: true,
        allowed_account_modes: vec![AccountMode::Paper, AccountMode::Live],
        ..RiskPolicy::default()
    };
    match validate_order_intent(intent, &policy)? {
        RiskDecision::Allow { warnings } => Ok(warnings.into_iter().map(|w| w.message).collect()),
        RiskDecision::Refuse { .. } => Err(GatewayError::new(
            ErrorCode::OrderPolicyRefused,
            "Order preview was refused by deterministic risk policy",
            false,
            Some("Inspect risk refusal details".into()),
        )),
    }
}

pub(crate) async fn preview_single(
    backend: &dyn IbkrBackend,
    audit: &SqliteAuditWriter,
    intent: &OrderIntent,
) -> Result<AccountPreview<OrderPreview>, GatewayError> {
    let warnings = preview_warnings(intent)?;
    let query = match &intent.contract {
        OrderContractInput::Query { symbol, .. } => symbol.as_str(),
        OrderContractInput::ContractId { contract_id } => contract_id.as_str(),
    };
    let contract = backend.resolve_contract(query).await?;
    let order = super::build_validated_order(
        intent,
        &contract,
        warnings,
        OrderPreviewConfig::default().preview_expiration_seconds,
    )?;
    let preview = create_order_preview(&order, AuditEventId::new(), None, None)?;
    audit
        .append_order_preview_for_mode(&preview, &order, intent.account_mode)
        .await?;
    Ok(AccountPreview {
        account_mode: intent.account_mode,
        preview,
    })
}

/// Creates a preview result without calling broker submit/cancel endpoints.
pub fn create_order_preview(
    order: &ValidatedOrder,
    audit_event_id: AuditEventId,
    estimated_commission: Option<Money>,
    margin_impact: Option<Money>,
) -> Result<OrderPreview, GatewayError> {
    let price_basis = preview_price_basis(order)?;

    if price_basis.amount <= Decimal::ZERO || order.quantity.value <= Decimal::ZERO {
        return Err(invalid_preview_values());
    }
    let amount = price_basis
        .amount
        .checked_mul(order.quantity.value)
        .ok_or_else(invalid_preview_values)?;
    let estimated_cost = Money {
        amount,
        currency: price_basis.currency.clone(),
    };

    Ok(OrderPreview {
        preview_id: order.preview_id.clone(),
        validated_order_id: order.validated_order_id.clone(),
        estimated_cost,
        estimated_commission,
        margin_impact,
        warnings: order.warnings.clone(),
        expires_at: order.expires_at,
        audit_event_id,
    })
}

fn preview_price_basis(order: &ValidatedOrder) -> Result<&Money, GatewayError> {
    match order.order_type {
        PreviewOrderType::Limit => order.limit_price.as_ref(),
        PreviewOrderType::Stop => order.stop_price.as_ref(),
        PreviewOrderType::StopLimit => order.limit_price.as_ref().or(order.stop_price.as_ref()),
        PreviewOrderType::TrailingStop => order.trailing_amount.as_ref(),
        PreviewOrderType::Market => None,
    }
    .ok_or_else(|| {
        GatewayError::new(
            ErrorCode::OrderValidationFailed,
            "Preview requires a priced validated order",
            false,
            Some("Provide a limit, stop, or trailing amount for preview estimation".to_string()),
        )
    })
}

fn invalid_preview_values() -> GatewayError {
    GatewayError::new(
        ErrorCode::OrderValidationFailed,
        "Preview requires positive values with representable notional",
        false,
        Some("Reduce or correct order quantity and price".to_string()),
    )
}
