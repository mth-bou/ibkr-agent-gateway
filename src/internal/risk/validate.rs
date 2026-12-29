//! Order intent validation entrypoint.

use super::checks::run_risk_checks;
use super::policy::{RiskDecision, RiskPolicy};
use crate::internal::domain::{ErrorCode, GatewayError, OrderIntent, PreviewOrderType};
use rust_decimal::Decimal;

/// Validates typed intent shape and then runs deterministic policy checks.
pub fn validate_order_intent(
    intent: &OrderIntent,
    policy: &RiskPolicy,
) -> Result<RiskDecision, GatewayError> {
    validate_financial_values(intent)?;

    if matches!(intent.order_type, PreviewOrderType::Limit) && intent.limit_price.is_none() {
        return Err(GatewayError::new(
            ErrorCode::OrderValidationFailed,
            "Limit order preview requires a limit price",
            false,
            Some("Provide a limit price".to_string()),
        ));
    }
    if matches!(intent.order_type, PreviewOrderType::Stop) && intent.stop_price.is_none() {
        return Err(GatewayError::new(
            ErrorCode::OrderValidationFailed,
            "Stop order preview requires a stop price",
            false,
            Some("Provide a stop price".to_string()),
        ));
    }
    if matches!(intent.order_type, PreviewOrderType::StopLimit)
        && (intent.stop_price.is_none() || intent.limit_price.is_none())
    {
        return Err(GatewayError::new(
            ErrorCode::OrderValidationFailed,
            "Stop-limit order preview requires stop and limit prices",
            false,
            Some("Provide stop and limit prices".to_string()),
        ));
    }
    if matches!(intent.order_type, PreviewOrderType::TrailingStop) {
        match (&intent.trailing_amount, intent.trailing_percent) {
            (Some(_), Some(_)) | (None, None) => {
                return Err(GatewayError::new(
                    ErrorCode::OrderValidationFailed,
                    "Trailing stop preview requires exactly one trailing amount or percent",
                    false,
                    Some("Provide one trailing offset".to_string()),
                ));
            }
            (Some(amount), None) if amount.amount <= Decimal::ZERO => {
                return Err(GatewayError::new(
                    ErrorCode::OrderValidationFailed,
                    "Trailing amount must be positive",
                    false,
                    Some("Use a positive trailing amount".to_string()),
                ));
            }
            (None, Some(percent)) if percent <= Decimal::ZERO || percent >= Decimal::from(100) => {
                return Err(GatewayError::new(
                    ErrorCode::OrderValidationFailed,
                    "Trailing percent must be greater than zero and less than 100",
                    false,
                    Some("Use a positive trailing percent".to_string()),
                ));
            }
            _ => {}
        }
    }

    Ok(run_risk_checks(intent, policy))
}

/// Shape validation shared by the risk engine and resolved-order construction.
pub(crate) fn validate_financial_values(intent: &OrderIntent) -> Result<(), GatewayError> {
    if intent.quantity.value <= Decimal::ZERO {
        return Err(financial_error("Quantity must be positive"));
    }
    if intent.order_type.is_unbounded_stop() && intent.limit_price.is_some() {
        return Err(financial_error(
            "Stop and trailing stop orders cannot have a limit price",
        ));
    }
    let mut currency = None;
    if let crate::internal::domain::OrderContractInput::Query {
        currency: value, ..
    } = &intent.contract
    {
        currency = Some(value);
    }
    for price in [
        &intent.limit_price,
        &intent.stop_price,
        &intent.trailing_amount,
    ]
    .into_iter()
    .flatten()
    {
        if price.amount <= Decimal::ZERO {
            return Err(financial_error(
                "Order prices and trailing amounts must be positive",
            ));
        }
        if currency.is_some_and(|expected| expected != &price.currency) {
            return Err(financial_error(
                "Order price currency must match the contract and other prices",
            ));
        }
        currency = Some(&price.currency);
        if price.amount.checked_mul(intent.quantity.value).is_none() {
            return Err(financial_error("Order notional exceeds decimal precision"));
        }
    }
    if intent
        .trailing_percent
        .is_some_and(|percent| percent <= Decimal::ZERO || percent >= Decimal::from(100))
    {
        return Err(financial_error(
            "Trailing percent must be greater than zero and less than 100",
        ));
    }
    Ok(())
}

fn financial_error(message: &str) -> GatewayError {
    GatewayError::new(
        ErrorCode::OrderValidationFailed,
        message,
        false,
        Some("Correct order financial values".to_string()),
    )
}
