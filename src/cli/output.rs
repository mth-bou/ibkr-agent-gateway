//! CLI output helpers.

use crate::internal::audit::redaction::{scrub_json, scrub_text};
use crate::internal::domain::{ErrorCode, GatewayError};
use serde::Serialize;
use std::io::{self, Write};

fn output_error(message: &'static str) -> GatewayError {
    GatewayError::new(
        ErrorCode::OutputUnsafe,
        message,
        false,
        Some("The command may have completed. Check its state before retrying.".into()),
    )
}

pub(super) fn write_stdout(args: std::fmt::Arguments<'_>) -> Result<(), GatewayError> {
    let mut output = io::stdout().lock();
    output
        .write_fmt(args)
        .and_then(|()| output.flush())
        .map_err(|_| output_error("Failed to write command output"))
}

/// Prints structured or human-readable output.
pub fn print_output<T: Serialize>(json: bool, human: &str, value: &T) -> Result<(), GatewayError> {
    if json {
        let rendered = serde_json::to_value(value)
            .and_then(|value| serde_json::to_string_pretty(&scrub_json(value).0))
            .map_err(|_| output_error("Failed to serialize command output"))?;
        write_stdout(format_args!("{rendered}\n"))
    } else {
        write_stdout(format_args!("{}\n", scrub_text(human)))
    }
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
    // A disconnected error stream must not replace the command's exit status.
    let mut stderr = io::stderr().lock();
    if json {
        let rendered = serde_json::to_value(error)
            .and_then(|value| serde_json::to_string_pretty(&scrub_json(value).0))
            .unwrap_or_else(|_| "{\"code\":\"OUTPUT_UNSAFE\"}".to_string());
        let _ = writeln!(stderr, "{rendered}");
    } else {
        let _ = writeln!(stderr, "{:?}: {}", error.code, scrub_text(&error.message));
        if let Some(user_action) = &error.user_action {
            let _ = writeln!(stderr, "Action: {}", scrub_text(user_action));
        }
    }
}
