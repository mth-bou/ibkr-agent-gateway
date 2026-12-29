//! Validated order construction.

use crate::internal::domain::{
    ContractCandidate, ErrorCode, GatewayError, OrderContractInput, OrderIntent, ValidatedOrder,
    ValidatedOrderId,
};
use time::{Duration, OffsetDateTime};

/// Builds a non-executable validated order from a typed intent and resolved contract.
pub fn build_validated_order(
    intent: &OrderIntent,
    contract: &ContractCandidate,
    warnings: Vec<String>,
    ttl_seconds: u64,
) -> Result<ValidatedOrder, GatewayError> {
    crate::internal::risk::validate::validate_financial_values(intent)?;
    if let OrderContractInput::ContractId { contract_id } = &intent.contract
        && contract_id != &contract.contract_id
    {
        return Err(GatewayError::new(
            ErrorCode::OrderValidationFailed,
            "Requested contract id differs from resolved contract id",
            false,
            Some("Resolve the exact requested contract before previewing".to_string()),
        ));
    }
    if let OrderContractInput::Query {
        symbol,
        asset_class,
        exchange,
        ..
    } = &intent.contract
    {
        // SMART is a route, not a required primary listing. A unique search
        // result alone must never silently change the instrument being approved.
        let symbol = symbol.trim();
        let same_listing = exchange.as_deref().is_none_or(|requested| {
            requested.eq_ignore_ascii_case("SMART")
                || contract
                    .exchange
                    .as_deref()
                    .is_some_and(|resolved| resolved.eq_ignore_ascii_case(requested))
        });
        if symbol.is_empty()
            || !(symbol.eq_ignore_ascii_case(&contract.symbol)
                || symbol == contract.contract_id.as_str())
            || *asset_class != contract.asset_class
            || !same_listing
        {
            return Err(GatewayError::new(
                ErrorCode::OrderValidationFailed,
                "Resolved instrument does not match the requested symbol, asset class or listing",
                false,
                Some("Look up the instrument first and use its exact symbol or contract ID".into()),
            ));
        }
    }
    if let OrderContractInput::Query { currency, .. } = &intent.contract
        && currency != &contract.currency
    {
        return Err(GatewayError::new(
            ErrorCode::OrderValidationFailed,
            "Requested contract currency differs from resolved contract currency",
            false,
            Some("Resolve a contract in the requested trading currency".to_string()),
        ));
    }
    for price in [
        &intent.limit_price,
        &intent.stop_price,
        &intent.trailing_amount,
    ]
    .into_iter()
    .flatten()
    {
        if price.currency != contract.currency {
            return Err(GatewayError::new(
                ErrorCode::OrderValidationFailed,
                "Order price currency differs from resolved contract currency",
                false,
                Some("Use the contract trading currency".to_string()),
            ));
        }
    }
    let ttl = i64::try_from(ttl_seconds).map_err(|_| {
        GatewayError::new(
            ErrorCode::ConfigInvalid,
            "Preview TTL is too large",
            false,
            Some("Use a smaller preview expiration".to_string()),
        )
    })?;

    let expires_at = OffsetDateTime::now_utc()
        .checked_add(Duration::seconds(ttl))
        .ok_or_else(|| {
            GatewayError::new(
                ErrorCode::ConfigInvalid,
                "Preview expiration is out of range",
                false,
                None,
            )
        })?;
    Ok(ValidatedOrder {
        validated_order_id: ValidatedOrderId::new(),
        preview_id: crate::internal::domain::OrderPreviewId::new(),
        intent_id: intent.intent_id.clone(),
        account_id: intent.account_id.clone(),
        contract_id: contract.contract_id.clone(),
        symbol: Some(contract.symbol.clone()),
        asset_class: Some(contract.asset_class),
        side: intent.side,
        quantity: intent.quantity.clone(),
        order_type: intent.order_type,
        limit_price: intent.limit_price.clone(),
        stop_price: intent.stop_price.clone(),
        trailing_amount: intent.trailing_amount.clone(),
        trailing_percent: intent.trailing_percent,
        time_in_force: intent.time_in_force,
        expires_at,
        warnings,
    })
}
