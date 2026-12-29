//! Full-ticket modifications; missing context and uncertain writes fail closed.

use super::{
    ClientPortalClient,
    live_writer::{
        build_submit_body, interpret_cancel_response, invalid_response, is_modify_accepted_status,
        read_acknowledgement, validate_single_order_target,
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
    let (_, status) = read_acknowledgement(object, account, Some(broker_order_id))?;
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
    // The change set was validated before reservation. Check compatibility
    // with the stored ticket here and revalidate the final ticket on encoding.
    if let Some(quantity) = &changes.quantity {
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
        if currency != Some(&price.currency) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internal::{
        audit::AuditHmacKey,
        domain::{Money, Quantity},
        orders::fixtures::limit_order,
    };
    use rust_decimal::Decimal;
    use serde_json::json;
    use std::sync::Arc;

    fn changes() -> OrderModifyFields {
        OrderModifyFields {
            quantity: None,
            limit_price: None,
            stop_price: None,
            trailing_amount: None,
            trailing_percent: None,
            time_in_force: None,
        }
    }

    #[tokio::test]
    async fn refused_connection_restores_only_the_original_ticket()
    -> Result<(), Box<dyn std::error::Error>> {
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let url = url::Url::parse(&format!("http://{}/", listener.local_addr()?))?;
        let client = ClientPortalClient::new(url, false)?;
        let db =
            SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?))
                .await?;
        let order = limit_order()?;
        let id = BrokerOrderId::from_static("23");
        let key = IdempotencyKey::new("order")?;
        remember_submit(&client, Some(&db), &order, &key, &id, Some("Submitted")).await?;
        let mut fields = changes();
        fields.quantity = Some(Quantity::new(Decimal::from(2)));
        drop(listener);
        let result = modify_ticket(&client, Some(&db), &order.account_id, &id, &fields, None).await;
        assert_eq!(
            result.err().map(|error| error.code),
            Some(ErrorCode::BrokerRequestNotSent)
        );
        let stored = db
            .reserve_broker_ticket(client.ticket_namespace(), &order.account_id, &id)
            .await?;
        assert_eq!(stored.order, order);
        assert_eq!(stored.client_order_id, key);
        Ok(())
    }

    #[test]
    fn changing_trailing_offset_kind_preserves_the_threshold_and_client_id()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut order = limit_order()?;
        order.order_type = PreviewOrderType::TrailingStop;
        order.stop_price = order.limit_price.take();
        order.trailing_percent = Some(Decimal::from(2));
        let currency = order.stop_price.as_ref().ok_or("stop")?.currency.clone();
        let ticket = BrokerOrderTicket {
            order,
            client_order_id: IdempotencyKey::new("original")?,
        };
        let mut fields = changes();
        fields.trailing_amount = Some(Money {
            amount: Decimal::new(25, 1),
            currency,
        });
        let (body, next) = build_modify_body(&ticket, &fields, None)?;
        assert_eq!(body["price"], json!(100));
        assert_eq!(body["trailingAmt"], json!(2.5));
        assert_eq!(body["trailingType"], "amt");
        assert_eq!(body["cOID"], "original");
        assert_eq!(next.order.trailing_percent, None);
        assert_eq!(next.order.trailing_amount, fields.trailing_amount);
        Ok(())
    }

    #[tokio::test]
    async fn acknowledged_modification_with_failed_commit_cannot_reuse_the_old_ticket()
    -> Result<(), Box<dyn std::error::Error>> {
        use wiremock::{
            Mock, MockServer, ResponseTemplate,
            matchers::{method, path},
        };
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/iserver/account/U1234567/order/23"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!([{"order_id":"23","order_status":"Submitted"}])),
            )
            .expect(1)
            .mount(&server)
            .await;
        let client = ClientPortalClient::new(url::Url::parse(&server.uri())?, false)?;
        let db =
            SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?))
                .await?;
        let order = limit_order()?;
        let id = BrokerOrderId::from_static("23");
        remember_submit(
            &client,
            Some(&db),
            &order,
            &IdempotencyKey::new("order")?,
            &id,
            Some("Submitted"),
        )
        .await?;
        // Simulate storage failure only after the broker accepts the change.
        sqlx_core::query::query(
            "CREATE TRIGGER reject_ticket BEFORE UPDATE OF state ON broker_order_tickets
             WHEN NEW.state = 'ready' BEGIN SELECT RAISE(FAIL, 'test write failure'); END",
        )
        .execute(db.test_pool())
        .await?;
        let mut fields = changes();
        fields.quantity = Some(Quantity::new(Decimal::from(2)));
        let attempt = || modify_ticket(&client, Some(&db), &order.account_id, &id, &fields, None);
        assert_eq!(
            attempt().await.err().map(|error| error.code),
            Some(ErrorCode::BrokerResponseInvalid)
        );
        sqlx_core::query::query("DROP TRIGGER reject_ticket")
            .execute(db.test_pool())
            .await?;
        assert_eq!(
            attempt().await.err().map(|error| error.code),
            Some(ErrorCode::OrderValidationFailed)
        );
        Ok(())
    }
}
