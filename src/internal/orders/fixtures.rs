//! Shared order fixtures for writer and broker-adapter tests.
use crate::internal::domain::{
    AccountId, ContractId, CurrencyCode, Money, OrderIntentId, OrderSide, PreviewOrderType,
    Quantity, TimeInForce, ValidatedOrder, ValidatedOrderId,
};
use rust_decimal::Decimal;
use time::{Duration, OffsetDateTime};

pub(crate) fn limit_order() -> Result<ValidatedOrder, Box<dyn std::error::Error>> {
    let currency = CurrencyCode::new("USD").ok_or("USD")?;
    Ok(ValidatedOrder {
        validated_order_id: ValidatedOrderId::new(),
        preview_id: crate::internal::domain::OrderPreviewId::new(),
        intent_id: OrderIntentId::new(),
        account_id: AccountId::from_static("U1234567"),
        contract_id: ContractId::from_static("265598"),
        symbol: Some("AAPL".to_string()),
        asset_class: Some(crate::internal::domain::AssetClass::Stock),
        side: OrderSide::Buy,
        quantity: Quantity::new(Decimal::ONE),
        order_type: PreviewOrderType::Limit,
        limit_price: Some(Money {
            amount: Decimal::new(100, 0),
            currency,
        }),
        stop_price: None,
        trailing_amount: None,
        trailing_percent: None,
        time_in_force: TimeInForce::Day,
        expires_at: OffsetDateTime::now_utc() + Duration::minutes(5),
        warnings: Vec::new(),
    })
}
