//! Full-ticket modifications; missing context and uncertain writes fail closed.

use super::{
    ClientPortalClient,
    live_writer::{
        build_submit_body, interpret_cancel_response, invalid_response, is_modify_accepted_status,
        read_broker_order_id, validate_single_order_target,
    },
};
use crate::internal::{
    audit::{
        SqliteAuditWriter,
        broker_ticket::{BrokerOrderTicket, ticket_unavailable},
    },
    domain::{AccountId, BrokerOrderId, ErrorCode, GatewayError, PreviewOrderType, ValidatedOrder},
    orders::{IdempotencyKey, OrderModifyFields},
};
use serde_json::Value;

pub(super) async fn remember_submit(
    client: &ClientPortalClient,
    store: Option<&SqliteAuditWriter>,
    order: &ValidatedOrder,
    client_order_id: &IdempotencyKey,
    broker_order_id: &BrokerOrderId,
    status: Option<&str>,
) -> Result<(), GatewayError> {
    if let Some(store) = store {
        store
            .save_broker_ticket(
                client.ticket_namespace(),
                broker_order_id,
                &BrokerOrderTicket {
                    order: order.clone(),
                    client_order_id: client_order_id.clone(),
                },
                status.is_some_and(is_confirmed_status),
            )
            .await
            .map_err(|_| uncertain_ticket_write())?;
    }
    Ok(())
}

pub(super) async fn cancel_ticket(
    client: &ClientPortalClient,
    store: Option<&SqliteAuditWriter>,
    account: &AccountId,
    broker_order_id: &BrokerOrderId,
) -> Result<(bool, Option<String>), GatewayError> {
    validate_single_order_target(broker_order_id)?;
    let reservation = match store {
        Some(db) => Some((
            db,
            db.reserve_cancellation(client.ticket_namespace(), account, broker_order_id)
                .await?,
        )),
        None => None,
    };
    let path = [
        "iserver",
        "account",
        account.as_str(),
        "order",
        broker_order_id.as_str(),
    ];
    let response: Result<Value, _> = client.delete_json(&path).await;
    if matches!(&response, Err(e) if e.code == ErrorCode::BrokerRequestNotSent)
        && let Some((db, attempt)) = reservation
    {
        db.release_unsent_cancellation(attempt).await?;
    }
    interpret_cancel_response(&response?, account, broker_order_id)
}

pub(super) async fn modify_ticket(
    client: &ClientPortalClient,
    store: Option<&SqliteAuditWriter>,
    account: &AccountId,
    broker_order_id: &BrokerOrderId,
    changes: &OrderModifyFields,
    approved: Option<&ValidatedOrder>,
) -> Result<(bool, Option<String>), GatewayError> {
    validate_single_order_target(broker_order_id)?;
    changes.validate()?;
    let store = store.ok_or_else(ticket_unavailable)?;
    let ticket = store
        .reserve_broker_ticket(client.ticket_namespace(), account, broker_order_id)
        .await?;
    let (body, updated) = match build_modify_body(&ticket, changes, approved) {
        Ok(value) => value,
        Err(error) => {
            // Validation failed before networking: restore the original ticket only.
            store
                .finish_broker_ticket(client.ticket_namespace(), broker_order_id, &ticket)
                .await?;
            return Err(error);
        }
    };
    let response = client
        .post_order(
            &[
                "iserver",
                "account",
                account.as_str(),
                "order",
                broker_order_id.as_str(),
            ],
            &body,
        )
        .await;
    if matches!(&response, Err(e) if e.code == ErrorCode::BrokerRequestNotSent) {
        store
            .finish_broker_ticket(client.ticket_namespace(), broker_order_id, &ticket)
            .await?;
    }
    let response = response?;
    let object = match &response {
        Value::Array(values) if values.len() == 1 => values[0].as_object(),
        Value::Object(object) => Some(object),
        _ => None,
    }
    .ok_or_else(invalid_response)?;
    if object.contains_key("error")
        || object.contains_key("id")
        || read_broker_order_id(object).as_ref() != Some(broker_order_id)
    {
        return Err(invalid_response());
    }
    let status = object
        .get("order_status")
        .and_then(Value::as_str)
        .map(str::to_string);
    let accepted = status.as_deref().is_some_and(is_modify_accepted_status);
    if status.as_deref().is_some_and(is_confirmed_status) {
        store
            .finish_broker_ticket(client.ticket_namespace(), broker_order_id, &updated)
            .await
            .map_err(|_| uncertain_ticket_write())?;
    }
    // PendingModify, refusals, warnings, malformed and network failures retain
    // the durable reservation; none proves which ticket the broker now has.
    Ok((accepted, status))
}

fn is_confirmed_status(status: &str) -> bool {
    ["submitted", "presubmitted", "modified"]
        .iter()
        .any(|candidate| status.eq_ignore_ascii_case(candidate))
}

fn build_modify_body(
    original: &BrokerOrderTicket,
    changes: &OrderModifyFields,
    approved: Option<&ValidatedOrder>,
) -> Result<(Value, BrokerOrderTicket), GatewayError> {
    if !changes.has_changes() {
        return Err(invalid_change());
    }
    let mut ticket = original.clone();
    let order = &mut ticket.order;
    if let Some(quantity) = &changes.quantity {
        if quantity.value <= rust_decimal::Decimal::ZERO {
            return Err(invalid_change());
        }
        order.quantity = quantity.clone();
    }
    let kind = order.order_type;
    if (changes.limit_price.is_some()
        && !matches!(kind, PreviewOrderType::Limit | PreviewOrderType::StopLimit))
        || (changes.stop_price.is_some()
            && !matches!(kind, PreviewOrderType::Stop | PreviewOrderType::StopLimit))
        || ((changes.trailing_amount.is_some() || changes.trailing_percent.is_some())
            && kind != PreviewOrderType::TrailingStop)
    {
        return Err(invalid_change());
    }
    let currency = order
        .limit_price
        .as_ref()
        .or(order.stop_price.as_ref())
        .or(order.trailing_amount.as_ref())
        .map(|money| &money.currency);
    for price in [
        &changes.limit_price,
        &changes.stop_price,
        &changes.trailing_amount,
    ]
    .into_iter()
    .flatten()
    {
        if price.amount <= rust_decimal::Decimal::ZERO || currency != Some(&price.currency) {
            return Err(invalid_change());
        }
    }
    if let Some(price) = &changes.limit_price {
        order.limit_price = Some(price.clone());
    }
    if let Some(price) = &changes.stop_price {
        order.stop_price = Some(price.clone());
    }
    if let Some(amount) = &changes.trailing_amount {
        order.trailing_amount = Some(amount.clone());
        order.trailing_percent = None;
    }
    if let Some(percent) = changes.trailing_percent {
        if percent <= rust_decimal::Decimal::ZERO || percent >= rust_decimal::Decimal::ONE_HUNDRED {
            return Err(invalid_change());
        }
        order.trailing_percent = Some(percent);
        order.trailing_amount = None;
    }
    if let Some(tif) = changes.time_in_force {
        order.time_in_force = tif;
    }
    if let Some(expected) = approved {
        // Only local preview metadata may differ from the reserved broker ticket.
        order.validated_order_id = expected.validated_order_id.clone();
        order.preview_id = expected.preview_id.clone();
        order.intent_id = expected.intent_id.clone();
        order.expires_at = expected.expires_at;
        order.warnings.clone_from(&expected.warnings);
        if order != expected {
            return Err(GatewayError::new(
                ErrorCode::OrderValidationFailed,
                "Complete modified ticket differs from the approved preview",
                false,
                Some("Approve a fresh preview for the exact target order".to_string()),
            ));
        }
    }
    let body = build_submit_body(order, &ticket.client_order_id)?;
    let flat = body
        .pointer("/orders/0")
        .cloned()
        .ok_or_else(invalid_change)?;
    Ok((flat, ticket))
}

fn invalid_change() -> GatewayError {
    GatewayError::new(
        ErrorCode::OrderValidationFailed,
        "Modification must preserve the recorded order type and currency with positive bounded values",
        false,
        Some("Use changes compatible with the complete original ticket".to_string()),
    )
}

fn uncertain_ticket_write() -> GatewayError {
    GatewayError::new(
        ErrorCode::BrokerResponseInvalid,
        "Broker acknowledged the write but its complete ticket could not be persisted",
        false,
        Some("Keep idempotency and approval reserved; reconcile the broker outcome".to_string()),
    )
}
