//! Non-executable order preview construction.

use crate::internal::{
    audit::SqliteAuditWriter,
    backend::IbkrBackend,
    config::OrderPreviewConfig,
    domain::{
        AccountMode, AuditEventId, ErrorCode, GatewayError, Money, OrderContractInput, OrderIntent,
        OrderPreview, PreviewOrderType, ValidatedOrder,
    },
    risk::{RiskDecision, RiskPolicy, validate::validate_trailing_offset, validate_order_intent},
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
) -> Result<AccountPreview<OrderPreview<Option<Money>>>, GatewayError> {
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
    let preview = create_order_preview_with_optional_cost(&order, AuditEventId::new())?;
    audit
        .append_resolved_order_preview(
            &preview,
            &order,
            intent.account_mode,
            Some(contract.currency),
        )
        .await?;
    Ok(AccountPreview {
        account_mode: intent.account_mode,
        preview,
    })
}

/// Previews a single order without treating a trailing offset as an execution price.
pub fn create_order_preview_with_optional_cost(
    order: &ValidatedOrder,
    audit_event_id: AuditEventId,
) -> Result<OrderPreview<Option<Money>>, GatewayError> {
    let estimated_cost = if order.order_type == PreviewOrderType::TrailingStop {
        validate_trailing_offset(order.trailing_amount.as_ref(), order.trailing_percent)?;
        if order.quantity.value <= Decimal::ZERO
            || order.limit_price.is_some()
            || order
                .stop_price
                .as_ref()
                .is_some_and(|price| price.amount <= Decimal::ZERO)
        {
            return Err(invalid_preview_values());
        }
        None
    } else {
        Some(estimate_cost(order)?)
    };
    let mut preview = build_preview(order, audit_event_id, estimated_cost, None, None);
    if preview.estimated_cost.is_none() {
        preview
            .warnings
            .push("A trailing offset cannot determine the execution price or cost".into());
    }
    Ok(preview)
}

/// Creates a priced preview. For trailing stops, use [`create_order_preview_with_optional_cost`]
/// to distinguish a trailing distance from an estimated cost.
pub fn create_order_preview(
    order: &ValidatedOrder,
    audit_event_id: AuditEventId,
    estimated_commission: Option<Money>,
    margin_impact: Option<Money>,
) -> Result<OrderPreview, GatewayError> {
    Ok(build_preview(
        order,
        audit_event_id,
        estimate_cost(order)?,
        estimated_commission,
        margin_impact,
    ))
}

fn estimate_cost(order: &ValidatedOrder) -> Result<Money, GatewayError> {
    let price_basis = preview_price_basis(order)?;

    if price_basis.amount <= Decimal::ZERO || order.quantity.value <= Decimal::ZERO {
        return Err(invalid_preview_values());
    }
    let amount = price_basis
        .amount
        .checked_mul(order.quantity.value)
        .ok_or_else(invalid_preview_values)?;
    Ok(Money {
        amount,
        currency: price_basis.currency.clone(),
    })
}

fn build_preview<T>(
    order: &ValidatedOrder,
    audit_event_id: AuditEventId,
    estimated_cost: T,
    estimated_commission: Option<Money>,
    margin_impact: Option<Money>,
) -> OrderPreview<T> {
    OrderPreview {
        preview_id: order.preview_id.clone(),
        validated_order_id: order.validated_order_id.clone(),
        estimated_cost,
        estimated_commission,
        margin_impact,
        warnings: order.warnings.clone(),
        expires_at: order.expires_at,
        audit_event_id,
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internal::{
        audit::AuditHmacKey,
        backend::{FakeBackend, FakeFixtureStore},
        domain::{
            AccountId, ContractId, CurrencyCode, LocalUserId, OrderIntentId, OrderSide, Quantity,
            TimeInForce,
        },
    };
    use std::sync::Arc;
    use time::OffsetDateTime;

    #[tokio::test]
    async fn preview_requires_the_exact_requested_contract_id()
    -> Result<(), Box<dyn std::error::Error>> {
        let backend = FakeBackend::new(FakeFixtureStore::new("tests/fixtures/cpapi"));
        let audit =
            SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?))
                .await?;
        let mut intent = OrderIntent {
            intent_id: OrderIntentId::new(),
            account_id: AccountId::from_static("DU1234567"),
            account_mode: AccountMode::Paper,
            contract: OrderContractInput::ContractId {
                contract_id: ContractId::from_static("999999"),
            },
            side: OrderSide::Buy,
            quantity: Quantity::new(Decimal::ONE),
            order_type: PreviewOrderType::Limit,
            limit_price: Some(Money {
                amount: Decimal::ONE,
                currency: CurrencyCode::new("USD").ok_or("USD")?,
            }),
            stop_price: None,
            trailing_amount: None,
            trailing_percent: None,
            time_in_force: TimeInForce::Day,
            rationale: None,
            created_by: LocalUserId::from_static("operator"),
            created_at: OffsetDateTime::now_utc(),
        };
        // A unique search result on its own does not prove that the ID matches.
        assert_eq!(
            preview_single(&backend, &audit, &intent)
                .await
                .err()
                .map(|error| error.code),
            Some(ErrorCode::OrderValidationFailed)
        );
        let contract_id = ContractId::from_static("265598");
        intent.contract = OrderContractInput::ContractId {
            contract_id: contract_id.clone(),
        };
        let matching = preview_single(&backend, &audit, &intent).await?;
        let stored = audit
            .load_order_preview(&matching.preview.preview_id)
            .await?
            .ok_or("missing preview")?;
        assert_eq!(stored.validated_order.contract_id, contract_id);
        Ok(())
    }
}
