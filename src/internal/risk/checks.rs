//! Deterministic risk checks for preview-only order intents.

use super::policy::{RiskDecision, RiskPolicy, RiskRefusal, RiskWarning};
use crate::internal::domain::{AssetClass, OrderContractInput, OrderIntent, PreviewOrderType};
use rust_decimal::Decimal;

/// Runs deterministic risk checks for an order intent.
#[must_use]
pub fn run_risk_checks(intent: &OrderIntent, policy: &RiskPolicy) -> RiskDecision {
    let mut warnings = Vec::new();
    let mut refusals = Vec::new();

    if !policy.enabled {
        refusals.push(refusal(
            "ORDER_PREVIEW_DISABLED",
            "Order preview is disabled by local policy",
            "Enable order preview explicitly in local config",
        ));
    }

    if !policy.allowed_account_modes.contains(&intent.account_mode) {
        refusals.push(refusal(
            "ORDER_ACCOUNT_MODE_REFUSED",
            "Account mode is not allowed by preview policy",
            "Use an allowed account mode",
        ));
    }

    if let Some(asset_class) = intent_asset_class(intent)
        && !policy.allowed_asset_classes.contains(&asset_class)
    {
        refusals.push(refusal(
            "ORDER_ASSET_CLASS_REFUSED",
            "Asset class is not allowed by preview policy",
            "Use a supported stock or ETF contract",
        ));
    }

    if intent.quantity.value <= Decimal::ZERO {
        refusals.push(refusal(
            "ORDER_QUANTITY_INVALID",
            "Quantity must be positive",
            "Use a positive decimal quantity",
        ));
    }

    if !policy.allow_fractional && !is_whole_quantity(intent.quantity.value) {
        refusals.push(refusal(
            "ORDER_FRACTIONAL_REFUSED",
            "Fractional quantity is not allowed by preview policy",
            "Use a whole-share quantity or enable fractional preview policy",
        ));
    }

    if let Some(max_quantity) = &policy.max_quantity
        && intent.quantity.value > max_quantity.value
    {
        refusals.push(refusal(
            "ORDER_QUANTITY_LIMIT_REFUSED",
            "Quantity exceeds preview policy maximum",
            "Reduce the requested quantity",
        ));
    }

    let contract_currency = match &intent.contract {
        OrderContractInput::Query { currency, .. } => Some(currency),
        OrderContractInput::ContractId { .. } => None,
    };
    let mut price_currency = contract_currency;
    for price in [
        &intent.limit_price,
        &intent.stop_price,
        &intent.trailing_amount,
    ]
    .into_iter()
    .flatten()
    {
        if price.amount <= Decimal::ZERO {
            refusals.push(refusal(
                "ORDER_PRICE_INVALID",
                "Order prices must be positive",
                "Provide positive prices",
            ));
        }
        if price_currency.is_some_and(|currency| currency != &price.currency) {
            refusals.push(refusal(
                "ORDER_CURRENCY_MISMATCH",
                "Order currencies do not match",
                "Use the contract trading currency",
            ));
        }
        price_currency = Some(&price.currency);
        if price.amount.checked_mul(intent.quantity.value).is_none() {
            refusals.push(refusal(
                "ORDER_NOTIONAL_OVERFLOW",
                "Order notional exceeds decimal precision",
                "Reduce quantity or price",
            ));
        }
    }

    if intent.order_type.is_unbounded_stop() && intent.limit_price.is_some() {
        refusals.push(refusal(
            "ORDER_LIMIT_PRICE_INCOMPATIBLE",
            "The broker ignores limit prices on stop and trailing stop orders",
            "Use a stop-limit order to specify a limit price",
        ));
    }
    match intent.order_type {
        PreviewOrderType::Limit => {
            if intent.limit_price.is_none() {
                refusals.push(refusal(
                    "ORDER_LIMIT_PRICE_REQUIRED",
                    "Limit price is required for limit order preview",
                    "Provide a limit price",
                ));
            }
        }
        PreviewOrderType::Stop => {
            if intent.stop_price.is_none() {
                refusals.push(refusal(
                    "ORDER_STOP_PRICE_REQUIRED",
                    "Stop price is required for stop order preview",
                    "Provide a stop price",
                ));
            }
        }
        PreviewOrderType::StopLimit => {
            if intent.stop_price.is_none() {
                refusals.push(refusal(
                    "ORDER_STOP_PRICE_REQUIRED",
                    "Stop price is required for stop-limit order preview",
                    "Provide a stop price",
                ));
            }
            if intent.limit_price.is_none() {
                refusals.push(refusal(
                    "ORDER_LIMIT_PRICE_REQUIRED",
                    "Limit price is required for stop-limit order preview",
                    "Provide a limit price",
                ));
            }
        }
        PreviewOrderType::TrailingStop => {
            match (&intent.trailing_amount, intent.trailing_percent) {
                (Some(_), Some(_)) | (None, None) => refusals.push(refusal(
                    "ORDER_TRAILING_OFFSET_REQUIRED",
                    "Trailing stop requires exactly one trailing amount or percent",
                    "Provide one trailing offset",
                )),
                (Some(amount), None) if amount.amount <= Decimal::ZERO => refusals.push(refusal(
                    "ORDER_TRAILING_OFFSET_INVALID",
                    "Trailing amount must be positive",
                    "Use a positive trailing amount",
                )),
                (None, Some(percent))
                    if percent <= Decimal::ZERO || percent >= Decimal::from(100) =>
                {
                    refusals.push(refusal(
                        "ORDER_TRAILING_OFFSET_INVALID",
                        "Trailing percent must be greater than zero and less than 100",
                        "Use a positive trailing percent",
                    ))
                }
                _ => {}
            }
        }
        PreviewOrderType::Market => refusals.push(refusal(
            "ORDER_MARKET_TYPE_REFUSED",
            "Market order preview is refused by default policy",
            "Use a limit order candidate",
        )),
    }

    if let Some(max_notional) = &policy.max_notional {
        if let Some(price) = intent.limit_price.as_ref() {
            if price.currency != max_notional.currency {
                refusals.push(refusal(
                    "ORDER_CURRENCY_MISMATCH",
                    "Notional policy currency differs from price currency",
                    "Use a policy in the contract trading currency",
                ));
            } else if price
                .amount
                .checked_mul(intent.quantity.value)
                .is_some_and(|notional| notional > max_notional.amount)
            {
                refusals.push(refusal(
                    "ORDER_NOTIONAL_LIMIT_REFUSED",
                    "Estimated notional exceeds preview policy maximum",
                    "Reduce quantity or price",
                ));
            }
        } else {
            refusals.push(refusal(
                "ORDER_NOTIONAL_UNAVAILABLE",
                "Configured notional limit requires a limit price",
                "Use a limit or stop-limit order",
            ));
        }
    }

    for (enabled, code, message) in [
        (
            policy.max_order_count_per_window.is_some(),
            "ORDER_FREQUENCY_NOT_EVALUATED",
            "Preview risk checks do not have submission history; frequency was not evaluated",
        ),
        (
            policy.requires_market_data_freshness,
            "ORDER_FRESHNESS_NOT_EVALUATED",
            "Preview risk checks do not have market data; freshness was not evaluated",
        ),
        (
            policy.requires_approval_for_preview,
            "ORDER_APPROVAL_NOT_EVALUATED",
            "Preview risk checks do not have approval context; approval was not evaluated",
        ),
    ] {
        if enabled {
            warnings.push(RiskWarning {
                code: code.to_string(),
                message: message.to_string(),
            });
        }
    }

    if refusals.is_empty() {
        RiskDecision::Allow { warnings }
    } else {
        RiskDecision::Refuse { refusals }
    }
}

fn intent_asset_class(intent: &OrderIntent) -> Option<AssetClass> {
    match intent.contract {
        OrderContractInput::ContractId { .. } => None,
        OrderContractInput::Query { asset_class, .. } => Some(asset_class),
    }
}

fn is_whole_quantity(value: Decimal) -> bool {
    value.fract().is_zero()
}

fn refusal(code: &str, message: &str, user_action: &str) -> RiskRefusal {
    RiskRefusal {
        code: code.to_string(),
        message: message.to_string(),
        user_action: Some(user_action.to_string()),
    }
}
