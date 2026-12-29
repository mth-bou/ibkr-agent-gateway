//! Writer provenance belongs to the stored result, even if a replay selects a different writer.

use crate::internal::domain::{BrokerBackendKind, ErrorCode, GatewayError};
use serde::Serialize;
use serde_json::Value;

#[derive(Serialize)]
struct Receipt<'a, T> {
    #[serde(flatten)]
    lifecycle: &'a T,
    simulation: bool,
    broker_submitted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    simulation_backend: Option<BrokerBackendKind>,
}

/// Only a successful writer result reaches this boundary. Submission says nothing about fills.
pub(crate) fn receipt_payload<T: Serialize>(
    lifecycle: &T,
    simulation: bool,
    backend: Option<BrokerBackendKind>,
) -> Result<Value, GatewayError> {
    serde_json::to_value(Receipt {
        lifecycle,
        simulation,
        broker_submitted: !simulation,
        simulation_backend: backend.filter(|_| simulation),
    })
    .map_err(|_| {
        GatewayError::new(
            ErrorCode::AuditWriteFailed,
            "Unable to serialize order receipt for idempotency",
            false,
            Some("Reconcile the order before retrying".into()),
        )
    })
}

/// Older receipts have no reliable writer identity. In particular, cancels echo the caller's ID.
pub(crate) fn replay_payload(mut payload: Value) -> Value {
    if let Some(fields) = payload.as_object_mut() {
        fields.entry("simulation").or_insert(Value::Null);
        fields.entry("broker_submitted").or_insert(Value::Null);
    }
    payload
}

/// Only the offline demo exercises live tracking and limits with simulated receipts.
pub(crate) fn simulation_outside_demo(payload: &Value) -> bool {
    payload["simulation"] == true && payload["simulation_backend"] != "fake"
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn replay_cannot_infer_a_legacy_cancel_writer_from_the_target_id() {
        let receipt = replay_payload(json!({"status":"cancelled", "broker_order_id":"123"}));
        assert_eq!(receipt.get("simulation"), Some(&Value::Null));
        assert_eq!(receipt.get("broker_submitted"), Some(&Value::Null));
    }

    #[test]
    fn malformed_lifecycle_cannot_be_recorded_as_a_successful_receipt() {
        let result = receipt_payload(&"private broker response", false, None);
        assert!(
            matches!(result,Err(error) if error.code == ErrorCode::AuditWriteFailed && !error.message.contains("private"))
        );
    }
}
