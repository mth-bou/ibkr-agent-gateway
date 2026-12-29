//! Order preview command.

use crate::cli::{commands::account::parse_account_id, output::print_output};
use crate::internal::audit::SqliteAuditWriter;
use crate::internal::backend::{IbkrBackend, account_context::preview_account_mode};
use crate::internal::domain::{
    AssetClass, ErrorCode, GatewayError, LocalUserId, Money, OrderContractInput, OrderIntent,
    OrderIntentId, PreviewOrderType, Quantity,
};
use crate::internal::orders::inputs::{parse_currency, parse_decimal, parse_side};
use crate::internal::orders::preview::preview_single;
use time::OffsetDateTime;

/// CLI request for preview.
pub struct PreviewRequest<'a> {
    /// Account id.
    pub account: &'a str,
    /// Symbol.
    pub symbol: &'a str,
    /// Side.
    pub side: &'a str,
    /// Quantity.
    pub quantity: &'a str,
    /// Limit price.
    pub limit_price: &'a str,
    /// Currency.
    pub currency: &'a str,
    /// Broker time in force.
    pub time_in_force: &'a str,
    /// Explicit preview enablement.
    pub enable_preview: bool,
}

/// Runs `ibkr-agent orders preview`.
pub async fn preview(
    audit_writer: &SqliteAuditWriter,
    backend: &dyn IbkrBackend,
    request: PreviewRequest<'_>,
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

    let account_id = parse_account_id(request.account)?;
    let quantity = parse_decimal(request.quantity, "quantity")?;
    let limit_price = parse_decimal(request.limit_price, "limit price")?;
    let currency = parse_currency(request.currency)?;
    let side = parse_side(request.side)?;
    let time_in_force = request.time_in_force.parse()?;
    let intent = OrderIntent {
        intent_id: OrderIntentId::new(),
        account_mode: preview_account_mode(backend, &account_id).await?,
        account_id,
        contract: OrderContractInput::Query {
            symbol: request.symbol.to_string(),
            asset_class: AssetClass::Stock,
            currency: currency.clone(),
            exchange: Some("SMART".to_string()),
        },
        side,
        quantity: Quantity::new(quantity),
        order_type: PreviewOrderType::Limit,
        limit_price: Some(Money {
            amount: limit_price,
            currency,
        }),
        stop_price: None,
        trailing_amount: None,
        trailing_percent: None,
        time_in_force,
        rationale: None,
        created_by: LocalUserId::from_static("local-user"),
        created_at: OffsetDateTime::now_utc(),
    };

    let preview = preview_single(backend, audit_writer, &intent).await?;
    let summary = format!("order preview created ({:?})", preview.account_mode);
    print_output(json, &summary, &preview)
}
