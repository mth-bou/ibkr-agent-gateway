//! Order preview command.

use crate::cli::{commands::account::parse_account_id, output::print_output};
use crate::internal::audit::SqliteAuditWriter;
use crate::internal::backend::{IbkrBackend, account_context::preview_account_mode};
use crate::internal::domain::{
    AssetClass, ErrorCode, GatewayError, LocalUserId, Money, OrderContractInput, OrderIntent,
    OrderIntentId, Quantity,
};
use crate::internal::orders::inputs::{
    parse_currency, parse_decimal, parse_order_type, parse_side,
};
use crate::internal::orders::preview::preview_single;
use time::OffsetDateTime;

/// CLI request for preview.
#[derive(Debug, clap::Args)]
pub struct PreviewRequest {
    /// Account id.
    #[arg(long)]
    pub account: String,
    /// Symbol.
    #[arg(long)]
    pub symbol: String,
    /// Side.
    #[arg(long)]
    pub side: String,
    /// Quantity.
    #[arg(long)]
    pub quantity: String,
    /// Order type.
    #[arg(long, default_value = "limit", value_parser = ["limit", "stop", "stop-limit", "trailing-stop"])]
    pub order_type: String,
    /// Limit price for limit and stop-limit orders.
    #[arg(long)]
    pub limit_price: Option<String>,
    /// Trigger price for stop and stop-limit orders.
    #[arg(long)]
    pub stop_price: Option<String>,
    /// Trailing distance in the contract currency.
    #[arg(long, conflicts_with = "trailing_percent")]
    pub trailing_amount: Option<String>,
    /// Trailing distance in percent, strictly between 0 and 100.
    #[arg(long)]
    pub trailing_percent: Option<String>,
    /// Currency.
    #[arg(long, default_value = "USD")]
    pub currency: String,
    /// Broker time in force after submission. Preview expiry is unchanged.
    #[arg(long, default_value = "day", value_parser = ["day", "gtc"])]
    pub time_in_force: String,
    /// Explicitly enable preview for this local command.
    #[arg(long)]
    pub enable_preview: bool,
}

/// Runs `ibkr-agent orders preview`.
pub async fn preview(
    audit_writer: &SqliteAuditWriter,
    backend: &dyn IbkrBackend,
    request: &PreviewRequest,
    json: bool,
) -> Result<(), GatewayError> {
    if !request.enable_preview {
        return Err(GatewayError::new(
            ErrorCode::OrderPreviewDisabled,
            "Order preview is disabled by default",
            false,
            Some("Enable preview explicitly for this local run".to_string()),
        ));
    }

    let account_id = parse_account_id(&request.account)?;
    let quantity = parse_decimal(&request.quantity, "quantity")?;
    let currency = parse_currency(&request.currency)?;
    let side = parse_side(&request.side)?;
    let time_in_force = request.time_in_force.parse()?;
    let order_type = parse_order_type(&request.order_type)?;
    let price = |value: Option<&str>, label: &str| {
        value
            .map(|value| {
                parse_decimal(value, label).map(|amount| Money {
                    amount,
                    currency: currency.clone(),
                })
            })
            .transpose()
    };
    let trailing_percent = request
        .trailing_percent
        .as_deref()
        .map(|value| parse_decimal(value, "trailing percent"))
        .transpose()?;
    let intent = OrderIntent {
        intent_id: OrderIntentId::new(),
        account_mode: preview_account_mode(backend, &account_id).await?,
        account_id,
        contract: OrderContractInput::Query {
            symbol: request.symbol.clone(),
            asset_class: AssetClass::Stock,
            currency: currency.clone(),
            exchange: Some("SMART".to_string()),
        },
        side,
        quantity: Quantity::new(quantity),
        order_type,
        limit_price: price(request.limit_price.as_deref(), "limit price")?,
        stop_price: price(request.stop_price.as_deref(), "stop price")?,
        trailing_amount: price(request.trailing_amount.as_deref(), "trailing amount")?,
        trailing_percent,
        time_in_force,
        rationale: None,
        created_by: LocalUserId::from_static("local-user"),
        created_at: OffsetDateTime::now_utc(),
    };

    let preview = preview_single(backend, audit_writer, &intent).await?;
    let summary = format!("order preview created ({:?})", preview.account_mode);
    print_output(json, &summary, &preview)
}
