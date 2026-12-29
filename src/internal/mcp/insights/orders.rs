//! Non-executable estimates for previously validated, account-bound previews.
use crate::internal::{
    audit::SqliteAuditWriter,
    backend::{IbkrBackend, account_context::preview_account_mode},
    domain::{AccountId, BrokerBackendKind, ErrorCode, GatewayError, OrderPreviewId},
    orders::create_order_preview_with_optional_cost,
};
use serde_json::{Value, json};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

#[cfg(test)]
mod tests;

pub(crate) async fn impact(
    backend: &dyn IbkrBackend,
    audit: &SqliteAuditWriter,
    account: &AccountId,
    preview_id: &str,
) -> Result<Value, GatewayError> {
    let id = OrderPreviewId::parse(preview_id)?;
    let record = audit
        .load_order_preview(&id)
        .await?
        .ok_or_else(unavailable)?;
    let order = &record.validated_order;
    let preview = &record.preview;
    if &order.account_id != account
        || order.preview_id != id
        || order.expires_at <= OffsetDateTime::now_utc()
        || create_order_preview_with_optional_cost(order, preview.audit_event_id.clone())?
            != *preview
    {
        return Err(unavailable());
    }
    let mode = preview_account_mode(backend, account).await?;
    record.require_mode(mode)?;
    let mut result = json!({
        "account_mode":mode,
        "preview_id":id,
        "broker_submitted":false,
        "local_estimated_cost":preview.estimated_cost,
        "broker_estimate":null,
        "source":backend.kind(),
        "simulation":backend.kind() == BrokerBackendKind::Fake,
    });
    if backend.kind() == BrokerBackendKind::Fake {
        // Embedded data cannot estimate broker commissions or margin.
        return Ok(result);
    }
    let client = backend.portal_client().ok_or_else(|| {
        GatewayError::new(
            ErrorCode::BrokerCapabilityUnavailable,
            "Order impact requires a direct Client Portal connection",
            false,
            None,
        )
    })?;
    // Use the ordinary quote path to preserve configured market data policy.
    let snapshot = backend.market_snapshot(&order.contract_id).await?;
    let currency = preview
        .estimated_cost
        .as_ref()
        .map(|cost| &cost.currency)
        .or(record.contract_currency.as_ref());
    if snapshot.contract_id != order.contract_id || Some(&snapshot.currency) != currency {
        return Err(unavailable());
    }
    result["broker_estimate"] = client.order_impact(order).await?;
    let (received, quoted) = estimate_times(
        OffsetDateTime::now_utc(),
        snapshot.source_timestamp,
        order.expires_at,
    )?;
    result["received_at"] = received;
    result["quote_at"] = quoted;
    result["market_data_status"] = json!(snapshot.data_status);
    Ok(result)
}

fn unavailable() -> GatewayError {
    GatewayError::new(
        ErrorCode::OrderValidationFailed,
        "An unexpired preview for the selected account is required",
        false,
        Some("Create a fresh preview with ibkr_order_preview".into()),
    )
}

// A preview can expire while the broker is preparing its estimate.
fn estimate_times(
    received: OffsetDateTime,
    quoted: OffsetDateTime,
    expires_at: OffsetDateTime,
) -> Result<(Value, Value), GatewayError> {
    if received >= expires_at {
        return Err(unavailable());
    }
    let timestamp = |value: OffsetDateTime| {
        value
            .format(&Rfc3339)
            .map(Value::String)
            .map_err(|_| unavailable())
    };
    Ok((timestamp(received)?, timestamp(quoted)?))
}

mod reconciliation;
pub(crate) use reconciliation::reconcile;
