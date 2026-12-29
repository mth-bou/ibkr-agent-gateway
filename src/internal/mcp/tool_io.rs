//! Shared argument checks and safe serialization errors for MCP tools.

use crate::internal::domain::{ErrorCode, GatewayError};
use serde_json::Value;

pub(crate) fn arg_string<'a>(args: &'a Value, key: &str) -> Result<&'a str, GatewayError> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| invalid_mcp_request(&format!("Missing MCP argument: {key}")))
}

pub(crate) fn invalid_mcp_request(message: &str) -> GatewayError {
    GatewayError::new(
        ErrorCode::ConfigInvalid,
        message,
        false,
        Some("Send a valid MCP tools/call request".to_string()),
    )
}

pub(crate) fn output_error(_error: serde_json::Error) -> GatewayError {
    GatewayError::new(
        ErrorCode::OutputUnsafe,
        "Failed to serialize MCP tool result",
        false,
        Some("Check the outcome of any write before retrying".to_string()),
    )
}

#[test]
fn required_arguments_reject_missing_blank_and_non_string_values() -> Result<(), GatewayError> {
    use serde_json::json;
    for args in [json!({}), json!({"key":" "}), json!({"key":123})] {
        assert_eq!(
            arg_string(&args, "key").err().map(|error| error.code),
            Some(ErrorCode::ConfigInvalid)
        );
    }
    // Whitespace is checked but identifiers are never silently rewritten.
    assert_eq!(arg_string(&json!({"key":" x "}), "key")?, " x ");
    Ok(())
}

#[test]
fn output_failures_hide_payloads_and_discourage_blind_retries()
-> Result<(), Box<dyn std::error::Error>> {
    let raw = serde_json::from_value::<u64>(serde_json::json!("private-value"))
        .err()
        .ok_or("unexpectedly valid integer")?;
    let error = output_error(raw);
    assert_eq!(error.code, ErrorCode::OutputUnsafe);
    assert!(!error.retryable);
    assert!(!serde_json::to_string(&error)?.contains("private-value"));
    assert!(
        error
            .user_action
            .is_some_and(|action| action.contains("outcome"))
    );
    Ok(())
}
