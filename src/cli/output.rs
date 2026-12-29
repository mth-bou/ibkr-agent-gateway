//! CLI output helpers.

use crate::internal::audit::redaction::{scrub_json, scrub_text};
use crate::internal::domain::GatewayError;
use serde::Serialize;

/// Prints structured or human-readable output.
pub fn print_output<T: Serialize>(json: bool, human: &str, value: &T) -> Result<(), GatewayError> {
    if json {
        let rendered = serde_json::to_value(value)
            .and_then(|value| serde_json::to_string_pretty(&scrub_json(value).0))
            .map_err(|_| {
                GatewayError::new(
                    crate::internal::domain::ErrorCode::OutputUnsafe,
                    "Failed to serialize command output",
                    false,
                    Some("Retry with human-readable output".to_string()),
                )
            })?;
        println!("{rendered}");
    } else {
        println!("{}", scrub_text(human));
    }
    Ok(())
}

/// Human and machine-readable receipts both report the original writer's provenance.
pub(crate) fn print_order_receipt(
    json: bool,
    human: &str,
    payload: &serde_json::Value,
) -> Result<(), GatewayError> {
    match payload["simulation"].as_bool() {
        Some(true) => print_output(
            json,
            &format!("{human} (simulation, no broker request)"),
            payload,
        ),
        Some(false) => print_output(json, human, payload),
        None => print_output(
            json,
            &format!("{human} (writer unknown, verify with broker)"),
            payload,
        ),
    }
}

/// Prints an error.
pub fn print_error(error: &GatewayError, json: bool) {
    if json {
        let rendered = serde_json::to_value(error)
            .and_then(|value| serde_json::to_string_pretty(&scrub_json(value).0))
            .unwrap_or_else(|_| "{\"code\":\"OUTPUT_UNSAFE\"}".to_string());
        eprintln!("{rendered}");
    } else {
        eprintln!("{:?}: {}", error.code, scrub_text(&error.message));
        if let Some(user_action) = &error.user_action {
            eprintln!("Action: {}", scrub_text(user_action));
        }
    }
}
