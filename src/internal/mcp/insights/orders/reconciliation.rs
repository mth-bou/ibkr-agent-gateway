//! Read a single order workflow without consuming approvals or changing recovery state.
use crate::internal::{
    audit::{OrderIdempotencyOperation, SqliteAuditWriter, sqlite::OrderEvidence},
    backend::IbkrBackend,
    domain::{
        AccountId, BrokerBackendKind, GatewayError, ReadOnlyOrderRecord, ReadOnlyOrderStatus,
    },
    orders::IdempotencyKey,
};
use serde_json::{Value, json};
use std::{collections::BTreeSet, time::Duration};
use tokio::time::timeout;

pub(crate) async fn reconcile(
    backend: &dyn IbkrBackend,
    audit: &SqliteAuditWriter,
    account: &AccountId,
    idempotency_key: &str,
) -> Result<Value, GatewayError> {
    let key = IdempotencyKey::new(idempotency_key)?;
    let local = audit.order_evidence(account, &key).await?;
    let mut result = json!({
        "source":backend.kind(), "local":local,
        "outcome":"unknown", "broker_status":null,
        "orders_read":"not_requested", "executions_read":"not_requested",
        "matched_executions":null, "retry_safe":false
    });
    let Some(evidence) = local else {
        return Ok(result);
    };
    // A simulated receipt cannot be linked to a real order, even if IDs collide.
    if evidence.simulation == Some(true)
        || evidence.writer_state == "resolved_not_applied"
        || backend.kind() == BrokerBackendKind::Fake
    {
        return Ok(result);
    }
    let Ok(orders) = backend.orders(account).await else {
        result["orders_read"] = json!("failed");
        return Ok(result);
    };
    let mut matches = orders
        .iter()
        .filter(|order| &order.account_id == account && matches_operation(&evidence, order, &key));
    let Some(order) = matches.next() else {
        result["orders_read"] = json!("no_match");
        return Ok(result);
    };
    if matches.next().is_some() {
        result["orders_read"] = json!("ambiguous");
        return Ok(result);
    }
    result["orders_read"] = json!("matched");
    result["broker_status"] = json!(order.status);
    // An observed order cannot prove acceptance of a particular modify or cancel.
    if evidence.operation == OrderIdempotencyOperation::Submit {
        if order.status != ReadOnlyOrderStatus::Unknown {
            result["outcome"] = json!("broker_observed");
        }
        // The executions feed covers only a bounded window. Unavailable is distinct from zero.
        if let Ok(Ok(rows)) = timeout(Duration::from_secs(10), backend.executions(account)).await {
            let ids: BTreeSet<_> = rows
                .iter()
                .filter(|row| {
                    row["account_id"] == account.as_str() && row["client_order_id"] == key.as_str()
                })
                .filter_map(|row| row["execution_id"].as_str().filter(|id| !id.is_empty()))
                .collect();
            result["executions_read"] = json!("completed");
            result["matched_executions"] = json!(ids.len());
        } else {
            result["executions_read"] = json!("failed");
        }
    }
    Ok(result)
}

fn matches_operation(
    evidence: &OrderEvidence,
    order: &ReadOnlyOrderRecord,
    key: &IdempotencyKey,
) -> bool {
    let id_matches = evidence
        .broker_order_id
        .as_ref()
        .map(|id| id == &order.broker_order_id);
    match evidence.operation {
        OrderIdempotencyOperation::Submit => {
            id_matches != Some(false) && order.client_order_id.as_deref() == Some(key.as_str())
        }
        OrderIdempotencyOperation::Modify | OrderIdempotencyOperation::Cancel => {
            id_matches == Some(true)
        }
    }
}
