//! Client Portal Gateway live writer adapter.
//!
//! Implements [`LiveOrderWriter`] against the Client Portal Web API order
//! placement endpoints. The adapter handles the IBKR reply-chain protocol:
//! `POST /iserver/account/{accountId}/orders` may return either an order id
//! or a list of reply messages requiring confirmation, in which case the
//! adapter posts `POST /iserver/reply/{replyId}` with `{"confirmed": true}`
//! up to a bounded number of rounds and surfaces the final broker-generated
//! order id.

use super::client::ClientPortalClient;
use super::ticket_modify::{block_ticket, modify_ticket, remember_submit};
use crate::internal::audit::SqliteAuditWriter;
use crate::internal::domain::{
    AccountId, BrokerOrderId, ErrorCode, GatewayError, Money, OrderSide, PreviewOrderType,
    TimeInForce, ValidatedOrder,
};
use crate::internal::orders::{
    IdempotencyKey, LiveCancelReceipt, LiveModifyReceipt, LiveOrderWriter, LiveSubmitReceipt,
    OrderModifyFields,
};
use async_trait::async_trait;
use rust_decimal::Decimal;
use serde_json::{Map, Value};

const DEFAULT_MAX_REPLY_ROUNDS: usize = 5;

/// Live order writer backed by a Client Portal Gateway.
#[derive(Clone)]
pub struct ClientPortalLiveWriter {
    client: ClientPortalClient,
    ticket_store: Option<SqliteAuditWriter>,
    max_reply_rounds: usize,
}

impl ClientPortalLiveWriter {
    /// Enables complete-ticket persistence for safe modification across restarts.
    #[must_use]
    pub fn with_ticket_store(mut self, store: SqliteAuditWriter) -> Self {
        self.ticket_store = Some(store);
        self
    }

    /// Creates a writer with the default reply-chain depth.
    #[must_use]
    pub const fn new(client: ClientPortalClient) -> Self {
        Self {
            client,
            ticket_store: None,
            max_reply_rounds: DEFAULT_MAX_REPLY_ROUNDS,
        }
    }

    /// Creates a writer with a custom reply-chain depth.
    #[must_use]
    pub const fn with_max_reply_rounds(
        client: ClientPortalClient,
        max_reply_rounds: usize,
    ) -> Self {
        Self {
            client,
            ticket_store: None,
            max_reply_rounds,
        }
    }
}

#[async_trait]
impl LiveOrderWriter for ClientPortalLiveWriter {
    async fn submit_live(
        &self,
        order: &ValidatedOrder,
        idempotency_key: &IdempotencyKey,
    ) -> Result<LiveSubmitReceipt, GatewayError> {
        if let Some(store) = &self.ticket_store {
            store.ensure_workflow_writes_allowed().await?;
        }
        let body = build_submit_body(order, idempotency_key)?;
        let path = ["iserver", "account", order.account_id.as_str(), "orders"];
        let mut response: Value = self.client.post_json(&path, &body).await?;

        for confirmations in 0..=self.max_reply_rounds {
            match interpret_submit_response(&response)? {
                SubmitOutcome::Placed {
                    broker_order_id,
                    broker_status,
                } => {
                    remember_submit(
                        &self.client,
                        self.ticket_store.as_ref(),
                        order,
                        idempotency_key,
                        &broker_order_id,
                        broker_status.as_deref(),
                    )
                    .await?;
                    return Ok(LiveSubmitReceipt {
                        broker_order_id,
                        broker_status,
                    });
                }
                SubmitOutcome::Reply { reply_id } => {
                    if confirmations == self.max_reply_rounds {
                        return Err(too_many_replies());
                    }
                    let reply_path = ["iserver", "reply", &reply_id];
                    let confirm = serde_json::json!({ "confirmed": true });
                    response = self.client.post_json(&reply_path, &confirm).await?;
                }
            }
        }
        Err(too_many_replies())
    }

    async fn cancel_live(
        &self,
        account_id: &AccountId,
        broker_order_id: &BrokerOrderId,
        _idempotency_key: &IdempotencyKey,
    ) -> Result<LiveCancelReceipt, GatewayError> {
        if let Some(store) = &self.ticket_store {
            store.ensure_workflow_writes_allowed().await?;
        }
        validate_single_order_target(broker_order_id)?;
        let path = [
            "iserver",
            "account",
            account_id.as_str(),
            "order",
            broker_order_id.as_str(),
        ];
        block_ticket(
            &self.client,
            self.ticket_store.as_ref(),
            account_id,
            broker_order_id,
        )
        .await?;
        let response: Value = self.client.delete_json(&path).await?;
        let (accepted, broker_status) =
            interpret_cancel_response(&response, account_id, broker_order_id)?;
        Ok(LiveCancelReceipt {
            broker_order_id: broker_order_id.clone(),
            accepted,
            broker_status,
        })
    }

    async fn modify_live(
        &self,
        account_id: &AccountId,
        broker_order_id: &BrokerOrderId,
        changes: &OrderModifyFields,
        _idempotency_key: &IdempotencyKey,
    ) -> Result<LiveModifyReceipt, GatewayError> {
        if let Some(store) = &self.ticket_store {
            store.ensure_workflow_writes_allowed().await?;
        }
        let (accepted, broker_status) = modify_ticket(
            &self.client,
            self.ticket_store.as_ref(),
            account_id,
            broker_order_id,
            changes,
        )
        .await?;
        Ok(LiveModifyReceipt {
            broker_order_id: broker_order_id.clone(),
            accepted,
            broker_status,
        })
    }
}

pub(super) enum SubmitOutcome {
    Placed {
        broker_order_id: BrokerOrderId,
        broker_status: Option<String>,
    },
    Reply {
        reply_id: String,
    },
}

pub(super) fn interpret_submit_response(response: &Value) -> Result<SubmitOutcome, GatewayError> {
    let array = response.as_array().ok_or_else(invalid_response)?;
    let first = array.first().ok_or_else(empty_response)?;
    let object = first.as_object().ok_or_else(invalid_response)?;
    if let Some(broker_order_id) = read_broker_order_id(object) {
        let broker_status = object
            .get("order_status")
            .and_then(Value::as_str)
            .map(str::to_string);
        return Ok(SubmitOutcome::Placed {
            broker_order_id,
            broker_status,
        });
    }
    if let Some(reply_id) = object.get("id").and_then(Value::as_str) {
        return Ok(SubmitOutcome::Reply {
            reply_id: reply_id.to_string(),
        });
    }
    if let Some(error_message) = object.get("error").and_then(Value::as_str) {
        return Err(GatewayError::new(
            ErrorCode::BrokerResponseInvalid,
            format!("Broker rejected live submit: {error_message}"),
            false,
            Some("Inspect broker response and adjust the order".to_string()),
        ));
    }
    Err(invalid_response())
}

pub(super) fn read_broker_order_id(object: &Map<String, Value>) -> Option<BrokerOrderId> {
    object
        .get("order_id")
        .and_then(|value| match value {
            Value::String(string) => Some(string.clone()),
            Value::Number(number) => Some(number.to_string()),
            _ => None,
        })
        .and_then(BrokerOrderId::new)
}

pub(super) fn interpret_cancel_response(
    response: &Value,
    account: &AccountId,
    expected: &BrokerOrderId,
) -> Result<(bool, Option<String>), GatewayError> {
    let object = response.as_object().ok_or_else(invalid_response)?;
    if object.contains_key("error")
        || read_broker_order_id(object).as_ref() != Some(expected)
        || object
            .get("account")
            .is_some_and(|value| !value.is_null() && value.as_str() != Some(account.as_str()))
    {
        return Err(invalid_response());
    }
    let broker_status = object
        .get("order_status")
        .and_then(Value::as_str)
        .map(str::to_string);
    let accepted = match broker_status.as_deref() {
        Some(status) => is_cancel_accepted_status(status),
        None => object.get("msg").and_then(Value::as_str) == Some("Request was submitted"),
    };
    Ok((accepted, broker_status))
}

pub(super) fn validate_single_order_target(id: &BrokerOrderId) -> Result<(), GatewayError> {
    let bytes = id.as_str().as_bytes();
    if bytes.is_empty()
        || !bytes.iter().all(u8::is_ascii_digit)
        || !id.as_str().parse::<i64>().is_ok_and(|value| value > 0)
    {
        return Err(GatewayError::new(
            ErrorCode::OrderValidationFailed,
            "Client Portal order writes require a positive numeric single-order identifier",
            false,
            Some("Use the broker-generated order ID; bulk selectors are refused".to_string()),
        ));
    }
    Ok(())
}

pub(super) fn is_cancel_accepted_status(status: &str) -> bool {
    let normalized = status.to_ascii_lowercase();
    matches!(
        normalized.as_str(),
        "cancelled" | "canceled" | "pendingcancel" | "pending_cancel"
    )
}

pub(super) fn is_modify_accepted_status(status: &str) -> bool {
    let normalized = status.to_ascii_lowercase();
    matches!(
        normalized.as_str(),
        "submitted" | "presubmitted" | "pendingmodify" | "pending_modify" | "modified"
    )
}

pub(super) fn build_submit_body(
    order: &ValidatedOrder,
    idempotency_key: &IdempotencyKey,
) -> Result<Value, GatewayError> {
    let order_type = match order.order_type {
        PreviewOrderType::Limit => "LMT",
        PreviewOrderType::Market => {
            return Err(GatewayError::new(
                ErrorCode::OrderValidationFailed,
                "Broker submit refuses market orders",
                false,
                Some("Submit a limit order with an explicit price".to_string()),
            ));
        }
        PreviewOrderType::Stop => "STP",
        PreviewOrderType::StopLimit => "STP LMT",
        PreviewOrderType::TrailingStop => "TRAIL",
    };
    let side = match order.side {
        OrderSide::Buy => "BUY",
        OrderSide::Sell => "SELL",
    };
    let tif = match order.time_in_force {
        TimeInForce::Day => "DAY",
        TimeInForce::GoodTillCancelled => "GTC",
    };
    let conid: i64 = order
        .contract_id
        .as_str()
        .parse()
        .map_err(|_| invalid_order_field("conid"))?;

    let mut order_object = Map::new();
    order_object.insert(
        "acctId".to_string(),
        Value::String(order.account_id.as_str().to_string()),
    );
    order_object.insert(
        "cOID".to_string(),
        Value::String(idempotency_key.as_str().to_string()),
    );
    order_object.insert("conid".to_string(), Value::Number(conid.into()));
    order_object.insert(
        "orderType".to_string(),
        Value::String(order_type.to_string()),
    );
    order_object.insert("side".to_string(), Value::String(side.to_string()));
    order_object.insert("tif".to_string(), Value::String(tif.to_string()));
    order_object.insert(
        "quantity".to_string(),
        decimal_to_json(order.quantity.value),
    );
    insert_order_prices(order, &mut order_object)?;

    Ok(Value::Object({
        let mut map = Map::new();
        map.insert(
            "orders".to_string(),
            Value::Array(vec![Value::Object(order_object)]),
        );
        map
    }))
}

fn insert_order_prices(
    order: &ValidatedOrder,
    order_object: &mut Map<String, Value>,
) -> Result<(), GatewayError> {
    match order.order_type {
        PreviewOrderType::Limit => {
            let limit_price = required_money(order.limit_price.as_ref(), "limit")?;
            order_object.insert("price".to_string(), decimal_to_json(limit_price.amount));
        }
        PreviewOrderType::Stop => {
            let stop_price = required_money(order.stop_price.as_ref(), "stop")?;
            order_object.insert("auxPrice".to_string(), decimal_to_json(stop_price.amount));
        }
        PreviewOrderType::StopLimit => {
            let limit_price = required_money(order.limit_price.as_ref(), "limit")?;
            let stop_price = required_money(order.stop_price.as_ref(), "stop")?;
            order_object.insert("price".to_string(), decimal_to_json(limit_price.amount));
            order_object.insert("auxPrice".to_string(), decimal_to_json(stop_price.amount));
        }
        PreviewOrderType::TrailingStop => {
            if let Some(amount) = &order.trailing_amount {
                order_object.insert("auxPrice".to_string(), decimal_to_json(amount.amount));
            } else if let Some(percent) = order.trailing_percent {
                order_object.insert("trailingPercent".to_string(), decimal_to_json(percent));
            } else {
                return Err(GatewayError::new(
                    ErrorCode::OrderValidationFailed,
                    "Broker submit requires a trailing amount or percent",
                    false,
                    Some("Provide a trailing offset in the validated order".to_string()),
                ));
            }
        }
        PreviewOrderType::Market => unreachable!("market orders are refused before price mapping"),
    }
    Ok(())
}

fn required_money<'a>(value: Option<&'a Money>, field: &str) -> Result<&'a Money, GatewayError> {
    value.ok_or_else(|| {
        GatewayError::new(
            ErrorCode::OrderValidationFailed,
            format!("Broker submit requires a {field} price"),
            false,
            Some(format!("Provide a {field} price in the validated order")),
        )
    })
}

fn decimal_to_json(value: Decimal) -> Value {
    serde_json::from_str::<Value>(&value.to_string())
        .ok()
        .filter(Value::is_number)
        .unwrap_or_else(|| Value::String(value.to_string()))
}

pub(super) fn invalid_response() -> GatewayError {
    GatewayError::new(
        ErrorCode::BrokerResponseInvalid,
        "Client Portal Gateway returned an unsupported order response",
        true,
        Some("Inspect broker response safely".to_string()),
    )
}

fn empty_response() -> GatewayError {
    GatewayError::new(
        ErrorCode::BrokerResponseInvalid,
        "Client Portal Gateway returned an empty order response",
        true,
        Some("Inspect broker response safely".to_string()),
    )
}

pub(super) fn too_many_replies() -> GatewayError {
    GatewayError::new(
        ErrorCode::BrokerResponseInvalid,
        "Client Portal Gateway reply chain exceeded the configured limit",
        false,
        Some("Review broker warnings before resubmitting".to_string()),
    )
}

fn invalid_order_field(field: &str) -> GatewayError {
    GatewayError::new(
        ErrorCode::OrderValidationFailed,
        format!("Validated order field is not acceptable for broker submit: {field}"),
        false,
        Some("Use a numeric contract id and a valid order shape".to_string()),
    )
}

#[cfg(test)]
mod tests {
    use super::{decimal_to_json, is_cancel_accepted_status, is_modify_accepted_status};
    use rust_decimal::Decimal;
    use serde_json::Value;

    #[test]
    fn decimal_to_json_emits_numbers_when_possible() {
        assert_eq!(decimal_to_json(Decimal::new(100, 0)), Value::from(100));
        assert_eq!(
            decimal_to_json(Decimal::new(12345, 2)),
            serde_json::from_str::<Value>("123.45").unwrap_or(Value::Null)
        );
    }

    #[test]
    fn cancel_status_accepts_pending_and_cancelled_variants() {
        assert!(is_cancel_accepted_status("Cancelled"));
        assert!(is_cancel_accepted_status("Canceled"));
        assert!(is_cancel_accepted_status("PendingCancel"));
        assert!(is_cancel_accepted_status("Pending_Cancel"));
        assert!(!is_cancel_accepted_status("Submitted"));
        assert!(!is_cancel_accepted_status("PreSubmitted"));
        assert!(!is_cancel_accepted_status("Filled"));
        assert!(!is_cancel_accepted_status("Rejected"));
    }

    #[test]
    fn modify_status_accepts_open_modify_variants() {
        assert!(is_modify_accepted_status("Submitted"));
        assert!(is_modify_accepted_status("PreSubmitted"));
        assert!(is_modify_accepted_status("PendingModify"));
        assert!(is_modify_accepted_status("Pending_Modify"));
        assert!(is_modify_accepted_status("Modified"));
        assert!(!is_modify_accepted_status("Cancelled"));
        assert!(!is_modify_accepted_status("Rejected"));
    }
}
