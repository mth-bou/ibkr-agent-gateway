//! Shared order input parsing for local and MCP callers.
use crate::internal::domain::{
    AccountId, BrokerOrderId, CurrencyCode, ErrorCode, GatewayError, OrderSide, PreviewOrderType,
};
use rust_decimal::Decimal;
use std::str::FromStr;

pub(crate) fn parse_account_id(account: &str) -> Result<AccountId, GatewayError> {
    AccountId::new(account).ok_or_else(|| {
        GatewayError::new(
            ErrorCode::InputMissingAccount,
            "Account id is required",
            false,
            Some("Select one account explicitly".to_string()),
        )
    })
}

pub(crate) fn parse_decimal(value: &str, label: &str) -> Result<Decimal, GatewayError> {
    Decimal::from_str(value).map_err(|_| {
        GatewayError::new(
            ErrorCode::OrderValidationFailed,
            format!("Invalid decimal {label}"),
            false,
            Some(format!("Provide a valid decimal {label}")),
        )
    })
}

pub(crate) fn parse_side(value: &str) -> Result<OrderSide, GatewayError> {
    match value {
        "buy" => Ok(OrderSide::Buy),
        "sell" => Ok(OrderSide::Sell),
        _ => Err(GatewayError::new(
            ErrorCode::OrderValidationFailed,
            "Side must be buy or sell",
            false,
            Some("Use side buy or sell".to_string()),
        )),
    }
}

pub(crate) fn parse_order_type(value: &str) -> Result<PreviewOrderType, GatewayError> {
    match value {
        "limit" => Ok(PreviewOrderType::Limit),
        "market" => Ok(PreviewOrderType::Market),
        "stop" => Ok(PreviewOrderType::Stop),
        "stop_limit" | "stop-limit" => Ok(PreviewOrderType::StopLimit),
        "trailing_stop" | "trailing-stop" => Ok(PreviewOrderType::TrailingStop),
        _ => Err(GatewayError::new(
            ErrorCode::OrderValidationFailed,
            "Unsupported order type",
            false,
            Some("Use limit, market, stop, stop_limit, or trailing_stop".to_string()),
        )),
    }
}

pub(crate) fn parse_currency(value: &str) -> Result<CurrencyCode, GatewayError> {
    CurrencyCode::new(value).ok_or_else(|| {
        GatewayError::new(
            ErrorCode::OrderValidationFailed,
            "Currency must be a three-letter code",
            false,
            Some("Use a valid ISO currency code".to_string()),
        )
    })
}

pub(crate) fn parse_broker_order_id(value: &str) -> Result<BrokerOrderId, GatewayError> {
    BrokerOrderId::new(value).ok_or_else(|| {
        GatewayError::new(
            ErrorCode::OrderValidationFailed,
            "Broker order id is required",
            false,
            Some("Provide a broker order id".to_string()),
        )
    })
}
